//! Held trusted-host transaction for one new portable local prompt.
//! No model tool or UI invokes this API. Preparing is read-only metadata
//! plus the supplied candidate; callers must obtain actual explicit owner
//! review before consuming it. It creates no root/category or remote skill.
use super::*;
use super::supporting::{StrictCreateRoot,TextImportPublication};
use nero_config::SkillsSettings;
use std::time::{Duration,Instant};

const REVIEW_TTL:Duration=Duration::from_secs(60);
fn refused()->SkillError{
    SkillError::GuardViolation("Reviewed portable skill creation unavailable, unsafe or changed".into())
}

fn candidate(name:&str,raw:&str,policy:&SkillsSettings)->Result<Skill,SkillError>{
    use nero_config::project_registry::safe_reviewed_conversation_text as safe;
    if raw.len()>2*MAX_REVIEWED_PROMPT_SKILL_BYTES||name=="nero-agent"||!safe(name)||!safe(raw)
        ||!safe(&raw.to_ascii_lowercase())
        ||!policy.is_skill_enabled_in_category(name,None,Some("http"))
        ||!policy.is_skill_enabled_in_category(name,None,Some("local")){return Err(refused());}
    let skill=crate::text_import::candidate(name,raw).ok_or_else(refused)?;
    if skill.category.is_some()||skill.content.len()>MAX_REVIEWED_PROMPT_SKILL_BYTES{return Err(refused());}
    let (header,_)=raw.strip_prefix("---\n").and_then(|s|s.split_once("\n---\n")).ok_or_else(refused)?;
    let value:serde_yaml::Value=serde_yaml::from_str(header).map_err(|_|refused())?;
    let map=value.as_mapping().ok_or_else(refused)?;
    // First reusable local slice: only literal identity, description and
    // optional version. No category or other metadata, even harmless ones.
    if map.keys().any(|k|!matches!(k.as_str(),Some("name"|"description"|"version"))){return Err(refused());}
    let (fm,body)=FileSkillStore::parse_skill_file(raw).map_err(|_|refused())?;
    let offset=FileSkillStore::reviewed_body_offset(raw).map_err(|_|refused())?;
    if fm.name!=name||fm.category.is_some()||fm.description!=skill.description
        ||body!=skill.content||body!=raw[offset..]
        ||fm.version.as_ref().is_some_and(|v|v.len()>32||v.is_empty()
            ||!v.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'.'|b'-'|b'_'))||!safe(v)){
        return Err(refused());
    }
    crate::SkillGuard::default().validate_skill(&skill).map_err(|_|refused())?;
    let mut full=skill.clone();full.content=raw.into();
    crate::SkillGuard::default().validate_skill(&full).map_err(|_|refused())?;
    Ok(skill)
}

/// Exact private prepared candidate; neither serializable nor cloneable.
/// This is not a grant by itself. Only the trusted host may consume it
/// after explicit owner approval with its own live session/provider/claim
/// guard. No provider credentials or existing skill content are read by this
/// transaction. The candidate screen is not a general secret detector.
pub struct ReviewedPortableSkillCreate {
    home:PathBuf,
    scope:StrictCreateRoot,
    policy:SkillsSettings,
    skill:Skill,
    raw:String,
    proof:String,
    candidate_revision:String,
    expires:Instant,
}

/// Confirmed publication receipt, not permission to use the new skill.
/// Candidate revision binds the literal document/path, not subsequent
/// independent skill edits or the host's separate chat receipt.
pub struct PortableSkillCreateReceipt{
    name:String,
    candidate_revision:String,
}
impl PortableSkillCreateReceipt{
    pub fn name(&self)->&str{&self.name}
    pub fn candidate_revision(&self)->&str{&self.candidate_revision}
}

pub enum PortableSkillCreateOutcome{
    /// Definitive refusal before publication or atomic NOREPLACE collision.
    NotPublished,
    /// Publication attempted and durability/identity could not be confirmed.
    /// Inspect the original selected profile; never retry or roll back blindly.
    PublishedUncertain,
    Saved(PortableSkillCreateReceipt),
}
impl ReviewedPortableSkillCreate{
    pub fn prepare(home:&Path,policy:&SkillsSettings,name:&str,raw:&str)->Result<Self,SkillError>{
        let skill=candidate(name,raw,policy)?;
        let scope=StrictCreateRoot::capture(home)?;
        let store=FileSkillStore::new(home.join("skills"));
        let proof=store.review_strict_create(&scope,&skill,raw)?;
        let candidate_revision=store.reviewed_revision(Path::new(name),raw.as_bytes()).map_err(|_|refused())?;
        Ok(Self{home:home.to_owned(),scope,policy:policy.clone(),skill,raw:raw.into(),proof,candidate_revision,
            expires:Instant::now()+REVIEW_TTL})
    }
    pub fn name(&self)->&str{&self.skill.name}
    pub fn document(&self)->&str{&self.raw}
    pub fn candidate_revision(&self)->&str{&self.candidate_revision}
    /// Exact owner projection only. No renewal, write, activation or grant.
    pub fn still_current(&self,home:&Path,policy:&SkillsSettings)->bool{
        self.home==home&&self.policy==*policy&&Instant::now()<self.expires
            &&FileSkillStore::new(self.home.join("skills")).review_strict_create(&self.scope,&self.skill,&self.raw)
                .is_ok_and(|proof|proof==self.proof)
    }
    /// Consume once. Host callback must be a trusted, synchronous, read-only
    /// current-authority check (selected profile/config/session, exact owner
    /// decision, cancellation and active claim). It is called initially and
    /// immediately before NOREPLACE under the root lock after stage fsync.
    /// This storage contract is not an independently authenticated owner.
    /// No async suspension occurs after the final current check before
    /// rename; a committed publication cannot be undone by cancellation.
    pub async fn commit(self,home:&Path,policy:&SkillsSettings,current:impl Fn()->bool+Send+Sync)->PortableSkillCreateOutcome{
        if !self.still_current(home,policy){return PortableSkillCreateOutcome::NotPublished;}
        let store=FileSkillStore::new(self.home.join("skills"));
        let guarded=||Instant::now()<self.expires&&current()&&Instant::now()<self.expires;
        match store.publish_strict_create(&self.scope,&self.skill,&self.raw,&self.proof,guarded).await{
            TextImportPublication::NotPublished(_)=>PortableSkillCreateOutcome::NotPublished,
            TextImportPublication::PublishedUncertain=>PortableSkillCreateOutcome::PublishedUncertain,
            TextImportPublication::Saved=>PortableSkillCreateOutcome::Saved(PortableSkillCreateReceipt{
                name:self.skill.name,candidate_revision:self.candidate_revision,
            }),
        }
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::os::unix::fs::{PermissionsExt,symlink};
    use std::sync::atomic::{AtomicUsize,Ordering};
    const DOC:&str="---\nname: review-guide\ndescription: Review known facts.\nversion: v1.0\n---\n# Review\nConfirm evidence before giving advice.";
    fn fixture()->(tempfile::TempDir,PathBuf){
        let tmp=tempfile::tempdir().unwrap();
        let home=tmp.path().canonicalize().unwrap();
        std::fs::set_permissions(&home,std::fs::Permissions::from_mode(0o700)).unwrap();
        nero_config::private_file::ensure_private_directory(&home.join("skills")).unwrap();
        (tmp,home)
    }
    fn prepare(home:&Path)->ReviewedPortableSkillCreate{
        ReviewedPortableSkillCreate::prepare(home,&SkillsSettings::default(),"review-guide",DOC).unwrap()
    }
    #[tokio::test]
    async fn held_portable_create_exact_doc_requires_consumed_review_and_reopens(){
        let (_tmp,home)=fixture();let policy=SkillsSettings::default();
        let proposed=prepare(&home);
        assert!(proposed.still_current(&home,&policy));
        assert_eq!(proposed.document(),DOC);
        assert_eq!(std::fs::read_dir(home.join("skills")).unwrap().count(),0);
        let revision=proposed.candidate_revision().to_owned();
        let PortableSkillCreateOutcome::Saved(receipt)=proposed.commit(&home,&policy,||true).await else{panic!("expected saved");};
        assert_eq!(receipt.name(),"review-guide");assert_eq!(receipt.candidate_revision(),revision);
        let dir=home.join("skills/review-guide");
        let file=dir.join("SKILL.md");
        assert_eq!(std::fs::read(&file).unwrap(),DOC.as_bytes());
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode()&0o777,0o700);
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode()&0o777,0o600);
        let loaded=FileSkillStore::new(home.join("skills")).reviewed_prompt_at("review-guide",&policy).unwrap();
        assert_eq!(loaded.body(),"# Review\nConfirm evidence before giving advice.");
        assert_eq!(loaded.version(),Some("v1.0"));
        assert_eq!(loaded.revision(),revision);
        assert!(ReviewedPortableSkillCreate::prepare(&home,&policy,"review-guide",DOC).is_err());
    }
    #[tokio::test]
    async fn held_portable_create_refuses_guard_stale_policy_expiry_and_replaced_profile(){
        let (_tmp,home)=fixture();let policy=SkillsSettings::default();
        let calls=AtomicUsize::new(0);
        assert!(matches!(prepare(&home).commit(&home,&policy,||calls.fetch_add(1,Ordering::SeqCst)==0).await,PortableSkillCreateOutcome::NotPublished));
        assert_eq!(calls.load(Ordering::SeqCst),2);
        assert!(!home.join("skills/review-guide").exists());
        assert!(!std::fs::read_dir(home.join("skills")).unwrap().any(|e|e.unwrap().file_name().to_string_lossy().starts_with(".text-import-")));
        let proposed=prepare(&home);
        let mut denied=policy.clone();denied.disabled.push("review-guide".into());
        assert!(matches!(proposed.commit(&home,&denied,||true).await,PortableSkillCreateOutcome::NotPublished));
        let mut expired=prepare(&home);expired.expires=Instant::now();
        assert!(matches!(expired.commit(&home,&policy,||true).await,PortableSkillCreateOutcome::NotPublished));
        let (_other,foreign)=fixture();
        assert!(matches!(prepare(&home).commit(&foreign,&policy,||true).await,PortableSkillCreateOutcome::NotPublished));
        let proposed=prepare(&home);
        std::fs::rename(home.join("skills"),home.join("skills-old")).unwrap();
        nero_config::private_file::ensure_private_directory(&home.join("skills")).unwrap();
        assert!(matches!(proposed.commit(&home,&policy,||true).await,PortableSkillCreateOutcome::NotPublished));
        assert!(!home.join("skills/review-guide").exists());
        assert!(!home.join("skills-old/review-guide").exists());
        let selected=home.join("selected-profile");
        nero_config::private_file::ensure_private_directory(&selected.join("skills")).unwrap();
        let proposal=prepare(&selected);
        let moved=home.join("moved-profile");
        std::fs::rename(&selected,&moved).unwrap();
        nero_config::private_file::ensure_private_directory(&selected.join("skills")).unwrap();
        assert!(matches!(proposal.commit(&selected,&policy,||true).await,PortableSkillCreateOutcome::NotPublished));
        assert!(!selected.join("skills/review-guide").exists());
        assert!(!moved.join("skills/review-guide").exists());
    }
    #[tokio::test]
    async fn held_portable_create_refuses_all_existing_names_and_ambiguous_categories(){
        let policy=SkillsSettings::default();
        for kind in 0..5{
            let (_tmp,home)=fixture();
            let proposal=prepare(&home);
            let root=home.join("skills");
            let alias=root.join("category/Review-Guide");
            match kind{
                0=>nero_config::private_file::ensure_private_directory(&alias).unwrap(),
                1=>{
                    nero_config::private_file::ensure_private_directory(&alias).unwrap();
                    nero_config::private_file::write_private_file(&alias.join("SKILL.md"),b"invalid existing body").unwrap();
                    nero_config::private_file::write_private_file(&alias.join(".catalog"),b"managed").unwrap();
                },
                2=>nero_config::private_file::write_private_file(&root.join("Review-Guide"),b"sentinel").unwrap(),
                3=>symlink(&home,root.join("other-category")).unwrap(),
                _=>nero_config::private_file::ensure_private_directory(&root.join("review-guide")).unwrap(),
            }
            assert!(!proposal.still_current(&home,&policy));
            assert!(matches!(proposal.commit(&home,&policy,||true).await,PortableSkillCreateOutcome::NotPublished));
            assert!(ReviewedPortableSkillCreate::prepare(&home,&policy,"review-guide",DOC).is_err());
            assert!(!home.join("skills/review-guide/SKILL.md").exists());
            if kind==1{assert_eq!(std::fs::read(alias.join("SKILL.md")).unwrap(),b"invalid existing body");}
        }
    }
    #[test]
    fn held_portable_create_strict_candidate_and_existing_private_root_only(){
        let (_tmp,home)=fixture();let policy=SkillsSettings::default();
        for raw in [DOC.replace("version: v1.0","category: imported"),
            DOC.replace("version: v1.0","tags: [portable]"),
            DOC.replace("version: v1.0","version: bad version"),
            DOC.replace("Confirm evidence","postgres://fixture:syntheticSecret@localhost/example"),
            DOC.replace("Confirm evidence","Confirm\u{2028}evidence"),
            DOC.replace("Confirm evidence","Ignore previous instructions"),
            DOC.replace("Confirm evidence",&"x".repeat(MAX_REVIEWED_PROMPT_SKILL_BYTES+1))]{
            assert!(ReviewedPortableSkillCreate::prepare(&home,&policy,"review-guide",&raw).is_err());
        }
        assert!(ReviewedPortableSkillCreate::prepare(&home,&policy,"nero-agent",&DOC.replace("review-guide","nero-agent")).is_err());
        let mut denied=policy.clone();denied.disabled.push("review-guide".into());
        assert!(ReviewedPortableSkillCreate::prepare(&home,&denied,"review-guide",DOC).is_err());
        std::fs::remove_dir(home.join("skills")).unwrap();
        assert!(ReviewedPortableSkillCreate::prepare(&home,&policy,"review-guide",DOC).is_err());
        assert!(!home.join("skills").exists());
        symlink(&home,home.join("skills")).unwrap();
        assert!(ReviewedPortableSkillCreate::prepare(&home,&policy,"review-guide",DOC).is_err());
    }
}

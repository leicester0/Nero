//! Held one-literal existing portable root skill replacement. Explicit host
//! review required before commit; no tool dispatch or general path writer.
//! The root and leaf locks serialize cooperating import/private-file writers.
//! Noncooperating same-UID alterations cannot be globally transaction locked.
use super::*;
use nero_config::SkillsSettings;
use std::{io::Write,time::{Duration,Instant}};

const TTL:Duration=Duration::from_secs(60);
const RAW_MAX:usize=2*MAX_REVIEWED_PROMPT_SKILL_BYTES;
const BODY_MAX:usize=MAX_REVIEWED_PROMPT_SKILL_BYTES;
fn refused()->SkillError{SkillError::GuardViolation("Reviewed portable skill patch unavailable, unsafe or changed".into())}

#[derive(Clone,PartialEq,Eq)]
struct FileStamp{
    id:(u64,u64),len:u64,mtime:(i64,i64),ctime:(i64,i64),
}
impl FileStamp{
    fn capture(file:&File,device:u64)->Result<Self,SkillError>{
        let m=file.metadata()?;
        if !m.is_file()||m.uid()!=rustix::process::geteuid().as_raw()||m.dev()!=device
            ||m.nlink()!=1||m.mode()&0o7777!=0o600||m.len()>RAW_MAX as u64{return Err(refused());}
        Ok(Self{id:(m.dev(),m.ino()),len:m.len(),mtime:(m.mtime(),m.mtime_nsec()),ctime:(m.ctime(),m.ctime_nsec())})
    }
}

fn exact_file(dir:&File,name:&str,device:u64)->Result<(FileStamp,Vec<u8>),SkillError>{
    let mut file=File::from(rfs::openat(dir,name,OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,
        Mode::empty()).map_err(|_|refused())?);
    let before=FileStamp::capture(&file,device)?;
    let mut bytes=Vec::new();
    (&mut file).take(RAW_MAX as u64+1).read_to_end(&mut bytes)?;
    let fresh=File::from(rfs::openat(dir,name,OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty()).map_err(|_|refused())?);
    if bytes.len() as u64!=before.len||FileStamp::capture(&file,device)?!=before||FileStamp::capture(&fresh,device)?!=before{return Err(refused());}
    Ok((before,bytes))
}

fn eligible(name:&str,policy:&SkillsSettings)->bool{
    crate::text_import::identifier(name)&&name!="nero-agent"
        &&nero_config::project_registry::safe_reviewed_conversation_text(name)
        &&policy.is_skill_enabled_in_category(name,None,Some("http"))
        &&policy.is_skill_enabled_in_category(name,None,Some("local"))
}
fn valid_document(name:&str,raw:&str,policy:&SkillsSettings)->Result<Skill,SkillError>{
    use nero_config::project_registry::safe_reviewed_conversation_text as safe;
    if !eligible(name,policy)||raw.len()>RAW_MAX||!safe(raw)||!safe(&raw.to_ascii_lowercase()){return Err(refused());}
    let skill=crate::text_import::candidate(name,raw).ok_or_else(refused)?;
    let (header,_)=raw.strip_prefix("---\n").and_then(|s|s.split_once("\n---\n")).ok_or_else(refused)?;
    let parsed:serde_yaml::Value=serde_yaml::from_str(header).map_err(|_|refused())?;
    if parsed.as_mapping().ok_or_else(refused)?.keys().any(|k|!matches!(k.as_str(),Some("name"|"description"|"version"))){return Err(refused());}
    let (fm,body)=FileSkillStore::parse_skill_file(raw).map_err(|_|refused())?;
    let offset=FileSkillStore::reviewed_body_offset(raw).map_err(|_|refused())?;
    if skill.category.is_some()||fm.category.is_some()||fm.name!=name||body!=skill.content||body!=raw[offset..]||
        body.len()>BODY_MAX||body.trim().is_empty()||fm.description!=skill.description
        ||fm.version.as_ref().is_some_and(|v|v.is_empty()||v.len()>32||!v.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'.'|b'-'|b'_'))||!safe(v)){
        return Err(refused());
    }
    crate::SkillGuard::default().validate_skill(&skill).map_err(|_|refused())?;
    let mut full=skill.clone();full.content=raw.into();
    crate::SkillGuard::default().validate_skill(&full).map_err(|_|refused())?;
    Ok(skill)
}

struct SelectedSnapshot{root:File,dir:File,device:u64,dir_id:(u64,u64),stamp:FileStamp,raw:String}
fn leaf_entries(dir:&File,stage:Option<(&str,(u64,u64))>,device:u64)->Result<(),SkillError>{
    let mut rows=rfs::Dir::read_from(dir).map_err(|_|refused())?;
    let mut count=0;
    while let Some(row)=rows.read(){
        count+=1;if count>8{return Err(refused());}
        let row=row.map_err(|_|refused())?;
        let name=row.file_name().to_str().map_err(|_|refused())?;
        if name=="."||name==".."{continue;}
        // Only the text-only portable leaf subset, not managed markers,
        // supporting files, scripts, unknown metadata or abandoned stages.
        match name{
            "SKILL.md"=>{},
            ".credential-write.lock"=>{let f=File::from(rfs::openat(dir,name,OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty()).map_err(|_|refused())?);FileStamp::capture(&f,device)?;},
            _ if stage.is_some_and(|(n,_)|n==name)=>{
                let f=File::from(rfs::openat(dir,name,OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty()).map_err(|_|refused())?);
                if FileStamp::capture(&f,device)?.id!=stage.unwrap().1{return Err(refused());}
            }
            _=>return Err(refused()),
        }
    }
    Ok(())
}
fn snapshot(scope:&StrictCreateRoot,name:&str,stage:Option<(&str,(u64,u64))>)->Result<SelectedSnapshot,SkillError>{
    let root=scope.current_root()?;
    let device=root.metadata()?.dev();
    refuse_catalog(&root)?;
    if !matches!(rfs::statat(&root,"SKILL.md",AtFlags::SYMLINK_NOFOLLOW),Err(rustix::io::Errno::NOENT)){return Err(refused());}
    let dir=child_dir(&root,name,device)?.ok_or_else(refused)?;
    let m=dir.metadata()?;
    let dir_id=(m.dev(),m.ino());
    if m.mode()&0o7777!=0o700{return Err(refused());}
    refuse_catalog(&dir)?;leaf_entries(&dir,stage,device)?;
    // Same bounded global namespace check as creation. The exact root
    // identity is the sole name exception; a leaf alias elsewhere refuses.
    strict_namespace(&root,name,device,None,Some(dir_id))?;
    let (stamp,bytes)=exact_file(&dir,"SKILL.md",device)?;
    let fresh=scope.current_root()?;
    let current=child_dir(&fresh,name,device)?.ok_or_else(refused)?;
    if !ImportStage::identical(&root,&fresh)||!ImportStage::identical(&dir,&current){return Err(refused());}
    refuse_catalog(&current)?;leaf_entries(&current,stage,device)?;
    let (other,again)=exact_file(&current,"SKILL.md",device)?;
    if stamp!=other||bytes!=again{return Err(refused());}
    Ok(SelectedSnapshot{root,dir,device,dir_id,stamp,raw:String::from_utf8(bytes).map_err(|_|refused())?})
}

/// Exact existing root skill only. Not cloneable or serializable; a host
/// still must separately authorize any model relay and subsequent patch.
pub struct PortableSkillPatchTarget{
    home:PathBuf,scope:StrictCreateRoot,policy:SkillsSettings,name:String,
    dir_id:(u64,u64),stamp:FileStamp,raw:String,revision:String,expires:Instant,
}
impl PortableSkillPatchTarget{
    pub fn prepare(home:&Path,policy:&SkillsSettings,name:&str)->Result<Self,SkillError>{
        if !eligible(name,policy){return Err(refused());}
        let scope=StrictCreateRoot::capture(home)?;
        let selected=snapshot(&scope,name,None)?;
        valid_document(name,&selected.raw,policy)?;
        let revision=FileSkillStore::new(home.join("skills")).reviewed_revision(Path::new(name),selected.raw.as_bytes())?;
        Ok(Self{home:home.into(),scope,policy:policy.clone(),name:name.into(),dir_id:selected.dir_id,
            stamp:selected.stamp,raw:selected.raw,revision,expires:Instant::now()+TTL})
    }
    pub fn name(&self)->&str{&self.name}
    pub fn revision(&self)->&str{&self.revision}
    fn verified(&self,stage:Option<(&str,(u64,u64))>)->Result<SelectedSnapshot,SkillError>{
        if Instant::now()>=self.expires{return Err(refused());}
        let s=snapshot(&self.scope,&self.name,stage)?;
        if s.dir_id!=self.dir_id||s.stamp!=self.stamp||s.raw!=self.raw||Instant::now()>=self.expires{return Err(refused());}
        Ok(s)
    }
    pub fn still_current(&self,home:&Path,policy:&SkillsSettings)->bool{
        home==self.home&&*policy==self.policy&&self.verified(None).is_ok()
    }
    pub fn propose(self,expected_revision:&str,old:&str,new:&str)->Result<ReviewedPortableSkillPatch,SkillError>{
        if expected_revision!=self.revision||old.len()>BODY_MAX||new.len()>BODY_MAX{return Err(refused());}
        self.verified(None)?;
        let offset=FileSkillStore::reviewed_body_offset(&self.raw)?;
        let body=crate::patch::replace_unique(&self.raw[offset..],old,new).map_err(|_|refused())?;
        if body.starts_with('\n')||body.trim().is_empty()||body.len()>BODY_MAX{return Err(refused());}
        let raw=format!("{}{body}",&self.raw[..offset]);
        valid_document(&self.name,&raw,&self.policy)?;
        let candidate_revision=FileSkillStore::new(self.home.join("skills")).reviewed_revision(Path::new(&self.name),raw.as_bytes())?;
        self.verified(None)?;
        Ok(ReviewedPortableSkillPatch{target:self,candidate:raw,candidate_revision,old:old.into(),new:new.into()})
    }
}

pub struct ReviewedPortableSkillPatch{
    target:PortableSkillPatchTarget,candidate:String,candidate_revision:String,old:String,new:String,
}
pub struct PortableSkillPatchReceipt{
    home:PathBuf,scope:StrictCreateRoot,policy:SkillsSettings,name:String,
    dir_id:(u64,u64),stamp:FileStamp,candidate_revision:String,
}
impl PortableSkillPatchReceipt{
    pub fn name(&self)->&str{&self.name}
    pub fn candidate_revision(&self)->&str{&self.candidate_revision}
    pub fn still_current(&self,home:&Path,policy:&SkillsSettings)->bool{
        if home!=self.home||*policy!=self.policy{return false;}
        snapshot(&self.scope,&self.name,None).is_ok_and(|s|s.dir_id==self.dir_id&&s.stamp==self.stamp&&
            FileSkillStore::new(home.join("skills")).reviewed_revision(Path::new(&self.name),s.raw.as_bytes()).is_ok_and(|r|r==self.candidate_revision))
    }
}
pub enum PortableSkillPatchOutcome{
    NotPublished,
    PublishedUncertain,
    Saved(PortableSkillPatchReceipt),
}
fn lock(parent:&File,name:&str,device:u64)->Result<ScopedPrivateLock,SkillError>{
    let file=File::from(rfs::openat(parent,name,OFlags::RDWR|OFlags::CREATE|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,
        Mode::RUSR|Mode::WUSR).map_err(|_|refused())?);
    FileStamp::capture(&file,device)?;
    rfs::flock(&file,rfs::FlockOperation::NonBlockingLockExclusive).map_err(|_|refused())?;
    let current=File::from(rfs::openat(parent,name,OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty()).map_err(|_|refused())?);
    if FileStamp::capture(&file,device)?!=FileStamp::capture(&current,device)?{return Err(refused());}
    Ok(ScopedPrivateLock(file))
}
fn lock_current(held:&ScopedPrivateLock,parent:&File,name:&str,device:u64)->Result<(),SkillError>{
    let fresh=File::from(rfs::openat(parent,name,OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty()).map_err(|_|refused())?);
    if FileStamp::capture(&held.0,device)?!=FileStamp::capture(&fresh,device)?{return Err(refused());}
    Ok(())
}
struct Stage<'a>{dir:&'a File,name:String,id:(u64,u64),published:bool}
impl Drop for Stage<'_>{
    fn drop(&mut self){if !self.published{ImportStage::unlink_owned(self.dir,&self.name,self.id);}}
}
impl ReviewedPortableSkillPatch{
    pub fn name(&self)->&str{self.target.name()}
    pub fn revision(&self)->&str{self.target.revision()}
    pub fn candidate_revision(&self)->&str{&self.candidate_revision}
    pub fn original_document(&self)->&str{&self.target.raw}
    pub fn candidate_document(&self)->&str{&self.candidate}
    pub fn old_literal(&self)->&str{&self.old}
    pub fn new_literal(&self)->&str{&self.new}
    pub fn still_current(&self,home:&Path,policy:&SkillsSettings)->bool{self.target.still_current(home,policy)}
    /// Purely synchronous mutation after a trusted separate explicit owner
    /// approval. The guard must not perform writes or reenter this store.
    /// Any unconfirmed rename or post-rename durability is uncertain; no
    /// retries/rollback. Not a generic tool grant.
    pub fn commit(self,home:&Path,policy:&SkillsSettings,current:impl Fn()->bool)->PortableSkillPatchOutcome{
        self.commit_inner(home,policy,current,|dir|dir.sync_all())
    }
    fn commit_inner(self,home:&Path,policy:&SkillsSettings,current:impl Fn()->bool,
        durability:impl FnOnce(&File)->std::io::Result<()>)->PortableSkillPatchOutcome{
        let guard=||std::panic::catch_unwind(std::panic::AssertUnwindSafe(&current)).unwrap_or(false)
            &&Instant::now()<self.target.expires;
        let mut attempted=false;
        let result=(||->Result<SelectedSnapshot,SkillError>{
            if home!=self.target.home||*policy!=self.target.policy||!guard(){return Err(refused());}
            let initial=self.target.verified(None)?;
            let _root_lock=lock(&initial.root,".text-import.lock",initial.device)?;
            let _file_lock=lock(&initial.dir,".credential-write.lock",initial.device)?;
            self.target.verified(None)?;
            let name=format!(".skill-patch-{}",uuid::Uuid::new_v4());
            let mut file=File::from(rfs::openat(&initial.dir,name.as_str(),OFlags::WRONLY|OFlags::CREATE|OFlags::EXCL|OFlags::NOFOLLOW|OFlags::CLOEXEC,
                Mode::RUSR|Mode::WUSR).map_err(|_|refused())?);
            let m=file.metadata()?;let id=(m.dev(),m.ino());
            let mut stage=Stage{dir:&initial.dir,name,id,published:false};
            FileStamp::capture(&file,initial.device)?;
            file.write_all(self.candidate.as_bytes())?;file.sync_all()?;
            let (staged,bytes)=exact_file(&initial.dir,&stage.name,initial.device)?;
            if staged.id!=stage.id||bytes!=self.candidate.as_bytes(){return Err(refused());}
            self.target.verified(Some((&stage.name,stage.id)))?;
            if !guard(){return Err(refused());}
            // Verify again after host guard to catch same-UID fixture races;
            // the final guard is read-only; no async or network here.
            self.target.verified(Some((&stage.name,stage.id)))?;
            let (check,bytes)=exact_file(&initial.dir,&stage.name,initial.device)?;
            if check!=staged||bytes!=self.candidate.as_bytes()||Instant::now()>=self.target.expires{return Err(refused());}
            lock_current(&_root_lock,&initial.root,".text-import.lock",initial.device)?;
            lock_current(&_file_lock,&initial.dir,".credential-write.lock",initial.device)?;
            // Last trusted authority check immediately before publication,
            // after all bounded filesystem and lock verification.
            if !guard(){return Err(refused());}
            attempted=true;
            rfs::renameat(&initial.dir,stage.name.as_str(),&initial.dir,"SKILL.md").map_err(|_|refused())?;
            stage.published=true;
            durability(&initial.dir)?;
            let published=snapshot(&self.target.scope,&self.target.name,None)?;
            if published.dir_id!=self.target.dir_id||published.stamp.id!=id||published.raw!=self.candidate{return Err(refused());}
            Ok(published)
        })();
        match result{
            Ok(s)=>PortableSkillPatchOutcome::Saved(PortableSkillPatchReceipt{home:self.target.home,scope:self.target.scope,
                policy:self.target.policy,name:self.target.name,dir_id:s.dir_id,stamp:s.stamp,candidate_revision:self.candidate_revision}),
            Err(_) if attempted=>PortableSkillPatchOutcome::PublishedUncertain,
            Err(_)=>PortableSkillPatchOutcome::NotPublished,
        }
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::{os::unix::fs::{PermissionsExt,symlink},sync::atomic::{AtomicUsize,Ordering}};
    const NAME:&str="review-guide";
    const DOC:&str="---\nname: review-guide\ndescription: Review facts. # owner comment\nversion: v1\n---\n\n# Review\nConfirm evidence before advice.\nKeep this line.\n";
    fn private_dir(path:&Path){std::fs::create_dir(path).unwrap();std::fs::set_permissions(path,std::fs::Permissions::from_mode(0o700)).unwrap();}
    fn private_file(path:&Path,text:&str){std::fs::write(path,text).unwrap();std::fs::set_permissions(path,std::fs::Permissions::from_mode(0o600)).unwrap();}
    fn fixture()->(tempfile::TempDir,PathBuf,PathBuf){
        let tmp=tempfile::tempdir().unwrap();
        let home=tmp.path().canonicalize().unwrap().join("profile");private_dir(&home);
        private_dir(&home.join("skills"));private_dir(&home.join("skills").join(NAME));
        let path=home.join("skills").join(NAME).join("SKILL.md");private_file(&path,DOC);
        (tmp,home,path)
    }
    fn proposal(home:&Path)->ReviewedPortableSkillPatch{
        let target=PortableSkillPatchTarget::prepare(home,&SkillsSettings::default(),NAME).unwrap();
        let rev=target.revision().to_owned();
        target.propose(&rev,"Confirm evidence","Verify evidence").unwrap()
    }
    fn no_stage(path:&Path){
        assert!(std::fs::read_dir(path.parent().unwrap()).unwrap().all(|e|!e.unwrap().file_name().to_string_lossy().starts_with(".skill-patch-")));
    }
    #[test]
    fn held_portable_patch_exact_literal_preserves_raw_header_and_confirms_reopened_revision(){
        let (_tmp,home,path)=fixture();let policy=SkillsSettings::default();
        let patch=proposal(&home);
        let expected=DOC.replace("Confirm evidence","Verify evidence");let candidate=patch.candidate_revision().to_owned();
        assert_eq!(patch.original_document(),DOC);assert_eq!(patch.candidate_document(),expected);
        assert_eq!(patch.old_literal(),"Confirm evidence");assert_eq!(patch.new_literal(),"Verify evidence");
        assert_ne!(patch.revision(),patch.candidate_revision());
        assert_eq!(std::fs::read_to_string(&path).unwrap(),DOC);
        let PortableSkillPatchOutcome::Saved(receipt)=patch.commit(&home,&policy,||true)else{panic!("actual selected patch saved");};
        assert_eq!(receipt.name(),NAME);assert_eq!(receipt.candidate_revision(),candidate);
        assert_eq!(std::fs::read_to_string(&path).unwrap(),expected);assert!(receipt.still_current(&home,&policy));no_stage(&path);
        let reopened=PortableSkillPatchTarget::prepare(&home,&policy,NAME).unwrap();assert_eq!(reopened.revision(),candidate);
        private_file(&path,DOC);assert!(!receipt.still_current(&home,&policy));
    }
    #[test]
    fn held_portable_patch_refuses_invalid_managed_collision_and_policy_before_mutation(){
        for mode in 0..12{
            let (_tmp,home,path)=fixture();let mut policy=SkillsSettings::default();
            let mut name=NAME;
            match mode{
                0=>name="../review-guide",
                1=>name="ops/review-guide",
                2=>policy.disabled.push(NAME.into()),
                3=>private_file(&path.parent().unwrap().join(".catalog"),"fixture"),
                4=>private_file(&path.parent().unwrap().join(".provenance"),"fixture"),
                5=>private_file(&path.parent().unwrap().join(".pinned"),"fixture"),
                6=>private_file(&path,&DOC.replace("version: v1","version: v1\nmanaged: true")),
                7=>private_dir(&home.join("skills").join("Review-Guide")),
                8=>{private_dir(&home.join("skills/ops"));private_dir(&home.join("skills/ops").join(NAME));},
                9=>{std::fs::rename(&path,home.join("outside")).unwrap();symlink(home.join("outside"),&path).unwrap();},
                10=>{std::fs::hard_link(&path,home.join("outside")).unwrap();},
                _=>std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o644)).unwrap(),
            }
            assert!(PortableSkillPatchTarget::prepare(&home,&policy,name).is_err(),"mode {mode}");
            assert!(!home.join("skills/.text-import.lock").exists());assert!(!path.parent().unwrap().join(".credential-write.lock").exists());
        }
        for (old,new) in [("Confirm  evidence","Verify"),("Confirm evidence","Confirm evidence"),("","new"),("Confirm evidence","postgres://fixture:syntheticSecret@localhost/example"),("Confirm evidence","rm -rf /")]{
            let (_tmp,home,path)=fixture();let target=PortableSkillPatchTarget::prepare(&home,&SkillsSettings::default(),NAME).unwrap();let rev=target.revision().to_owned();
            assert!(target.propose(&rev,old,new).is_err());assert_eq!(std::fs::read_to_string(&path).unwrap(),DOC);
        }
        let (_tmp,home,path)=fixture();private_file(&path,&DOC.replace("Keep this line.","Confirm evidence."));
        let target=PortableSkillPatchTarget::prepare(&home,&SkillsSettings::default(),NAME).unwrap();let rev=target.revision().to_owned();
        assert!(target.propose(&rev,"Confirm evidence","Verify").is_err());
    }
    #[test]
    fn held_portable_patch_refuses_same_byte_physical_replacement_and_expired_or_wrong_scope(){
        for mode in 0..6{
            let (_tmp,home,path)=fixture();let mut patch=proposal(&home);let policy=SkillsSettings::default();
            match mode{
                0=>{std::fs::rename(&path,path.with_file_name("old-doc")).unwrap();private_file(&path,DOC);},
                1=>{let leaf=path.parent().unwrap();std::fs::rename(leaf,leaf.with_file_name("old-leaf")).unwrap();private_dir(leaf);private_file(&path,DOC);},
                2=>{let root=home.join("skills");std::fs::rename(&root,home.join("old-root")).unwrap();private_dir(&root);private_dir(path.parent().unwrap());private_file(&path,DOC);},
                3=>{std::fs::rename(&home,home.with_file_name("old-profile")).unwrap();private_dir(&home);private_dir(&home.join("skills"));private_dir(path.parent().unwrap());private_file(&path,DOC);},
                4=>patch.target.expires=Instant::now()-Duration::from_secs(1),
                _=>{let other=home.with_file_name("other");private_dir(&other);assert!(matches!(patch.commit(&other,&policy,||true),PortableSkillPatchOutcome::NotPublished));assert_eq!(std::fs::read_to_string(&path).unwrap(),DOC);continue;},
            }
            assert!(!patch.still_current(&home,&policy));
            assert!(matches!(patch.commit(&home,&policy,||true),PortableSkillPatchOutcome::NotPublished),"mode {mode}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(),DOC);
        }
    }
    #[test]
    fn held_portable_patch_lock_contention_final_veto_and_uncertain_durability(){
        for mode in 0..6{
            let (_tmp,home,path)=fixture();let patch=proposal(&home);let policy=SkillsSettings::default();
            let calls=AtomicUsize::new(0);
            let selected=patch.target.verified(None).unwrap();
            let lock_target=match mode{0=>Some(lock(&selected.root,".text-import.lock",selected.device).unwrap()),1=>Some(lock(&selected.dir,".credential-write.lock",selected.device).unwrap()),_=>None};
            let outcome=patch.commit_inner(&home,&policy,||{
                let n=calls.fetch_add(1,Ordering::SeqCst);
                if mode==2&&n>0{assert!(std::fs::read_dir(path.parent().unwrap()).unwrap().any(|e|e.unwrap().file_name().to_string_lossy().starts_with(".skill-patch-")));return false;}
                if mode==3&&n>0{private_file(&path,&DOC.replace("Keep this line.","Other owner change."));}
                if mode==5&&n==2{return false;}
                true
            },|dir|if mode==4{Err(std::io::Error::other("synthetic directory sync failure"))}else{dir.sync_all()});
            drop(lock_target);
            if mode==4{
                assert!(matches!(outcome,PortableSkillPatchOutcome::PublishedUncertain));
                assert_eq!(std::fs::read_to_string(&path).unwrap(),DOC.replace("Confirm evidence","Verify evidence"));
            }else{
                assert!(matches!(outcome,PortableSkillPatchOutcome::NotPublished));
                assert_eq!(std::fs::read_to_string(&path).unwrap(),if mode==3{DOC.replace("Keep this line.","Other owner change.")}else{DOC.into()});
            }
            if mode==5{assert_eq!(calls.load(Ordering::SeqCst),3);assert_eq!(std::fs::read_to_string(&path).unwrap(),DOC);}
            no_stage(&path);
        }
    }
}

//! Held selected-profile prompt source capture. No environment, discovery,
//! writes, provider grant, or permission to send these bytes.
use crate::{
    curated_memory::{CuratedMemory, Target},
    private_file::{
        read_reviewed_memory_target, read_reviewed_profile_config,
        read_reviewed_profile_personality, read_reviewed_profile_soul, ProfileConfigRevision,
    },
    project_registry::safe_reviewed_conversation_text,
    GatewayConfig,
};
use sha2::{Digest, Sha256};
use std::{io, path::{Path, PathBuf}};

fn refuse()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"Selected profile prompt is unavailable, unsafe or changed.")}
#[derive(PartialEq,Eq)]
struct Text {
    body:Option<String>,
    revision:ProfileConfigRevision,
}
fn text((raw,revision):(Option<Vec<u8>>,ProfileConfigRevision))->io::Result<Text>{
    let body=raw.map(|raw|{
        let body=String::from_utf8(raw).map_err(|_|refuse())?;
        if body.trim().is_empty()||!safe_reviewed_conversation_text(&body)
            ||body.chars().any(|c|matches!(c,'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')){
            return Err(refuse());
        }
        Ok(body)
    }).transpose()?;
    Ok(Text{body,revision})
}
fn memory(home:&Path,target:Target)->io::Result<Option<Text>>{
    let read=||read_reviewed_memory_target(home,target,8192);
    let first=match read(){Ok(x)=>x,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e)};
    let selected=text(first)?;
    if let Some(body)=&selected.body{
        let reviewed=CuratedMemory::new(home.to_owned()).reviewed_snapshot(target).map_err(|_|refuse())?;
        if reviewed.body()!=body{return Err(refuse());}
    }
    if text(read()?)?!=selected{return Err(refuse());}
    Ok(Some(selected))
}
#[derive(PartialEq,Eq)]
pub struct ProfilePromptFiles{
    home:PathBuf,
    config:ProfileConfigRevision,
    config_hash:[u8;32],
    soul:Text,
    personality_name:Option<String>,
    personality:Option<Text>,
    memory:Option<Text>,
    user:Option<Text>,
}
impl ProfilePromptFiles{
    fn sample(home:&Path)->io::Result<Self>{
        let (raw,config)=read_reviewed_profile_config(home)?;
        let raw=raw.ok_or_else(refuse)?;
        let value:serde_yaml::Value=serde_yaml::from_slice(&raw).map_err(|_|refuse())?;
        let map=value.as_mapping().ok_or_else(refuse)?;
        // These upstream memory-policy shapes are not yet interpreted by the
        // reviewed native profile; never disregard an explicit opt-out.
        if ["memory","memory_enabled","user_profile_enabled","memory_provider"].iter()
            .any(|key|map.contains_key(&serde_yaml::Value::String((*key).into()))){return Err(refuse());}
        let decoded:GatewayConfig=serde_yaml::from_slice(&raw).map_err(|_|refuse())?;
        crate::validate_config(&decoded).map_err(|_|refuse())?;
        // Custom system prompt and named external memory/provider plugins
        // remain later parity work, never silently reinterpreted.
        if decoded.system_prompt.is_some(){return Err(refuse());}
        let soul=text(read_reviewed_profile_soul(home)?)?;
        let personality_name=decoded.personality.as_deref().map(str::to_ascii_lowercase);
        let personality=personality_name.as_deref().map(|slug|{
            read_reviewed_profile_personality(home,slug)?.map(text).transpose()
        }).transpose()?.flatten();
        let memory_notes=memory(home,Target::Memory)?;
        let user=memory(home,Target::User)?;
        // Every selected fixed source is on the exact owner profile device;
        // SOUL is a direct child of that physical profile root. Child roots
        // retain their own physical identities in each typed observation.
        let root=config.root_identity();
        if soul.revision.root_identity()!=root
            ||[&personality,&memory_notes,&user].iter().any(|value|value.as_ref().is_some_and(|t|t.revision.root_identity().0!=root.0)){
            return Err(refuse());
        }
        let (after,after_revision)=read_reviewed_profile_config(home)?;
        if after.as_deref()!=Some(raw.as_slice())||after_revision!=config{return Err(refuse());}
        Ok(Self{home:home.to_owned(),config,config_hash:Sha256::digest(raw).into(),
            soul,personality_name,personality,memory:memory_notes,user})
    }
    /// Only explicit owner-selected normal profile. Missing optional files
    /// are captured, not created. Unsafe/malformed files refuse the whole view.
    pub fn capture(home:&Path)->io::Result<Self>{
        let first=Self::sample(home)?;
        if Self::sample(home)?!=first{return Err(refuse());}
        Ok(first)
    }
    pub fn still_current(&self)->bool{Self::capture(&self.home).is_ok_and(|x|&x==self)}
    pub fn config_hash(&self)->[u8;32]{self.config_hash}
    /// Trusted host-only source proof. Excludes the config file's own
    /// physical revision so reviewed policy publication does not stale itself.
    /// Fixed source revisions include content digest and exact absence.
    pub fn policy_source_digest(&self)->Option<[u8;32]>{
        let optional=|value:&Option<Text>|->Option<Option<[u8;32]>>{
            match value{Some(t)=>Some(Some(t.revision.profile_prompt_source_digest()?)),None=>Some(None)}
        };
        let bytes=serde_json::to_vec(&(self.soul.revision.profile_prompt_source_digest()?,
            &self.personality_name,optional(&self.personality)?,optional(&self.memory)?,optional(&self.user)?)).ok()?;
        let mut hash=Sha256::new();hash.update(b"nero-profile-prompt-files-v1\0");hash.update(bytes);
        Some(hash.finalize().into())
    }
    pub fn soul(&self)->Option<&str>{self.soul.body.as_deref()}
    pub fn personality_name(&self)->Option<&str>{self.personality_name.as_deref()}
    pub fn personality(&self)->Option<&str>{self.personality.as_ref().and_then(|p|p.body.as_deref())}
    pub fn memory(&self)->Option<&str>{self.memory.as_ref().and_then(|p|p.body.as_deref())}
    pub fn user(&self)->Option<&str>{self.user.as_ref().and_then(|p|p.body.as_deref())}
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::os::unix::fs::{symlink,PermissionsExt};
    fn fixture()->(tempfile::TempDir,PathBuf){
        let tmp=tempfile::tempdir().unwrap();let home=tmp.path().canonicalize().unwrap();
        std::fs::set_permissions(&home,std::fs::Permissions::from_mode(0o700)).unwrap();
        crate::private_file::write_private_file(&home.join("config.yaml"),serde_yaml::to_string(&GatewayConfig::default()).unwrap().as_bytes()).unwrap();
        (tmp,home)
    }
    #[test]
    fn fixed_profile_prompt_absence_stale_note_and_same_byte_replace(){
        let (_tmp,home)=fixture();
        let empty=ProfilePromptFiles::capture(&home).unwrap();
        assert!(empty.soul().is_none()&&empty.memory().is_none()&&empty.user().is_none());
        assert!(!home.join("memories").exists());assert!(empty.still_current());
        CuratedMemory::new(home.clone()).edit(Target::Memory,crate::curated_memory::Edit::Add("Synthetic remembered detail")).unwrap();
        assert!(!empty.still_current());
        let with_note=ProfilePromptFiles::capture(&home).unwrap();assert!(with_note.memory().is_some());
        let path=home.join("memories/MEMORY.md");
        let raw=std::fs::read(&path).unwrap();crate::private_file::write_private_file(&path,&raw).unwrap();
        assert!(!with_note.still_current());
        let path=home.join("SOUL.md");crate::private_file::write_private_file(&path,b"Selected fixture persona").unwrap();
        let with_soul=ProfilePromptFiles::capture(&home).unwrap();
        assert_eq!(with_soul.soul(),Some("Selected fixture persona"));
        crate::private_file::write_private_file(&path,b"Selected fixture persona").unwrap();assert!(!with_soul.still_current());
    }
    #[test]
    fn fixed_profile_prompt_unsafe_sources_and_unsupported_policy_refused(){
        let (_tmp,home)=fixture();
        let decoy=home.join("not-a-persona");crate::private_file::write_private_file(&decoy,b"Synthetic decoy").unwrap();
        symlink(&decoy,home.join("SOUL.md")).unwrap();assert!(ProfilePromptFiles::capture(&home).is_err());
        std::fs::remove_file(home.join("SOUL.md")).unwrap();
        crate::private_file::write_private_file(&home.join("SOUL.md"),b"postgres://fixture:syntheticSecret@localhost/example").unwrap();
        assert!(ProfilePromptFiles::capture(&home).is_err());
        std::fs::remove_file(home.join("SOUL.md")).unwrap();
        let mut cfg=GatewayConfig::default();cfg.system_prompt=Some("Custom system prompt fixture".into());
        crate::private_file::write_private_file(&home.join("config.yaml"),serde_yaml::to_string(&cfg).unwrap().as_bytes()).unwrap();
        assert!(ProfilePromptFiles::capture(&home).is_err());
        crate::private_file::write_private_file(&home.join("config.yaml"),b"memory:\n  memory_enabled: false\n").unwrap();
        assert!(ProfilePromptFiles::capture(&home).is_err());
    }
}

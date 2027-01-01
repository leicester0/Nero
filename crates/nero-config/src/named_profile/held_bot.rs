//! Linux-only held bot creation and metadata catalogue. No runtime selection,
//! model invocation, environment resolution, worker launch or provider grant.
//! A host must supply its trusted explicit owner root and approval guard.
use super::{private_directory, private_identity, Identity, NamedProfile, SelectionError};
use crate::local_model_setup::{configured_models, safe_configured_label, valid_model, ConfiguredModelSelection};
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Instant,
};

fn dir_mode()->Mode {Mode::RUSR|Mode::WUSR|Mode::XUSR}
fn file_mode()->Mode {Mode::RUSR|Mode::WUSR}
const LIMIT: usize = 256;
const MAX_BYTES: usize = 8192;
const CONFIG: &str = "config.yaml";
const MANIFEST: &str = "bot-metadata.json";
const LOCK: &str = ".held-bot-catalog.lock";
fn refused() -> SelectionError { SelectionError::Unavailable }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldBotMetadata {
    pub id: String,
    pub display_name: String,
    pub model: String,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    id: String,
    display_name: String,
    model: String,
    port: u16,
    state: String,
}
impl Manifest {
    fn projected(&self) -> HeldBotMetadata {
        HeldBotMetadata {id:self.id.clone(), display_name:self.display_name.clone(),model:self.model.clone()}
    }
    fn valid(&self,id:&str)->bool{
        self.version==1 && self.id==id && bot_id(id) && display_valid(&self.display_name)
            && safe_configured_label(&self.model,true) && valid_model(&self.model)
            && self.port!=0 && self.state=="held"
    }
}
fn bot_id(id:&str)->bool{
    id.strip_prefix("bot-").is_some_and(|s|s.len()==32 && s.bytes().all(|b|b.is_ascii_digit()||matches!(b,b'a'..=b'f')))
        && super::valid_name(id)
}
fn display_valid(name:&str)->bool{
    !name.is_empty() && name.len()<=64 && name.trim()==name
        && name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        && name.split(' ').all(|part|safe_configured_label(part,false))
        && crate::curated_memory::safe_prompt_entry(name)
}
fn id_of(dir:&File)->Result<Identity,SelectionError>{
    let m=dir.metadata().map_err(|_|refused())?;
    if !m.is_dir() || m.uid()!=rustix::process::geteuid().as_raw() || m.mode()&0o7777!=0o700 {return Err(refused());}
    Ok(Identity{dev:m.dev(),ino:m.ino(),uid:m.uid()})
}
fn child(parent:&File,name:&str,device:u64)->Result<Option<File>,SelectionError>{
    let fd=match fs::openat(parent,name,OFlags::RDONLY|OFlags::DIRECTORY|OFlags::NOFOLLOW|OFlags::CLOEXEC,Mode::empty()){
        Ok(fd)=>fd,Err(Errno::NOENT)=>return Ok(None),Err(_)=>return Err(refused()),
    };
    let file=File::from(fd);
    if id_of(&file)?.dev!=device{return Err(refused());}
    Ok(Some(file))
}
fn catalog(root:&File)->Result<Option<File>,SelectionError>{
    child(root,"profiles",id_of(root)?.dev)
}
fn file_checked(file:&File,device:u64)->Result<std::fs::Metadata,SelectionError>{
    let m=file.metadata().map_err(|_|refused())?;
    if !m.is_file()||m.uid()!=rustix::process::geteuid().as_raw()||m.mode()&0o7777!=0o600
        ||m.nlink()!=1||m.dev()!=device||m.len()>MAX_BYTES as u64{return Err(refused());}
    Ok(m)
}
fn read_entry(dir:&File,name:&str,device:u64)->Result<Vec<u8>,SelectionError>{
    let open=||fs::openat(dir,name,OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty())
        .map(File::from).map_err(|_|refused());
    let file=open()?;
    let before=file_checked(&file,device)?;
    let mut raw=Vec::new();
    (&file).take(MAX_BYTES as u64+1).read_to_end(&mut raw).map_err(|_|refused())?;
    let after=file_checked(&file,device)?;
    let again=file_checked(&open()?,device)?;
    let stamp=|m:&std::fs::Metadata|(m.dev(),m.ino(),m.len(),m.mtime(),m.mtime_nsec(),m.ctime(),m.ctime_nsec());
    if raw.len()>MAX_BYTES||stamp(&before)!=stamp(&after)||stamp(&after)!=stamp(&again){return Err(refused());}
    Ok(raw)
}
// Stable owner-root lock, never unlinked. All cooperating creation processes
// serialize even before an absent catalog is initialized.
fn create_lock(root:&File,device:u64)->Result<(crate::profile_lock::ProfileLock,(u64,u64)),SelectionError>{
    let file=File::from(fs::openat(root,LOCK,OFlags::RDWR|OFlags::CREATE|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,file_mode())
        .map_err(|_|refused())?);
    let m=file_checked(&file,device)?;
    if m.len()!=0{return Err(refused());}
    let identity=(m.dev(),m.ino());
    let guard=crate::profile_lock::ProfileLock::acquire(file).map_err(|_|refused())?;
    if !lock_current(root,device,identity){return Err(refused());}
    Ok((guard,identity))
}
fn lock_current(root:&File,device:u64,identity:(u64,u64))->bool{
    fs::openat(root,LOCK,OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty()).ok()
        .and_then(|fd|file_checked(&File::from(fd),device).ok())
        .is_some_and(|m|m.len()==0&&(m.dev(),m.ino())==identity)
}
fn write_entry(dir:&File,name:&str,raw:&[u8],device:u64,created:&mut Option<(u64,u64)>)->Result<(),SelectionError>{
    if raw.len()>MAX_BYTES{return Err(refused());}
    let fd=fs::openat(dir,name,OFlags::WRONLY|OFlags::CREATE|OFlags::EXCL|OFlags::NOFOLLOW|OFlags::CLOEXEC,file_mode())
        .map_err(|_|refused())?;
    let mut file=File::from(fd);
    let identity=file_checked(&file,device)?;
    *created=Some((identity.dev(),identity.ino()));
    file.write_all(raw).map_err(|_|refused())?;
    file.sync_all().map_err(|_|refused())
}
fn names(dir:&File)->Result<Vec<String>,SelectionError>{
    let mut names=Vec::new();
    for entry in fs::Dir::read_from(dir).map_err(|_|refused())? {
        let entry=entry.map_err(|_|refused())?;
        let name=entry.file_name().to_str().map_err(|_|refused())?;
        if matches!(name,"."|".."){continue;}
        if names.len()>=LIMIT{return Err(refused());}
        names.push(name.to_owned());
    }
    names.sort_unstable();Ok(names)
}
fn held_config(model:&str,port:u16)->Result<Vec<u8>,SelectionError>{
    if !safe_configured_label(model,true)||!valid_model(model)||port==0{return Err(SelectionError::Config);}
    // Construct from only validated scalars. No source YAML copying, ambient
    // loader/merge, arbitrary endpoint, credentials, inherited permissions.
    let raw=format!("model: 'nero-local:{model}'\nllm_providers:\n  nero-local:\n    base_url: 'http://127.0.0.1:{port}/v1'\ntools: []\nagent:\n  background_review_enabled: false\nnative_reviewed_agent: false\nnative_utc_pilot: false\nnative_utc_reply_pilot: false\n");
    let cfg:crate::GatewayConfig=serde_yaml::from_str(&raw).map_err(|_|SelectionError::Config)?;
    crate::validate_config(&cfg).map_err(|_|SelectionError::Config)?;
    if !cfg.tools.is_empty()||cfg.agent.background_review_enabled||cfg.native_reviewed_agent||cfg.native_utc_pilot
        ||cfg.native_utc_reply_pilot||cfg.native_reviewed_history.is_some()||cfg.native_reviewed_profile_context.is_some()
        ||cfg.native_conversation_default.is_some()||cfg.native_reviewed_timing.is_some()||!cfg.platforms.is_empty()
        ||!cfg.mcp_servers.is_empty()||cfg.proxy.is_some()||cfg.streaming.enabled||cfg.smart_model_routing.enabled
        ||cfg.home_dir.is_some()||cfg.llm_providers.len()!=1{return Err(SelectionError::Config);}
    // Recheck eligibility using the existing reviewed local destination
    // validator, but never enable that flag in the persisted child config.
    let mut candidate=cfg;
    candidate.native_reviewed_agent=true;
    let route=crate::reviewed_local::reviewed_local_destination(&candidate).ok_or(SelectionError::Config)?;
    if route.model!=model||route.base!=format!("http://127.0.0.1:{port}/v1"){return Err(SelectionError::Config);}
    Ok(raw.into_bytes())
}
fn capture_catalog(root:&File)->Result<Option<Identity>,SelectionError>{
    catalog(root)?.as_ref().map(id_of).transpose()
}
/// Opaque one-use review. Raw configs, revisions and endpoints never leak in
/// Debug/serialization; a transport may show the safe model and exact local
/// destination to the owner. This receipt grants no runtime authority.
pub struct HeldBotReview {
    root:PathBuf,
    root_id:Identity,
    catalog_id:Option<Identity>,
    source:NamedProfile,
    selection:ConfiguredModelSelection,
    route:String,
    manifest:Manifest,
    expires:Instant,
}
impl HeldBotReview{
    pub fn metadata(&self)->HeldBotMetadata{self.manifest.projected()}
    pub fn source_route(&self)->&str{&self.route}
    pub fn endpoint(&self)->String{format!("http://127.0.0.1:{}/v1",self.manifest.port)}
    pub fn expires(&self)->Instant{self.expires}
    fn source_current(&self)->bool{
        self.expires>Instant::now() && self.source.revalidate().is_ok()
            && private_identity(&self.root).is_ok_and(|id|id==self.root_id)
            && self.selection.entries(self.source.home()).is_some_and(|entries|entries.iter().any(|entry|
                entry.route==self.route && entry.model==self.manifest.model && entry.endpoint==self.endpoint()))
            && self.expires>Instant::now()
    }
    pub fn still_current(&self)->bool{
        self.source_current()&&private_directory(&self.root).and_then(|root|capture_catalog(&root)).is_ok_and(|id|id==self.catalog_id)
            && self.expires>Instant::now()
    }
}
/// No filesystem mutations or model discovery during review. The route is
/// selected only from the source profile's exact configured-local catalogue.
pub fn review_create(root:&Path,source_id:&str,display_name:&str,route:&str)->Result<HeldBotReview,SelectionError>{
    if !display_valid(display_name){return Err(SelectionError::InvalidName);}
    let root_fd=private_directory(root)?;
    let root_id=id_of(&root_fd)?;
    let catalog_id=capture_catalog(&root_fd)?;
    let source=NamedProfile::select(root,source_id)?;
    let selection=configured_models(source.home()).map_err(|_|SelectionError::Config)?;
    let entry=selection.entries(source.home()).and_then(|entries|entries.iter().find(|entry|entry.route==route))
        .ok_or(SelectionError::Config)?;
    let port=entry.endpoint.strip_prefix("http://127.0.0.1:").and_then(|v|v.strip_suffix("/v1"))
        .and_then(|v|v.parse::<u16>().ok()).filter(|p|*p!=0).ok_or(SelectionError::Config)?;
    let manifest=Manifest{version:1,id:format!("bot-{}",uuid::Uuid::new_v4().simple()),display_name:display_name.into(),
        model:entry.model.clone(),port,state:"held".into()};
    if !manifest.valid(&manifest.id){return Err(SelectionError::Config);}
    held_config(&manifest.model,port)?;
    let expires=selection.expires();
    let review=HeldBotReview{root:root.into(),root_id,catalog_id,source,selection,route:route.into(),manifest,expires};
    if !review.still_current(){return Err(refused());}
    Ok(review)
}
/// Never conflate unresolved staging or post-publication durability/identity
/// failures with definite refusal. An uncertain caller must inspect, not retry.
#[derive(Clone,Debug,PartialEq,Eq)]
pub enum CreateOutcome{Created(HeldBotMetadata),Refused,PublicationUncertain}
fn exact_stage(dir:&File,device:u64,id:Identity,config:&[u8],manifest:&[u8])->Result<(),SelectionError>{
    if id_of(dir)?!=id||names(dir)?!=vec![MANIFEST.to_owned(),CONFIG.to_owned()]
        ||read_entry(dir,CONFIG,device)?!=config||read_entry(dir,MANIFEST,device)?!=manifest{return Err(refused());}
    Ok(())
}
fn cleanup_stage(parent:&File,dir:&File,stage:&str,device:u64,id:Identity,created:[Option<(u64,u64)>;2])->bool{
    // Only our fixed entries in the exact still-named staging directory;
    // never recursively delete or touch a final target.
    let same=||child(parent,stage,device).ok().flatten().and_then(|f|id_of(&f).ok())==Some(id);
    if !same(){return false;}
    for (filename,expected) in [CONFIG,MANIFEST].into_iter().zip(created) {
        if !same(){return false;}
        // A replaced or unsafe entry is not ours. It must not be unlinked.
        if expected.is_some() && fs::openat(dir,filename,OFlags::RDONLY|OFlags::NONBLOCK|OFlags::NOFOLLOW|OFlags::CLOEXEC,Mode::empty()).ok()
            .and_then(|fd|file_checked(&File::from(fd),device).ok()).map(|m|(m.dev(),m.ino()))==expected{
            let _=fs::unlinkat(dir,filename,AtFlags::empty());
        }
    }
    same() && fs::unlinkat(parent,stage,AtFlags::REMOVEDIR).is_ok() && parent.sync_all().is_ok()
}
/// Consume the review with an additional host-supplied owner approval guard.
/// The guard is checked at the last possible moment before rename, after
/// staging, source revision and physical catalog checks; no model/task launch.
pub fn commit_create(review:HeldBotReview,owner_current:impl Fn()->bool)->CreateOutcome{
    let current=||std::panic::catch_unwind(std::panic::AssertUnwindSafe(&owner_current)).unwrap_or(false);
    if !review.still_current()||!current(){return CreateOutcome::Refused;}
    let Ok(root)=private_directory(&review.root)else{return CreateOutcome::Refused;};
    if id_of(&root).ok()!=Some(review.root_id){return CreateOutcome::Refused;}
    let Ok((_lock,lock_id))=create_lock(&root,review.root_id.dev)else{return CreateOutcome::Refused;};
    if !review.still_current(){return CreateOutcome::Refused;}
    let mut created_catalog=false;
    let parent=match catalog(&root){
        Ok(Some(dir)) if id_of(&dir).ok()==review.catalog_id=>dir,
        Ok(None) if review.catalog_id.is_none()=>{
            if !review.still_current()||!current(){return CreateOutcome::Refused;}
            if fs::mkdirat(&root,"profiles",dir_mode()).is_err(){return CreateOutcome::Refused;}
            created_catalog=true;
            let Ok(Some(dir))=catalog(&root)else{return CreateOutcome::PublicationUncertain;};dir
        }
        _=>return CreateOutcome::Refused,
    };
    let Ok(parent_id)=id_of(&parent)else{return if created_catalog{CreateOutcome::PublicationUncertain}else{CreateOutcome::Refused};};
    let device=parent_id.dev;
    let catalog_current=||private_directory(&review.root).is_ok_and(|r|id_of(&r).ok()==Some(review.root_id)
        &&capture_catalog(&r).ok()==Some(Some(parent_id))&&lock_current(&r,review.root_id.dev,lock_id));
    let cleanup_catalog=||!created_catalog||(catalog_current()&&names(&parent).is_ok_and(|names|names.is_empty())
        &&fs::unlinkat(&root,"profiles",AtFlags::REMOVEDIR).is_ok()&&root.sync_all().is_ok());
    let refuse_clean=||if cleanup_catalog(){CreateOutcome::Refused}else{CreateOutcome::PublicationUncertain};
    // Bound the existing namespace including legacy names, any quarantined
    // staging names and our single new directory entry. That guarantees a
    // successful cooperating create cannot make bounded catalogue reads fail.
    if !catalog_current()||!names(&parent).is_ok_and(|rows|rows.len()<LIMIT){return refuse_clean();}
    let Ok(config)=held_config(&review.manifest.model,review.manifest.port)else{return refuse_clean();};
    let Ok(manifest)=serde_json::to_vec(&review.manifest)else{return refuse_clean();};
    let stage=format!(".pending-{}",uuid::Uuid::new_v4().simple());
    if !catalog_current()||fs::mkdirat(&parent,stage.as_str(),dir_mode()).is_err(){return refuse_clean();}
    let Ok(Some(dir))=child(&parent,&stage,device)else{return CreateOutcome::PublicationUncertain;};
    let Ok(stage_id)=id_of(&dir)else{return CreateOutcome::PublicationUncertain;};
    let mut created=[None,None];
    let staged=(||{
        write_entry(&dir,CONFIG,&config,device,&mut created[0])?;
        write_entry(&dir,MANIFEST,&manifest,device,&mut created[1])?;
        dir.sync_all().map_err(|_|refused())?;
        if !review.source_current()||!catalog_current(){return Err(refused());}
        let check=child(&parent,&stage,device)?.ok_or_else(refused)?;
        exact_stage(&check,device,stage_id,&config,&manifest)?;
        if !names(&parent)?.iter().any(|entry|entry==&stage)||!review.source_current()||!catalog_current(){return Err(refused());}
        let check=child(&parent,&stage,device)?.ok_or_else(refused)?;
        exact_stage(&check,device,stage_id,&config,&manifest)?;
        // The bounded names() call includes our staged directory. Owner
        // approval is the final trusted predicate after filesystem checks;
        // only the expiry clock is read before atomic no-clobber rename.
        if !names(&parent)?.iter().any(|entry|entry==&stage)||!current()||review.expires<=Instant::now(){return Err(refused());}
        Ok(())
    })();
    if staged.is_err(){return if cleanup_stage(&parent,&dir,&stage,device,stage_id,created){refuse_clean()}else{CreateOutcome::PublicationUncertain};}
    match fs::renameat_with(&parent,stage.as_str(),&parent,review.manifest.id.as_str(),RenameFlags::NOREPLACE){
        Ok(())=>{}
        Err(Errno::EXIST)=>return if cleanup_stage(&parent,&dir,&stage,device,stage_id,created){refuse_clean()}else{CreateOutcome::PublicationUncertain},
        Err(_)=>return CreateOutcome::PublicationUncertain,
    }
    if parent.sync_all().is_err()||root.sync_all().is_err()||!catalog_current(){return CreateOutcome::PublicationUncertain;}
    let Ok(Some(final_dir))=child(&parent,&review.manifest.id,device)else{return CreateOutcome::PublicationUncertain;};
    if exact_stage(&final_dir,device,stage_id,&config,&manifest).is_err()
        ||!catalog_current()||!review.source_current()||NamedProfile::select(&review.root,&review.manifest.id).is_err(){
        return CreateOutcome::PublicationUncertain;
    }
    CreateOutcome::Created(review.manifest.projected())
}
fn read_managed(root:&Path,parent:&File,id:&str)->Result<HeldBotMetadata,SelectionError>{
    let device=id_of(parent)?.dev;
    let dir=child(parent,id,device)?.ok_or_else(refused)?;
    let identity=id_of(&dir)?;
    let raw=read_entry(&dir,MANIFEST,device)?;
    let manifest:Manifest=serde_json::from_slice(&raw).map_err(|_|SelectionError::Config)?;
    if !manifest.valid(id){return Err(SelectionError::Config);}
    let config=held_config(&manifest.model,manifest.port)?;
    exact_stage(&dir,device,identity,&config,&raw)?;
    let selected=NamedProfile::select(root,id)?;
    if selected.home_identity!=identity||selected.revalidate().is_err(){return Err(refused());}
    let fresh=child(parent,id,device)?.ok_or_else(refused)?;
    exact_stage(&fresh,device,identity,&config,&raw)?;
    Ok(manifest.projected())
}
/// Safe, bounded metadata only; never opens an unmanaged name or staging
/// directory. Refuse malformed/changed managed entries rather than presenting
/// an apparently complete catalogue. No default-profile fallback.
pub fn list(root:&Path)->Result<Vec<HeldBotMetadata>,SelectionError>{
    let root_fd=private_directory(root)?;
    let root_id=id_of(&root_fd)?;
    let Some(parent)=catalog(&root_fd)?else{
        if private_identity(root)?!=root_id||capture_catalog(&private_directory(root)?)?.is_some(){return Err(refused());}
        return Ok(Vec::new());
    };
    let parent_id=id_of(&parent)?;
    let initial=names(&parent)?;
    let read=||initial.iter().filter(|name|bot_id(name)).map(|id|read_managed(root,&parent,id)).collect::<Result<Vec<_>,_>>();
    let entries=read()?;
    let current=private_directory(root)?;
    if id_of(&current)?!=root_id||capture_catalog(&current)?!=Some(parent_id)||names(&parent)?!=initial||read()?!=entries{
        return Err(refused());
    }
    let current=private_directory(root)?;
    if id_of(&current)?!=root_id||capture_catalog(&current)?!=Some(parent_id)||names(&parent)?!=initial{return Err(refused());}
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::os::unix::fs::{PermissionsExt,symlink};

    const SOURCE:&[u8]=b"model: local:fixture-model\nllm_providers:\n  local:\n    base_url: http://127.0.0.1:11434/v1\n  keyed:\n    api_key: synthetic-source-private-value\n    base_url: https://example.invalid/v1\n    model: remote\n";
    fn fixture()->(tempfile::TempDir,PathBuf){
        let tmp=tempfile::tempdir().unwrap();let root=tmp.path().canonicalize().unwrap().join("root");
        crate::private_file::ensure_private_directory(&root).unwrap();
        crate::private_file::write_private_file(&root.join(CONFIG),SOURCE).unwrap();
        (tmp,root)
    }
    fn review(root:&Path)->HeldBotReview{
        review_create(root,"default","Review Bot","local:fixture-model").unwrap()
    }
    #[test]
    fn held_create_is_explicit_separate_private_catalog_metadata(){
        let (_tmp,root)=fixture();
        assert!(list(&root).unwrap().is_empty());
        let r=review(&root);
        let meta=r.metadata();
        assert!(bot_id(&meta.id)&&r.still_current());
        assert_eq!(r.endpoint(),"http://127.0.0.1:11434/v1");
        assert!(!root.join("profiles").exists());
        assert_eq!(commit_create(r,||true),CreateOutcome::Created(meta.clone()));
        assert_eq!(list(&root).unwrap(),vec![meta.clone()]);
        let home=root.join("profiles").join(&meta.id);
        let cfg=std::fs::read(home.join(CONFIG)).unwrap();
        assert_eq!(std::fs::read(root.join(CONFIG)).unwrap(),SOURCE);
        assert!(!String::from_utf8_lossy(&cfg).contains("synthetic-source-private-value"));
        assert_eq!(std::fs::metadata(&home).unwrap().mode()&0o7777,0o700);
        assert_eq!(std::fs::metadata(home.join(CONFIG)).unwrap().mode()&0o7777,0o600);
        assert_eq!(std::fs::metadata(home.join(MANIFEST)).unwrap().mode()&0o7777,0o600);
        assert_eq!(std::fs::read_dir(&home).unwrap().count(),2);
        assert_eq!(NamedProfile::select(&root,&meta.id).unwrap().safe_config_value("model").unwrap(),"nero-local:fixture-model");
        let decoded:crate::GatewayConfig=serde_yaml::from_slice(&cfg).unwrap();
        assert!(decoded.tools.is_empty()&&!decoded.agent.background_review_enabled&&!decoded.native_reviewed_agent);
        assert!(decoded.llm_providers.values().all(|p|p.api_key.is_none()&&p.command.is_none()));
        // Duplicate display names create distinct stable IDs, never overwrite.
        let next=review(&root);let second=next.metadata();
        assert_ne!(meta.id,second.id);
        assert_eq!(commit_create(next,||true),CreateOutcome::Created(second.clone()));
        let rows=list(&root).unwrap();assert_eq!(rows.len(),2);assert!(rows.contains(&meta)&&rows.contains(&second));
    }
    #[test]
    fn stale_source_unsupported_route_and_final_guard_do_not_publish(){
        let (_tmp,root)=fixture();
        for name in ["../bot"," Bot","a/b","a\nname","", "sk-synthetic-token"] {
            assert!(review_create(&root,"default",name,"local:fixture-model").is_err(),"{name}");
        }
        assert!(review_create(&root,"default","Bot","keyed:remote").is_err());
        assert!(review_create(&root,"missing","Bot","local:fixture-model").is_err());
        let stale=review(&root);
        crate::private_file::write_private_file(&root.join(CONFIG),SOURCE).unwrap();
        assert!(!stale.still_current());
        assert_eq!(commit_create(stale,||true),CreateOutcome::Refused);
        let r=review(&root);
        let n=Cell::new(0);
        assert_eq!(commit_create(r,||{let old=n.get();n.set(old+1);old<2}),CreateOutcome::Refused);
        assert!(list(&root).unwrap().is_empty());
        if root.join("profiles").exists(){assert_eq!(std::fs::read_dir(root.join("profiles")).unwrap().count(),0);}
    }
    #[test]
    fn no_clobber_conflict_and_unsafe_catalog_fail_closed(){
        let (_tmp,root)=fixture();
        let catalog=root.join("profiles");
        crate::private_file::ensure_private_directory(&catalog).unwrap();
        let r=review(&root);
        let target=catalog.join(r.metadata().id);
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target,std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(target.join("sentinel"),b"collision").unwrap();
        assert_eq!(commit_create(r,||true),CreateOutcome::Refused);
        assert_eq!(std::fs::read(target.join("sentinel")).unwrap(),b"collision");
        assert!(list(&root).is_err());
        assert_eq!(std::fs::read_dir(&catalog).unwrap().count(),1);
        std::fs::rename(&catalog,root.join("old")).unwrap();
        symlink(root.join("old"),&catalog).unwrap();
        assert!(review_create(&root,"default","Bot","local:fixture-model").is_err());
        assert!(list(&root).is_err());
    }
    #[test]
    fn catalog_never_accepts_symlink_manifest_or_changed_held_config(){
        let (_tmp,root)=fixture();
        let r=review(&root);let meta=r.metadata();
        assert_eq!(commit_create(r,||true),CreateOutcome::Created(meta.clone()));
        let home=root.join("profiles").join(meta.id);
        let manifest=home.join(MANIFEST);let old=home.join("saved");
        std::fs::rename(&manifest,&old).unwrap();symlink(&old,&manifest).unwrap();
        assert!(list(&root).is_err());
        std::fs::remove_file(&manifest).unwrap();std::fs::rename(&old,&manifest).unwrap();
        std::fs::write(home.join(CONFIG),b"model: unrelated").unwrap();
        assert!(list(&root).is_err());
    }
    #[test]
    fn final_expiry_and_catalog_revision_checked(){
        let (_tmp,root)=fixture();
        let mut r=review(&root);r.expires=Instant::now();
        assert_eq!(commit_create(r,||true),CreateOutcome::Refused);
        let r=review(&root);
        crate::private_file::ensure_private_directory(&root.join("profiles")).unwrap();
        assert_eq!(commit_create(r,||true),CreateOutcome::Refused);
        assert!(list(&root).unwrap().is_empty());
    }
    #[test]
    fn capacity_edge_serialized_across_cooperating_creates(){
        let (_tmp,root)=fixture();
        let catalog=root.join("profiles");
        crate::private_file::ensure_private_directory(&catalog).unwrap();
        for i in 0..(LIMIT-1){std::fs::create_dir(catalog.join(format!("legacy-{i}"))).unwrap();}
        let a=review(&root);let b=review(&root);
        let start=std::sync::Barrier::new(2);
        let (a,b)=std::thread::scope(|scope|{
            let left=scope.spawn(||{start.wait();commit_create(a,||true)});
            let right=scope.spawn(||{start.wait();commit_create(b,||true)});
            (left.join().unwrap(),right.join().unwrap())
        });
        assert_eq!([&a,&b].into_iter().filter(|o|matches!(o,CreateOutcome::Created(_))).count(),1);
        assert_eq!([&a,&b].into_iter().filter(|o|matches!(o,CreateOutcome::Refused)).count(),1);
        assert_eq!(std::fs::read_dir(&catalog).unwrap().count(),LIMIT);
        assert_eq!(list(&root).unwrap().len(),1);
        assert_eq!(commit_create(review(&root),||true),CreateOutcome::Refused);
        assert_eq!(std::fs::read_dir(&catalog).unwrap().count(),LIMIT);
        assert_eq!(std::fs::metadata(root.join(LOCK)).unwrap().mode()&0o7777,0o600);
    }

    #[test]
    fn last_owner_guard_revocation_refuses_and_leaves_no_stage(){
        let (_tmp,root)=fixture();
        let catalog=root.join("profiles");
        crate::private_file::ensure_private_directory(&catalog).unwrap();
        let r=review(&root);
        let n=Cell::new(0);
        assert_eq!(commit_create(r,||{let previous=n.get();n.set(previous+1);previous==0}),CreateOutcome::Refused);
        assert_eq!(n.get(),2);
        assert!(list(&root).unwrap().is_empty());
        assert_eq!(std::fs::read_dir(&catalog).unwrap().count(),0);
    }

    #[test]
    fn unsafe_lock_refuses_without_adopting_or_removing_it(){
        let (_tmp,root)=fixture();
        let decoy=root.join("decoy");std::fs::write(&decoy,b"unchanged").unwrap();
        symlink(&decoy,root.join(LOCK)).unwrap();
        assert_eq!(commit_create(review(&root),||true),CreateOutcome::Refused);
        assert_eq!(std::fs::read(&decoy).unwrap(),b"unchanged");
        assert!(std::fs::symlink_metadata(root.join(LOCK)).unwrap().file_type().is_symlink());
        assert!(!root.join("profiles").exists());
    }

}

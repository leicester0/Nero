//! Narrow, owner-reviewed local model configuration. No model discovery,
//! credential handling, environment merge, or network request. A confirmed
//! edit changes only the default model and the reserved local provider entry;
//! YAML formatting/comments may be normalized. Other values are preserved.
use std::{path::{Path,PathBuf},time::{Duration,Instant}};

pub const ROUTE: &str = "nero-local";
pub const DEFAULT_OLLAMA_PORT: u16 = 11434;
pub const MAX_MODEL_CHARS: usize = 128;
const REVIEW_TTL: Duration=Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupError {
    Invalid,
    Unavailable,
    Incompatible,
    Changed,
    Expired,
}
impl SetupError {
    pub fn message(self)->&'static str{
        match self{
            Self::Invalid=>"Use an installed local model name and port from 1 to 65535. Cloud tags are not accepted.",
            Self::Unavailable=>"The selected existing private profile is unavailable. No model settings changed.",
            Self::Incompatible=>"Existing settings are incompatible with this local-only setup. No existing provider credentials or routing settings were overwritten.",
            Self::Changed=>"The selected profile or config changed. Review again before saving.",
            Self::Expired=>"Model review expired. Review again before saving.",
        }
    }
}
pub fn valid_model(model:&str)->bool {
    !model.is_empty() && model.len()<=MAX_MODEL_CHARS
        && model.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && model.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        && model.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'.'|b'_'|b'/'|b'-'|b':'))
        && !model.contains("..")&&!model.contains("//")
        // The local-only setup does not deliberately configure known hosted
        // Ollama tags. A loopback service itself remains a trust boundary.
        && !model.to_ascii_lowercase().split([':', '/', '-', '_', '.']).any(|part|part=="cloud")
}

/// A single opaque reviewed change, bound to exact private config bytes and
/// directory/inode identity. No raw YAML, old provider data, keys or hashes
/// exposed. Not Clone/Debug/Serialize.
pub struct LocalModelReview {
    home: PathBuf,
    model: String,
    route: String,
    endpoint: String,
    port: u16,
    agent_enabled: Option<bool>,
    history_enabled:Option<bool>,
    expires: Instant,
    #[cfg(unix)]
    revision: crate::private_file::ProfileConfigRevision,
}
impl LocalModelReview {
    pub fn model(&self)->&str{&self.model}
    pub fn route(&self)->String{self.route.clone()}
    pub fn endpoint(&self)->String{self.endpoint.clone()}
    pub fn agent_enabled(&self)->Option<bool>{self.agent_enabled}
    pub fn history_enabled(&self)->Option<bool>{self.history_enabled}
    pub fn expires(&self)->Instant{self.expires}
}

#[cfg(unix)]
fn build(raw:Option<&[u8]>,model:&str,port:u16)->Result<Vec<u8>,SetupError>{
    use serde_yaml::{Mapping,Value};
    let key=|s:&str|Value::String(s.into());
    let mut root=match raw {
        None=>Value::Mapping(Mapping::new()),
        Some(bytes) if bytes.iter().all(u8::is_ascii_whitespace)=>Value::Mapping(Mapping::new()),
        Some(bytes)=>serde_yaml::from_slice::<Value>(bytes).map_err(|_|SetupError::Incompatible)?,
    };
    let root=root.as_mapping_mut().ok_or(SetupError::Incompatible)?;
    // A legacy structured model field holds settings we cannot silently drop.
    if root.get(&key("model")).is_some_and(|v|!v.is_string()&&!v.is_null()) {
        return Err(SetupError::Incompatible);
    }
    let endpoint=format!("http://127.0.0.1:{port}/v1");
    let providers=root.entry(key("llm_providers")).or_insert_with(||Value::Mapping(Mapping::new()));
    let providers=providers.as_mapping_mut().ok_or(SetupError::Incompatible)?;
    // Only the reserved entry from a previous local setup is editable.
    // Never overwrite existing key/rotation/OAuth/command/extra settings.
    if let Some(existing)=providers.get(&key(ROUTE)){
        let map=existing.as_mapping().ok_or(SetupError::Incompatible)?;
        if map.len()!=1||!map.get(&key("base_url")).and_then(Value::as_str).is_some_and(valid_existing_endpoint){
            return Err(SetupError::Incompatible);
        }
    }
    let mut entry=Mapping::new();entry.insert(key("base_url"),key(&endpoint));
    providers.insert(key(ROUTE),Value::Mapping(entry));
    root.insert(key("model"),key(&format!("{ROUTE}:{model}")));
    // A separately reviewed history preference must never silently follow
    // a model setup edit; the owner can review it again for the new route.
    root.remove(&key("native_reviewed_history"));
    let yaml=serde_yaml::to_string(&Value::Mapping(root.clone())).map_err(|_|SetupError::Incompatible)?;
    let config:crate::GatewayConfig=serde_yaml::from_str(&yaml).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&config).map_err(|_|SetupError::Incompatible)?;
    if config.smart_model_routing.enabled||config.proxy.is_some(){
        return Err(SetupError::Incompatible);
    }
    if config.model.as_deref()!=Some(format!("{ROUTE}:{model}").as_str())
        ||config.llm_providers.get(ROUTE).and_then(|p|p.base_url.as_deref())!=Some(endpoint.as_str())
        ||config.llm_providers.get(ROUTE).is_none_or(|p|p.api_key.is_some()){
        return Err(SetupError::Incompatible);
    }
    if yaml.len()>2*1024*1024{return Err(SetupError::Incompatible);}
    Ok(yaml.into_bytes())
}

#[cfg(unix)]
fn valid_existing_endpoint(value:&str)->bool{
    value.strip_prefix("http://127.0.0.1:").and_then(|v|v.strip_suffix("/v1"))
        .and_then(|v|v.parse::<u16>().ok())
        .is_some_and(|port|port>0&&value==format!("http://127.0.0.1:{port}/v1"))
}

/// Review only, no write or directory creation. Caller holds selected owner
/// UI scope and discards the opaque review on navigation/profile change.
pub fn review(home:&Path,model:&str,port:u16)->Result<LocalModelReview,SetupError>{
    if !valid_model(model)||port==0{return Err(SetupError::Invalid);}
    #[cfg(unix)] {
        let (raw,revision)=crate::private_file::read_reviewed_profile_config(home).map_err(|_|SetupError::Unavailable)?;
        // Do not retain raw proposal (which may contain unrelated private data).
        let _=build(raw.as_deref(),model,port)?;
        Ok(LocalModelReview{home:home.to_path_buf(),model:model.into(),route:format!("{ROUTE}:{model}"),endpoint:format!("http://127.0.0.1:{port}/v1"),port,agent_enabled:None,history_enabled:None,expires:Instant::now()+REVIEW_TTL,revision})
    }
    #[cfg(not(unix))] {let _=home;Err(SetupError::Unavailable)}
}

/// Exact private config only, using the same strict admission contract as
/// the actual reviewed runtime. No status implies successful model access.
#[cfg(unix)]
fn build_agent(raw:Option<&[u8]>,enabled:bool)->Result<(Vec<u8>,crate::reviewed_local::ReviewedLocalDestination,bool),SetupError>{
    let raw=raw.ok_or(SetupError::Incompatible)?;
    let mut root:serde_yaml::Value=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    let mut config:crate::GatewayConfig=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&config).map_err(|_|SetupError::Incompatible)?;
    let previous=config.native_reviewed_agent;
    config.native_reviewed_agent=true;
    let destination=crate::reviewed_local::reviewed_local_destination(&config).ok_or(SetupError::Incompatible)?;
    if !valid_model(&destination.model){return Err(SetupError::Incompatible);}
    let map=root.as_mapping_mut().ok_or(SetupError::Incompatible)?;
    map.insert(serde_yaml::Value::String("native_reviewed_agent".into()),serde_yaml::Value::Bool(enabled));
    if !enabled{map.remove(&serde_yaml::Value::String("native_reviewed_history".into()));}
    let output=serde_yaml::to_string(&root).map_err(|_|SetupError::Incompatible)?.into_bytes();
    let after:crate::GatewayConfig=serde_yaml::from_slice(&output).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&after).map_err(|_|SetupError::Incompatible)?;
    if after.native_reviewed_agent!=enabled||output.len()>2*1024*1024{return Err(SetupError::Incompatible);}
    Ok((output,destination,previous))
}

/// Read only on explicit selected Settings. None means no eligible route.
pub fn agent_mode_status(home:&Path)->Option<bool>{
    #[cfg(unix)]{
        let (raw,_)=crate::private_file::read_reviewed_profile_config(home).ok()?;
        build_agent(raw.as_deref(),false).ok().map(|(_,_,previous)|previous)
    }
    #[cfg(not(unix))]{let _=home;None}
}
pub fn review_agent_mode(home:&Path,enabled:bool)->Result<LocalModelReview,SetupError>{
    #[cfg(unix)]{
        let (raw,revision)=crate::private_file::read_reviewed_profile_config(home).map_err(|_|SetupError::Unavailable)?;
        let (_,destination,previous)=build_agent(raw.as_deref(),enabled)?;
        if previous==enabled{return Err(SetupError::Changed);}
        Ok(LocalModelReview{home:home.to_path_buf(),model:destination.model,route:destination.route,endpoint:destination.base,
            port:0,agent_enabled:Some(enabled),history_enabled:None,expires:Instant::now()+REVIEW_TTL,revision})
    }
    #[cfg(not(unix))]{let _=(home,enabled);Err(SetupError::Unavailable)}
}

/// A preference is effective only for the exact still-supported route,
/// model and base URL. It never authorizes a particular history transfer.
fn history_preference(config:&crate::GatewayConfig)->Option<bool>{
    let destination=crate::reviewed_local::reviewed_local_destination(config)?;
    Some(config.native_reviewed_history.as_ref().is_some_and(|value|
        value.route==destination.route&&value.model==destination.model&&value.endpoint==destination.base))
}
/// Exact private configuration only, no provider call.
pub fn history_mode_status(home:&Path)->Option<bool>{
    #[cfg(unix)]{
        let (raw,_)=crate::private_file::read_reviewed_profile_config(home).ok()?;
        let config:crate::GatewayConfig=serde_yaml::from_slice(raw.as_deref()?).ok()?;
        crate::validate_config(&config).ok()?;
        history_preference(&config)
    }
    #[cfg(not(unix))]{let _=home;None}
}
#[cfg(unix)]
fn build_history(raw:Option<&[u8]>,enabled:bool)->Result<(Vec<u8>,crate::reviewed_local::ReviewedLocalDestination,bool),SetupError>{
    let raw=raw.ok_or(SetupError::Incompatible)?;
    let mut root:serde_yaml::Value=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    let config:crate::GatewayConfig=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&config).map_err(|_|SetupError::Incompatible)?;
    let destination=crate::reviewed_local::reviewed_local_destination(&config).ok_or(SetupError::Incompatible)?;
    if !valid_model(&destination.model){return Err(SetupError::Incompatible);}
    let previous=history_preference(&config).ok_or(SetupError::Incompatible)?;
    let map=root.as_mapping_mut().ok_or(SetupError::Incompatible)?;
    let key=serde_yaml::Value::String("native_reviewed_history".into());
    if enabled{
        let preference=crate::config::ReviewedHistoryPreference{route:destination.route.clone(),model:destination.model.clone(),endpoint:destination.base.clone()};
        map.insert(key,serde_yaml::to_value(preference).map_err(|_|SetupError::Incompatible)?);
    }else{map.remove(&key);}
    let output=serde_yaml::to_string(&root).map_err(|_|SetupError::Incompatible)?.into_bytes();
    let after:crate::GatewayConfig=serde_yaml::from_slice(&output).map_err(|_|SetupError::Incompatible)?;
    if history_preference(&after)!=Some(enabled)||output.len()>2*1024*1024{return Err(SetupError::Incompatible);}
    Ok((output,destination,previous))
}
pub fn review_history_mode(home:&Path,enabled:bool)->Result<LocalModelReview,SetupError>{
    #[cfg(unix)]{
        let(raw,revision)=crate::private_file::read_reviewed_profile_config(home).map_err(|_|SetupError::Unavailable)?;
        let(_,destination,previous)=build_history(raw.as_deref(),enabled)?;
        if previous==enabled{return Err(SetupError::Changed);}
        Ok(LocalModelReview{home:home.to_path_buf(),model:destination.model,route:destination.route,endpoint:destination.base,
            port:0,agent_enabled:None,history_enabled:Some(enabled),expires:Instant::now()+REVIEW_TTL,revision})
    }
    #[cfg(not(unix))]{let _=(home,enabled);Err(SetupError::Unavailable)}
}

/// A saved exact config awaiting explicit reload. This receipt is opaque and
/// never a provider credential or authorization to send. It rejects changes
/// between confirmation and the new context's load.
pub struct LocalModelSaved {
    home:PathBuf,
    #[cfg(unix)]
    revision:crate::private_file::ProfileConfigRevision,
}
impl LocalModelSaved {
    pub fn still_current(&self,home:&Path)->bool {
        if home!=self.home{return false;}
        #[cfg(unix)] {
            crate::private_file::read_reviewed_profile_config(home)
                .is_ok_and(|(_,revision)|revision==self.revision)
        }
        #[cfg(not(unix))] {false}
    }
}

/// Consume an exact review once under existing locked atomic private writer.
/// Does not load config, send a message, contact the endpoint, or enable tools.
pub fn save(home:&Path,review:LocalModelReview)->Result<LocalModelSaved,SetupError>{
    if home!=review.home{return Err(SetupError::Changed);}
    if Instant::now()>=review.expires{return Err(SetupError::Expired);}
    #[cfg(unix)] {
        use sha2::{Digest,Sha256};
        let expected=crate::private_file::update_reviewed_profile_config(home,&review.revision,|raw|{
            if Instant::now()>=review.expires{return Err(std::io::Error::other("Model review expired"));}
            let output=match (review.agent_enabled,review.history_enabled){
                (Some(enabled),None)=>build_agent(raw.as_deref(),enabled).map(|(bytes,_,_)|bytes),
                (None,Some(enabled))=>build_history(raw.as_deref(),enabled).map(|(bytes,_,_)|bytes),
                (None,None)=>build(raw.as_deref(),&review.model,review.port),
                _=>Err(SetupError::Incompatible),
            }
                .map_err(|_|std::io::Error::other("Reviewed model settings not accepted"))?;
            let digest:[u8;32]=Sha256::digest(&output).into();
            Ok((Some(output),digest))
        }).map_err(|_|SetupError::Changed)?;
        let (raw,revision)=crate::private_file::read_reviewed_profile_config(home).map_err(|_|SetupError::Changed)?;
        let bytes=raw.ok_or(SetupError::Changed)?;
        let current:[u8;32]=Sha256::digest(&bytes).into();
        if current!=expected{return Err(SetupError::Changed);}
        Ok(LocalModelSaved{home:home.to_path_buf(),revision})
    }
    #[cfg(not(unix))] {Err(SetupError::Unavailable)}
}

#[cfg(all(test,unix))]
mod tests{
    use super::*;
    use std::os::unix::fs::{PermissionsExt,symlink,MetadataExt};
    fn private()->tempfile::TempDir{
        // On macOS TMPDIR may be spelled through /var -> /private/var.
        // Canonicalize only the disposable fixture path, not user profiles.
        let dir=tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        dir
    }
    fn write(home:&Path,bytes:&[u8]){
        crate::private_file::write_private_file(&home.join("config.yaml"),bytes).unwrap();
    }
    #[test]
    fn history_preference_default_off_exact_destination_revoke_and_stale_cas(){
        let temp=private();let home=temp.path().canonicalize().unwrap();
        let path=home.join("config.yaml");
        let before=b"model: 'nero-local:qwen3.5:0.8b'\nnative_reviewed_agent: true\nllm_providers: {nero-local: {base_url: 'http://127.0.0.1:11434/v1'}}\nunknown_future_value: {hello: [1, 2]}\n";
        write(&home,before);assert_eq!(history_mode_status(&home),Some(false));
        let change=review_history_mode(&home,true).unwrap();assert_eq!(std::fs::read(&path).unwrap(),before);
        assert_eq!(change.history_enabled(),Some(true));let stale=review_history_mode(&home,true).unwrap();
        let saved=save(&home,change).unwrap();assert!(saved.still_current(&home));
        assert_eq!(history_mode_status(&home),Some(true));assert!(save(&home,stale).is_err());
        let value:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["native_reviewed_history"]["route"].as_str(),Some("nero-local:qwen3.5:0.8b"));
        assert_eq!(value["native_reviewed_history"]["endpoint"].as_str(),Some("http://127.0.0.1:11434/v1"));
        assert_eq!(value["unknown_future_value"]["hello"][0].as_i64(),Some(1));
        let mut changed=value.clone();changed["model"]=serde_yaml::Value::String("nero-local:other".into());
        write(&home,serde_yaml::to_string(&changed).unwrap().as_bytes());assert_eq!(history_mode_status(&home),Some(false));
        write(&home,serde_yaml::to_string(&value).unwrap().as_bytes());
        save(&home,review_history_mode(&home,false).unwrap()).unwrap();assert_eq!(history_mode_status(&home),Some(false));
        save(&home,review_history_mode(&home,true).unwrap()).unwrap();
        save(&home,review_agent_mode(&home,false).unwrap()).unwrap();
        assert_eq!(history_mode_status(&home),None);
        save(&home,review_agent_mode(&home,true).unwrap()).unwrap();assert_eq!(history_mode_status(&home),Some(false));
        save(&home,review_history_mode(&home,true).unwrap()).unwrap();
        save(&home,review(&home,"other",11434).unwrap()).unwrap();assert_eq!(history_mode_status(&home),Some(false));
    }

    #[test]
    fn agent_mode_exact_review_changes_only_flag_and_rejects_stale_or_incompatible(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        let before=b"model: 'nero-local:qwen3.5:0.8b'\nllm_providers:\n  nero-local: {base_url: 'http://127.0.0.1:11434/v1'}\n  other: {api_key: 'SYNTHETIC_NOT_A_REAL_KEY'}\nunknown_future_value: {hello: [1, 2]}\nnative_reviewed_agent: false\n";
        write(&home,before);assert_eq!(agent_mode_status(&home),Some(false));
        let change=review_agent_mode(&home,true).unwrap();
        assert_eq!(change.agent_enabled(),Some(true));assert_eq!(change.route(),"nero-local:qwen3.5:0.8b");
        assert_eq!(change.endpoint(),"http://127.0.0.1:11434/v1");assert_eq!(std::fs::read(&path).unwrap(),before);
        let stale=review_agent_mode(&home,true).unwrap();let saved=save(&home,change).unwrap();
        assert!(saved.still_current(&home));assert!(matches!(save(&home,stale),Err(SetupError::Changed)));
        let mut expected:serde_yaml::Value=serde_yaml::from_slice(before).unwrap();expected["native_reviewed_agent"]=serde_yaml::Value::Bool(true);
        let actual:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();assert_eq!(actual,expected);
        assert_eq!(agent_mode_status(&home),Some(true));save(&home,review_agent_mode(&home,false).unwrap()).unwrap();
        assert_eq!(agent_mode_status(&home),Some(false));
        for bad in [
            "model: 'local:m'\nllm_providers: {local: {base_url: 'http://127.0.0.1:11434/v1', api_key: 'SYNTHETIC'}}\n",
            "model: 'local:m'\nllm_providers: {local: {base_url: 'https://example.invalid/v1'}}\n",
            "model: 'local:m'\nllm_providers: {local: {base_url: 'http://127.0.0.1:11434/v1'}}\nstreaming: {enabled: true}\n",
        ]{
            write(&home,bad.as_bytes());assert_eq!(agent_mode_status(&home),None);assert!(review_agent_mode(&home,true).is_err());
            assert_eq!(std::fs::read(&path).unwrap(),bad.as_bytes());
        }
    }
    #[test]
    fn creates_and_edits_only_reserved_route_no_key_preserves_other_yaml_values(){
        let temp=private();let home=temp.path().canonicalize().unwrap();
        let path=home.join("config.yaml");
        let reviewed=review(&home,"qwen3.5:0.8b",11434).unwrap();
        assert!(!path.exists()&&!home.join(".credential-write.lock").exists());
        assert_eq!(reviewed.route(),"nero-local:qwen3.5:0.8b");
        let saved=save(&home,reviewed).unwrap();assert!(saved.still_current(&home));
        assert_eq!(std::fs::metadata(&path).unwrap().mode()&0o777,0o600);
        let initial=b"model: 'old:existing-model'\nllm_providers:\n  old:\n    base_url: 'https://example.invalid/v1'\n    api_key: 'SYNTHETIC_NOT_A_REAL_KEY'\nskills:\n  disabled: [example]\nstreaming:\n  enabled: true\nunknown_future_value: {hello: [1, 2]}\nnative_utc_pilot: false\n";
        write(&home,initial);
        assert!(!saved.still_current(&home));
        let original:serde_yaml::Value=serde_yaml::from_slice(initial).unwrap();
        let change=review(&home,"local/example:latest",11435).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(),initial);
        save(&home,change).unwrap();
        let loaded:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(loaded["model"],"nero-local:local/example:latest");
        assert_eq!(loaded["llm_providers"]["nero-local"]["base_url"],"http://127.0.0.1:11435/v1");
        assert!(loaded["llm_providers"]["nero-local"].get("api_key").is_none());
        for name in ["skills","streaming","unknown_future_value","native_utc_pilot"]{assert_eq!(loaded[name],original[name]);}
        assert_eq!(loaded["llm_providers"]["old"],original["llm_providers"]["old"]);
        let _=save(&home,review(&home,"second:model",11434).unwrap()).unwrap();
        let result:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(result["llm_providers"]["old"],original["llm_providers"]["old"]);
        assert_eq!(result["llm_providers"]["nero-local"]["base_url"],"http://127.0.0.1:11434/v1");
    }
    #[test]
    fn stale_scope_replays_aliases_and_permissions_refused_without_overwrite(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        write(&home,b"model: 'old:one'\n");
        let review_a=review(&home,"model:one",11434).unwrap();
        let review_b=review(&home,"model:two",11434).unwrap();
        let saved=save(&home,review_a).unwrap();
        let bytes=std::fs::read(&path).unwrap();
        assert!(matches!(save(&home,review_b),Err(SetupError::Changed)));
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        assert!(saved.still_current(&home));
        let stale=review(&home,"model:three",11434).unwrap();
        // Identical content, different inode: stale review must still refuse.
        let old=std::fs::metadata(&path).unwrap().ino();write(&home,&bytes);
        assert_ne!(std::fs::metadata(&path).unwrap().ino(),old);
        assert!(!saved.still_current(&home));assert!(matches!(save(&home,stale),Err(SetupError::Changed)));
        let stale=review(&home,"model:three",11434).unwrap();
        std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(matches!(save(&home,stale),Err(SetupError::Changed)));
        assert!(matches!(review(&home,"model:one",11434),Err(SetupError::Unavailable)));
        assert_eq!(std::fs::metadata(&path).unwrap().mode()&0o777,0o640);
        std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o600)).unwrap();
        let stale=review(&home,"model:three",11434).unwrap();
        let other=private();let other_home=other.path().canonicalize().unwrap();
        assert!(matches!(save(&other_home,stale),Err(SetupError::Changed)));
        assert!(!other_home.join("config.yaml").exists());
        let mut expired=review(&home,"model:three",11434).unwrap();
        expired.expires=Instant::now()-Duration::from_secs(1);
        assert!(matches!(save(&home,expired),Err(SetupError::Expired)));
        let stale=review(&home,"model:three",11434).unwrap();
        let outside=other_home.join("config.yaml");write(&other_home,b"model: 'safe:unchanged'\n");
        std::fs::remove_file(&path).unwrap();symlink(&outside,&path).unwrap();
        assert!(matches!(save(&home,stale),Err(SetupError::Changed)));
        assert!(path.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&outside).unwrap(),b"model: 'safe:unchanged'\n");
        let alias=other_home.join("alias");symlink(&home,&alias).unwrap();
        assert!(matches!(review(&alias,"model:one",11434),Err(SetupError::Unavailable)));
    }
    #[test]
    fn invalid_cloud_like_and_incompatible_configs_are_not_changed(){
        let temp=private();let home=temp.path().canonicalize().unwrap();
        assert!(!valid_model("qwen:cloud"));assert!(!valid_model("gemma:7b-cloud"));
        for bad in ["","https://example.invalid","model with spaces","../model","model\n","model:"]{
            assert!(matches!(review(&home,bad,11434),Err(SetupError::Invalid)));
        }
        assert!(matches!(review(&home,"qwen:latest",0),Err(SetupError::Invalid)));
        for original in [
            "model: {default: old, provider: other}\n",
            "llm_providers:\n  nero-local: {base_url: 'http://127.0.0.1:11434/v1', api_key: old}\n",
            "smart_model_routing: {enabled: true}\n",
            "model: one\nmodel: two\n",
            "llm_providers: [one, two]\n",
        ] {
            write(&home,original.as_bytes());
            assert!(matches!(review(&home,"model:one",11434),Err(SetupError::Incompatible)));
            assert_eq!(std::fs::read(home.join("config.yaml")).unwrap(),original.as_bytes());
        }
    }
}

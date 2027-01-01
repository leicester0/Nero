//! Narrow, owner-reviewed local model configuration. No model discovery,
//! credential handling, environment merge, or network request. A confirmed
//! edit changes only reviewed model preferences and, for the manual setup,
//! the reserved local provider entry;
//! YAML formatting/comments may be normalized. Other values are preserved.
use std::{path::{Path,PathBuf},time::{Duration,Instant}};
pub use crate::config::{ConversationChoice,AgentTimingChoice};

pub const ROUTE: &str = "nero-local";
pub const DEFAULT_OLLAMA_PORT: u16 = 11434;
pub const MAX_MODEL_CHARS: usize = 128;
const MAX_CONFIGURED_ROUTES:usize=32;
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
    conversation_choice:Option<ConversationChoice>,
    timing_choice:Option<AgentTimingChoice>,
    configured_route:bool,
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
    pub fn conversation_choice(&self)->Option<ConversationChoice>{self.conversation_choice}
    pub fn timing_choice(&self)->Option<AgentTimingChoice>{self.timing_choice}
    pub fn configured_route(&self)->bool{self.configured_route}
    pub fn expires(&self)->Instant{self.expires}
    /// Read-only exact private scope and TTL match. Callers may withhold a
    /// stale review before rendering; save still performs independent CAS.
    pub fn still_current(&self,home:&Path)->bool{
        if home!=self.home||Instant::now()>=self.expires{return false;}
        #[cfg(unix)]{
            crate::private_file::read_reviewed_profile_config(home).is_ok_and(|(_,revision)|revision==self.revision)
                &&Instant::now()<self.expires
        }
        #[cfg(not(unix))]{false}
    }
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
        Ok(LocalModelReview{home:home.to_path_buf(),model:model.into(),route:format!("{ROUTE}:{model}"),endpoint:format!("http://127.0.0.1:{port}/v1"),port,agent_enabled:None,history_enabled:None,conversation_choice:None,timing_choice:None,configured_route:false,expires:Instant::now()+REVIEW_TTL,revision})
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
    map.remove(&serde_yaml::Value::String("native_conversation_default".into()));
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
            port:0,agent_enabled:Some(enabled),history_enabled:None,conversation_choice:None,timing_choice:None,configured_route:false,expires:Instant::now()+REVIEW_TTL,revision})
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
fn build_history(raw:Option<&[u8]>,enabled:bool)->Result<(Vec<u8>,crate::reviewed_local::ReviewedLocalDestination,bool,bool),SetupError>{
    let raw=raw.ok_or(SetupError::Incompatible)?;
    let mut root:serde_yaml::Value=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    let config:crate::GatewayConfig=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&config).map_err(|_|SetupError::Incompatible)?;
    let destination=crate::reviewed_local::reviewed_local_destination(&config).ok_or(SetupError::Incompatible)?;
    if !valid_model(&destination.model){return Err(SetupError::Incompatible);}
    let previous=history_preference(&config).ok_or(SetupError::Incompatible)?;
    let had_metadata=config.native_reviewed_history.is_some();
    let map=root.as_mapping_mut().ok_or(SetupError::Incompatible)?;
    let key=serde_yaml::Value::String("native_reviewed_history".into());
    if enabled{
        let preference=crate::config::ReviewedHistoryPreference{route:destination.route.clone(),model:destination.model.clone(),endpoint:destination.base.clone()};
        map.insert(key,serde_yaml::to_value(preference).map_err(|_|SetupError::Incompatible)?);
    }else{map.remove(&key);}
    let output=serde_yaml::to_string(&root).map_err(|_|SetupError::Incompatible)?.into_bytes();
    let after:crate::GatewayConfig=serde_yaml::from_slice(&output).map_err(|_|SetupError::Incompatible)?;
    if history_preference(&after)!=Some(enabled)||output.len()>2*1024*1024{return Err(SetupError::Incompatible);}
    Ok((output,destination,previous,had_metadata))
}
/// Exact current private metadata status for an explicit Settings review.
/// A stale present preference is not the same as absent/off. No authority.
pub fn stale_history_preference(home:&Path)->bool{
    #[cfg(unix)]{
        let Ok((Some(raw),_))=crate::private_file::read_reviewed_profile_config(home)else{return false;};
        let Ok(config)=serde_yaml::from_slice::<crate::GatewayConfig>(&raw)else{return false;};
        crate::validate_config(&config).is_ok()&&config.native_reviewed_history.is_some()&&history_preference(&config)==Some(false)
    }
    #[cfg(not(unix))]{let _=home;false}
}
pub fn review_history_mode(home:&Path,enabled:bool)->Result<LocalModelReview,SetupError>{
    #[cfg(unix)]{
        let(raw,revision)=crate::private_file::read_reviewed_profile_config(home).map_err(|_|SetupError::Unavailable)?;
        let(_,destination,previous,had_metadata)=build_history(raw.as_deref(),enabled)?;
        // Explicit OFF may remove stale retained metadata for this exact
        // eligible selected route. Absence already OFF remains a no-op.
        if previous==enabled&&(enabled||!had_metadata){return Err(SetupError::Changed);}
        Ok(LocalModelReview{home:home.to_path_buf(),model:destination.model,route:destination.route,endpoint:destination.base,
            port:0,agent_enabled:None,history_enabled:Some(enabled),conversation_choice:None,timing_choice:None,configured_route:false,expires:Instant::now()+REVIEW_TTL,revision})
    }
    #[cfg(not(unix))]{let _=(home,enabled);Err(SetupError::Unavailable)}
}

/// Selected-profile conversation preference status. Legacy configurations
/// retain their exact previous behavior; an invalidated explicit choice must
/// be reviewed again rather than silently selecting a different mode.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum ConversationMode{LegacyChatOnly,OnDemand,AgentDefault,ChatOnly,ReviewRequired}

fn conversation_destination(config:&crate::GatewayConfig)->Option<crate::reviewed_local::ReviewedLocalDestination>{
    // Evaluate the same keyless local admission contract even when reviewing
    // ChatOnly or an opt-in from an old disabled profile. No mutation of the
    // active config or provider context; this clone only checks eligibility.
    let mut eligible=config.clone();
    eligible.native_reviewed_agent=true;
    let destination=crate::reviewed_local::reviewed_local_destination(&eligible)?;
    valid_model(&destination.model).then_some(destination)
}
fn conversation_mode(config:&crate::GatewayConfig,binding:&str)->ConversationMode{
    let Some(preference)=&config.native_conversation_default else{
        // A newly managed local route has no implicit legacy text/agent
        // authority. The owner must explicitly select its conversation mode.
        if config.model.as_deref().and_then(|m|m.split_once(':')).is_some_and(|(p,_)|crate::provider_model_setup::managed_provider_namespace(p)){
            return ConversationMode::ReviewRequired;
        }
        return if config.native_reviewed_agent{ConversationMode::OnDemand}else{ConversationMode::LegacyChatOnly};
    };
    let Some(destination)=conversation_destination(config)else{return ConversationMode::ReviewRequired;};
    if preference.profile_binding!=binding||preference.route!=destination.route||preference.model!=destination.model
        ||preference.endpoint!=destination.base{return ConversationMode::ReviewRequired;}
    match (preference.choice,config.native_reviewed_agent){
        (ConversationChoice::AgentDefault,true)=>ConversationMode::AgentDefault,
        (ConversationChoice::ChatOnly,false)=>ConversationMode::ChatOnly,
        _=>ConversationMode::ReviewRequired,
    }
}
#[cfg(unix)]
fn conversation_mode_from_value(config:&crate::GatewayConfig,binding:&str,value:&serde_yaml::Value)->ConversationMode{
    // Option deserialization intentionally accepts explicit YAML null, but
    // native admission must distinguish invalid present metadata from a
    // genuinely pre-choice legacy profile. Only explicit review may replace it.
    if config.native_conversation_default.is_none()&&value.as_mapping().is_some_and(|map|
        map.contains_key(&serde_yaml::Value::String("native_conversation_default".into()))){
        return ConversationMode::ReviewRequired;
    }
    let mode=conversation_mode(config,binding);
    // A retained profile-context choice (including raw null/malformed)
    // is not permission for legacy implicit chat/OnDemand or ChatOnly.
    // Explicit separate Clear must precede any ChatOnly transition.
    if value.as_mapping().is_some_and(|map|map.contains_key(&serde_yaml::Value::String("native_reviewed_profile_context".into())))
        &&matches!(mode,ConversationMode::LegacyChatOnly|ConversationMode::OnDemand|ConversationMode::ChatOnly){
        return ConversationMode::ReviewRequired;
    }
    mode
}
/// Read exact selected private config only. This does not select a provider,
/// make an Agent intent or grant any action. A stale explicit choice is
/// ReviewRequired, not text fallback; None means no readable valid config.
pub fn conversation_mode_status(home:&Path)->Option<ConversationMode>{
    #[cfg(unix)]{
        let(raw,revision)=crate::private_file::read_reviewed_profile_config(home).ok()?;
        let raw=raw.as_deref()?;
        let value:serde_yaml::Value=serde_yaml::from_slice(raw).ok()?;
        value.as_mapping()?;
        let config:crate::GatewayConfig=serde_yaml::from_slice(raw).ok()?;
        crate::validate_config(&config).ok()?;
        Some(conversation_mode_from_value(&config,&revision.conversation_binding(home),&value))
    }
    #[cfg(not(unix))]{let _=home;None}
}
/// Legacy generic HTTP/WS AgentService admission only. Explicit modern
/// choices (including ChatOnly), stale/unknown/unreadable settings, or a
/// loaded/current legacy capability mismatch cannot fall through to the
/// broad generic tool runtime. Existing truly absent private config is
/// supported only for pre-choice disabled-agent legacy profiles.
pub fn legacy_generic_dispatch_allowed(home:&Path,loaded:&crate::GatewayConfig)->bool{
    if loaded.native_conversation_default.is_some()||loaded.native_reviewed_timing.is_some()||loaded.native_reviewed_profile_context.is_some()
        ||loaded.model.as_deref().and_then(|m|m.split_once(':')).is_some_and(|(p,_)|crate::provider_model_setup::managed_provider_namespace(p)){return false;}
    #[cfg(unix)]{
        match crate::private_file::read_reviewed_profile_config(home){
            Ok((Some(raw),_))=>{
                let Ok(value)=serde_yaml::from_slice::<serde_yaml::Value>(&raw)else{return false;};
                // Missing is legacy; even a present null/unknown choice is
                // not proof of a genuinely absent reviewed preference.
                let Some(map)=value.as_mapping()else{return false;};
                if map.contains_key(&serde_yaml::Value::String("native_conversation_default".into()))
                    ||map.contains_key(&serde_yaml::Value::String("native_reviewed_timing".into()))
                    ||map.contains_key(&serde_yaml::Value::String("native_reviewed_profile_context".into())){return false;}
                let Ok(current)=serde_yaml::from_value::<crate::GatewayConfig>(value)else{return false;};
                crate::validate_config(&current).is_ok()&&current.native_conversation_default.is_none()
                    &&!current.model.as_deref().and_then(|m|m.split_once(':')).is_some_and(|(p,_)|crate::provider_model_setup::managed_provider_namespace(p))
                    &&current.native_reviewed_agent==loaded.native_reviewed_agent
            }
            Ok((None,_))=>!loaded.native_reviewed_agent,
            Err(_)=>false,
        }
    }
    #[cfg(not(unix))]{let _=home;false}
}

#[cfg(unix)]
fn build_conversation(raw:Option<&[u8]>,binding:&str,choice:ConversationChoice)->Result<(Vec<u8>,crate::reviewed_local::ReviewedLocalDestination,ConversationMode),SetupError>{
    let raw=raw.ok_or(SetupError::Incompatible)?;
    let mut root:serde_yaml::Value=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    let config:crate::GatewayConfig=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&config).map_err(|_|SetupError::Incompatible)?;
    let destination=conversation_destination(&config).ok_or(SetupError::Incompatible)?;
    let previous=conversation_mode_from_value(&config,binding,&root);
    let enabled=choice==ConversationChoice::AgentDefault;
    let preference=crate::config::ReviewedConversationPreference{choice,route:destination.route.clone(),model:destination.model.clone(),
        endpoint:destination.base.clone(),profile_binding:binding.into()};
    let map=root.as_mapping_mut().ok_or(SetupError::Incompatible)?;
    let key=|s:&str|serde_yaml::Value::String(s.into());
    if !enabled&&map.contains_key(&key("native_reviewed_profile_context")){
        // Held policy cannot be silently discarded by ChatOnly Settings.
        // Owner must separately review and clear it first.
        return Err(SetupError::Incompatible);
    }
    map.insert(key("native_reviewed_agent"),serde_yaml::Value::Bool(enabled));
    map.insert(key("native_conversation_default"),serde_yaml::to_value(preference).map_err(|_|SetupError::Incompatible)?);
    // AgentDefault selection is not an explicit history change. Preserve
    // the exact existing preference, including stale metadata that must
    // block until its own review/clear. Only the separately disclosed
    // ChatOnly choice revokes Agent-history behavior here.
    if !enabled{map.remove(&key("native_reviewed_history"));}
    let output=serde_yaml::to_string(&root).map_err(|_|SetupError::Incompatible)?.into_bytes();
    let after:crate::GatewayConfig=serde_yaml::from_slice(&output).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&after).map_err(|_|SetupError::Incompatible)?;
    let expected=if enabled{ConversationMode::AgentDefault}else{ConversationMode::ChatOnly};
    if conversation_mode(&after,binding)!=expected||output.len()>2*1024*1024{return Err(SetupError::Incompatible);}
    Ok((output,destination,previous))
}
/// Opaque exact owner review only; no config write, reload, model or tool.
pub fn review_conversation_default(home:&Path,choice:ConversationChoice)->Result<LocalModelReview,SetupError>{
    #[cfg(unix)]{
        let(raw,revision)=crate::private_file::read_reviewed_profile_config(home).map_err(|_|SetupError::Unavailable)?;
        let(_,destination,previous)=build_conversation(raw.as_deref(),&revision.conversation_binding(home),choice)?;
        let expected=if choice==ConversationChoice::AgentDefault{ConversationMode::AgentDefault}else{ConversationMode::ChatOnly};
        if previous==expected{return Err(SetupError::Changed);}
        Ok(LocalModelReview{home:home.to_path_buf(),model:destination.model,route:destination.route,endpoint:destination.base,
            port:0,agent_enabled:None,history_enabled:None,conversation_choice:Some(choice),timing_choice:None,configured_route:false,expires:Instant::now()+REVIEW_TTL,revision})
    }
    #[cfg(not(unix))]{let _=(home,choice);Err(SetupError::Unavailable)}
}

/// Held effective timing metadata. A stale present preference must never
/// fall through as standard or authorize a new destination. None means
/// unavailable/malformed selected private config, not permission to send.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum AgentTimingMode{Standard,ReadOnlySlow,ReviewRequired}

#[cfg(unix)]
const TIMING_KEY:&str="native_reviewed_timing";
#[cfg(unix)]
fn timing_profile_binding(home:&Path,revision:&crate::private_file::ProfileConfigRevision)->String{
    use sha2::{Sha256,Digest};
    let mut h=Sha256::new();
    h.update(b"nero-reviewed-timing-profile-v1");
    h.update(revision.conversation_binding(home).as_bytes());
    format!("sha256:{:x}",h.finalize())
}
#[cfg(unix)]
fn timing_config_binding(value:&serde_yaml::Value,profile:&str)->Result<String,SetupError>{
    use sha2::{Sha256,Digest};
    let mut copy=value.clone();
    copy.as_mapping_mut().ok_or(SetupError::Incompatible)?.remove(&serde_yaml::Value::String(TIMING_KEY.into()));
    // Include all other YAML values (including unknown/nested/provider
    // fields), not just the typed subset. Serialize normalized values so
    // the authorized atomic metadata publication can be checked on reload.
    // The binding stays in the owner-private config and is never projected.
    let normalized=serde_yaml::to_string(&copy).map_err(|_|SetupError::Incompatible)?;
    if normalized.len()>2*1024*1024{return Err(SetupError::Incompatible);}
    let mut h=Sha256::new();
    h.update(b"nero-reviewed-timing-config-v1");h.update(profile.as_bytes());
    h.update((normalized.len() as u64).to_be_bytes());h.update(normalized.as_bytes());
    Ok(format!("sha256:{:x}",h.finalize()))
}
#[cfg(unix)]
fn timing_mode(config:&crate::GatewayConfig,value:&serde_yaml::Value,home:&Path,revision:&crate::private_file::ProfileConfigRevision)->Option<AgentTimingMode>{
    let map=value.as_mapping()?;
    if !map.contains_key(&serde_yaml::Value::String(TIMING_KEY.into())){
        return Some(AgentTimingMode::Standard);
    }
    let Some(p)=config.native_reviewed_timing.as_ref()else{return Some(AgentTimingMode::ReviewRequired);};
    let Some(d)=crate::reviewed_local::reviewed_local_destination(config)else{return Some(AgentTimingMode::ReviewRequired);};
    let current_mode=conversation_mode_from_value(config,&revision.conversation_binding(home),value);
    let profile=timing_profile_binding(home,revision);
    let binding=timing_config_binding(value,&profile).ok()?;
    Some(if p.choice==AgentTimingChoice::ReadOnlySlow&&matches!(current_mode,ConversationMode::AgentDefault|ConversationMode::OnDemand)
        &&valid_model(&d.model)&&p.route==d.route&&p.model==d.model&&p.endpoint==d.base
        &&p.profile_binding==profile&&p.config_binding==binding{AgentTimingMode::ReadOnlySlow}else{AgentTimingMode::ReviewRequired})
}
/// Read only; exact raw private config revision is checked before and after
/// status projection. No credentials resolved, no route/agent granted.
pub fn agent_timing_status(home:&Path)->Option<AgentTimingMode>{
    #[cfg(unix)]{
        let(raw,revision)=crate::private_file::read_reviewed_profile_config(home).ok()?;
        let raw=raw.as_deref()?;
        let value:serde_yaml::Value=serde_yaml::from_slice(raw).ok()?;
        let config:crate::GatewayConfig=serde_yaml::from_slice(raw).ok()?;
        crate::validate_config(&config).ok()?;
        let mode=timing_mode(&config,&value,home,&revision)?;
        crate::private_file::read_reviewed_profile_config(home).ok().filter(|(_,r)|r==&revision)?;
        Some(mode)
    }
    #[cfg(not(unix))]{let _=home;None}
}
/// Exact selected loaded config admission for a future held runtime.
/// Never reload or accept ambient/merged provider configuration by value
/// alone; caller still owns its independent physical loaded stamp/claim.
pub fn loaded_agent_timing_status(home:&Path,loaded:&crate::GatewayConfig)->Option<AgentTimingMode>{
    #[cfg(unix)]{
        let(raw,revision)=crate::private_file::read_reviewed_profile_config(home).ok()?;
        let raw=raw.as_deref()?;
        let value:serde_yaml::Value=serde_yaml::from_slice(raw).ok()?;
        let config:crate::GatewayConfig=serde_yaml::from_slice(raw).ok()?;
        crate::validate_config(&config).ok()?;
        if &config!=loaded{return None;}
        let mode=timing_mode(&config,&value,home,&revision)?;
        crate::private_file::read_reviewed_profile_config(home).ok().filter(|(_,r)|r==&revision)?;
        Some(mode)
    }
    #[cfg(not(unix))]{let _=(home,loaded);None}
}
/// Opaque exact loaded timing proof for the selected native host. Retains
/// neither raw config nor credentials. The physical file revision includes
/// bytes, inode and owner-root identity, so even a same-byte replacement
/// invalidates this running host (not just a pending settings review).
/// No provider or model request authority, serialization or renewal.
pub struct AgentTimingScope {
    home:PathBuf,
    mode:AgentTimingMode,
    #[cfg(unix)]
    revision:crate::private_file::ProfileConfigRevision,
}
impl AgentTimingScope{
    pub fn mode(&self)->AgentTimingMode{self.mode}
    pub fn still_current(&self,home:&Path)->bool{
        if home!=self.home{return false;}
        #[cfg(unix)]{
            crate::private_file::read_reviewed_profile_config(home).is_ok_and(|(_,revision)|revision==self.revision)
        }
        #[cfg(not(unix))]{false}
    }
}
/// Capture only a valid standard or read-only slow private timing selection
/// matching the exact loaded config. Malformed, stale and unavailable must
/// never create a standard fallback or a timing scope.
pub fn capture_agent_timing_scope(home:&Path,loaded:&crate::GatewayConfig)->Option<AgentTimingScope>{
    #[cfg(unix)]{
        let(raw,revision)=crate::private_file::read_reviewed_profile_config(home).ok()?;
        let raw=raw.as_deref()?;
        let value:serde_yaml::Value=serde_yaml::from_slice(raw).ok()?;
        let config:crate::GatewayConfig=serde_yaml::from_slice(raw).ok()?;
        crate::validate_config(&config).ok()?;
        if &config!=loaded{return None;}
        let mode=timing_mode(&config,&value,home,&revision)?;
        if mode==AgentTimingMode::ReviewRequired{return None;}
        let scope=AgentTimingScope{home:home.into(),mode,revision};
        scope.still_current(home).then_some(scope)
    }
    #[cfg(not(unix))]{let _=(home,loaded);None}
}

#[cfg(unix)]
fn build_timing(raw:Option<&[u8]>,home:&Path,revision:&crate::private_file::ProfileConfigRevision,choice:AgentTimingChoice)
    ->Result<(Vec<u8>,crate::reviewed_local::ReviewedLocalDestination,AgentTimingMode),SetupError>{
    let raw=raw.ok_or(SetupError::Incompatible)?;
    let mut value:serde_yaml::Value=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    let config:crate::GatewayConfig=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&config).map_err(|_|SetupError::Incompatible)?;
    // Clearing stale metadata is explicit and may use an eligible
    // disabled-agent local route, but opting into slow requires current
    // reviewed Agent semantics and actual eligible selected destination.
    let d=conversation_destination(&config).ok_or(SetupError::Incompatible)?;
    let previous=timing_mode(&config,&value,home,revision).ok_or(SetupError::Incompatible)?;
    let key=serde_yaml::Value::String(TIMING_KEY.into());
    match choice{
        AgentTimingChoice::Standard=>{
            value.as_mapping_mut().ok_or(SetupError::Incompatible)?.remove(&key);
        },
        AgentTimingChoice::ReadOnlySlow=>{
            if !matches!(conversation_mode_from_value(&config,&revision.conversation_binding(home),&value),ConversationMode::AgentDefault|ConversationMode::OnDemand)
                ||crate::reviewed_local::reviewed_local_destination(&config).is_none(){return Err(SetupError::Incompatible);}
            let profile=timing_profile_binding(home,revision);
            let config_binding=timing_config_binding(&value,&profile)?;
            let preference=crate::config::ReviewedAgentTimingPreference{
                choice,route:d.route.clone(),model:d.model.clone(),endpoint:d.base.clone(),profile_binding:profile,config_binding,
            };
            value.as_mapping_mut().ok_or(SetupError::Incompatible)?.insert(key,serde_yaml::to_value(preference).map_err(|_|SetupError::Incompatible)?);
        },
    }
    let output=serde_yaml::to_string(&value).map_err(|_|SetupError::Incompatible)?.into_bytes();
    if output.len()>2*1024*1024{return Err(SetupError::Incompatible);}
    let after:crate::GatewayConfig=serde_yaml::from_slice(&output).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&after).map_err(|_|SetupError::Incompatible)?;
    let expected=match choice{AgentTimingChoice::Standard=>AgentTimingMode::Standard,AgentTimingChoice::ReadOnlySlow=>AgentTimingMode::ReadOnlySlow};
    if timing_mode(&after,&value,home,revision)!=Some(expected){return Err(SetupError::Incompatible);}
    // A timing review changes only this one top-level property. Other
    // provider/history/conversation/unknown values remain exactly equal.
    let mut before_value:serde_yaml::Value=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    before_value.as_mapping_mut().ok_or(SetupError::Incompatible)?.remove(&serde_yaml::Value::String(TIMING_KEY.into()));
    let mut after_value:serde_yaml::Value=serde_yaml::from_slice(&output).map_err(|_|SetupError::Incompatible)?;
    if timing_mode(&after,&after_value,home,revision)!=Some(expected){return Err(SetupError::Incompatible);}
    after_value.as_mapping_mut().ok_or(SetupError::Incompatible)?.remove(&serde_yaml::Value::String(TIMING_KEY.into()));
    if before_value!=after_value{return Err(SetupError::Incompatible);}
    Ok((output,d,previous))
}
/// Held existing model-settings CAS phase. No provider request, timing
/// activation or mutation grant. Standard explicitly clears stale metadata;
/// a genuinely absent/standard choice is already a no-op.
pub fn review_agent_timing(home:&Path,choice:AgentTimingChoice)->Result<LocalModelReview,SetupError>{
    #[cfg(unix)]{
        let(raw,revision)=crate::private_file::read_reviewed_profile_config(home).map_err(|_|SetupError::Unavailable)?;
        let(_,d,previous)=build_timing(raw.as_deref(),home,&revision,choice)?;
        let expected=match choice{AgentTimingChoice::Standard=>AgentTimingMode::Standard,AgentTimingChoice::ReadOnlySlow=>AgentTimingMode::ReadOnlySlow};
        if previous==expected{return Err(SetupError::Changed);}
        if !crate::private_file::read_reviewed_profile_config(home).is_ok_and(|(_,r)|r==revision){return Err(SetupError::Changed);}
        Ok(LocalModelReview{home:home.to_path_buf(),model:d.model,route:d.route,endpoint:d.base,
            port:0,agent_enabled:None,history_enabled:None,conversation_choice:None,timing_choice:Some(choice),configured_route:false,expires:Instant::now()+REVIEW_TTL,revision})
    }
    #[cfg(not(unix))]{let _=(home,choice);Err(SetupError::Unavailable)}
}

/// Safe metadata about an explicitly configured candidate. This is not a
/// model availability result, provider credential, or permission to send.
#[derive(Clone,PartialEq,Eq)]
pub struct ConfiguredModelCandidate {
    pub route:String,
    pub model:String,
    pub endpoint:String,
    pub selected:bool,
}

/// One owner-local metadata list, scoped to the exact selected physical
/// profile/config revision. No raw config, paths or credentials projected.
/// Not Clone, Debug or Serialize; consume it for one exact route review.
pub struct ConfiguredModelSelection {
    home:PathBuf,
    entries:Vec<ConfiguredModelCandidate>,
    expires:Instant,
    #[cfg(unix)]
    revision:crate::private_file::ProfileConfigRevision,
}
impl ConfiguredModelSelection {
    pub fn still_current(&self,home:&Path)->bool{
        if home!=self.home||Instant::now()>=self.expires{return false;}
        #[cfg(unix)]{
            crate::private_file::read_reviewed_profile_config(home).is_ok_and(|(_,r)|r==self.revision)
                &&Instant::now()<self.expires
        }
        #[cfg(not(unix))]{false}
    }
    /// Caller must also recheck after rendering its exact owner-scoped view.
    pub fn entries(&self,home:&Path)->Option<&[ConfiguredModelCandidate]>{
        self.still_current(home).then_some(self.entries.as_slice())
    }
    pub fn expires(&self)->Instant{self.expires}
}

pub(crate) fn safe_configured_label(value:&str,model:bool)->bool{
    // Deliberately narrower than manual model input: do not project path-
    // like, URL-like or secret-looking labels merely because they parse.
    if value.is_empty()||value.len()>(if model{MAX_MODEL_CHARS}else{64})
        ||!value.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'|b'.')||(model&&b==b':'))
        ||value.contains("..")||!value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        ||!value.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric){return false;}
    for part in value.split(':'){
        let lower=part.to_ascii_lowercase();
        if part.is_empty()||["sk-","sk_","ghp_","gho_","ghu_","ghs_","ghr_","github_pat_","xox","akia","eyj","bearer","token","secret","password","apikey","api_key","private"]
            .iter().any(|prefix|lower.starts_with(prefix))
            ||(part.len()>24&&part.bytes().all(|b|b.is_ascii_alphanumeric())){return false;}
    }
    true
}

/// Compare against literal values under credential-like keys in the already
/// selected private config; never retain or project them. This conservative
/// bounded screen is not a general secret classifier.
#[cfg(unix)]
pub(crate) fn credentials_in_config<'a>(value:&'a serde_yaml::Value,sensitive:bool,out:&mut Vec<&'a str>,budget:&mut usize)->Result<(),SetupError>{
    use serde_yaml::Value;
    *budget=budget.checked_sub(1).ok_or(SetupError::Incompatible)?;
    match value{
        Value::String(s) if sensitive&&!s.is_empty()=>{
            if out.len()>=512{return Err(SetupError::Incompatible);}
            out.push(s);
        },
        Value::Mapping(map)=>for (key,value) in map{
            let sensitive_key=key.as_str().is_some_and(|key|{
                let normalized:String=key.to_ascii_lowercase().chars().filter(|c|c.is_ascii_alphanumeric()).collect();
                ["apikey","credential","secret","password","token","clientid","authorization","authkey","privatekey"].iter().any(|part|normalized.contains(part))
            });
            if sensitive{credentials_in_config(key,true,out,budget)?;}
            credentials_in_config(value,sensitive||sensitive_key,out,budget)?;
        },
        Value::Sequence(rows)=>for value in rows{credentials_in_config(value,sensitive,out,budget)?;},
        Value::Tagged(tagged)=>credentials_in_config(&tagged.value,sensitive,out,budget)?,
        _=>{},
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn configured_candidates(raw:&[u8])->Result<Vec<ConfiguredModelCandidate>,SetupError>{
    use std::collections::BTreeSet;
    let config:crate::GatewayConfig=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&config).map_err(|_|SetupError::Incompatible)?;
    let raw_value:serde_yaml::Value=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    let mut literal_credentials=Vec::new();let mut budget=20_000usize;
    credentials_in_config(&raw_value,false,&mut literal_credentials,&mut budget)?;
    let mut routes=BTreeSet::new();
    if let Some(route)=config.model.as_ref(){routes.insert(route.clone());}
    let mut configured_count=routes.len();
    // Never reinterpret an invalid provider key as another provider route.
    for (provider,entry) in &config.llm_providers{
        if let Some(model)=entry.model.as_ref(){
            let route=format!("{provider}:{model}");
            if config.model.as_deref()!=Some(route.as_str()){
                configured_count+=1;
                if configured_count>MAX_CONFIGURED_ROUTES{return Err(SetupError::Incompatible);}
            }
            if safe_configured_label(provider,false){routes.insert(route);}
        }
    }
    for route in crate::provider_model_setup::catalog_routes(&config,&raw_value).map_err(|_|SetupError::Incompatible)?{
        routes.insert(route);
    }
    if routes.len()>MAX_CONFIGURED_ROUTES{return Err(SetupError::Incompatible);}
    let mut eligible=Vec::new();
    for route in routes{
        let Some((provider,model))=route.split_once(':')else{continue;};
        if !safe_configured_label(provider,false)||!safe_configured_label(model,true)||!valid_model(model){continue;}
        // Suppress literal credentials even when disguised as model or
        // provider names or embedded in a tag. Short credentials compare as
        // exact names only; longer credentials use conservative substring.
        if literal_credentials.iter().any(|secret|{
            provider==*secret||model==*secret||route==*secret
                ||(secret.len()>=4&&route.contains(*secret))
        }){continue;}
        let mut candidate=config.clone();candidate.native_reviewed_agent=true;candidate.model=Some(route.clone());
        let Some(destination)=crate::reviewed_local::reviewed_local_destination(&candidate)else{continue;};
        eligible.push(ConfiguredModelCandidate{selected:config.model.as_deref()==Some(route.as_str()),
            route:destination.route,model:destination.model,endpoint:destination.base});
    }
    Ok(eligible)
}

/// Held owner-local metadata only. No provider discovery, endpoint request,
/// model or route mutation. Callers admit it only in an explicit selected UI.
pub fn configured_models(home:&Path)->Result<ConfiguredModelSelection,SetupError>{
    #[cfg(unix)]{
        let(raw,revision)=crate::private_file::read_reviewed_profile_config(home).map_err(|_|SetupError::Unavailable)?;
        let entries=configured_candidates(raw.as_deref().ok_or(SetupError::Incompatible)?)?;
        if !crate::private_file::read_reviewed_profile_config(home).is_ok_and(|(_,r)|r==revision){return Err(SetupError::Changed);}
        Ok(ConfiguredModelSelection{home:home.to_path_buf(),entries,expires:Instant::now()+REVIEW_TTL,revision})
    }
    #[cfg(not(unix))]{let _=home;Err(SetupError::Unavailable)}
}

#[cfg(unix)]
fn build_configured_route(raw:Option<&[u8]>,route:&str)->Result<(Vec<u8>,ConfiguredModelCandidate),SetupError>{
    let raw=raw.ok_or(SetupError::Incompatible)?;
    let candidate=configured_candidates(raw)?.into_iter().find(|c|c.route==route).ok_or(SetupError::Invalid)?;
    if candidate.selected{return Err(SetupError::Changed);}
    let mut document:serde_yaml::Value=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    let config:crate::GatewayConfig=serde_yaml::from_slice(raw).map_err(|_|SetupError::Incompatible)?;
    let map=document.as_mapping_mut().ok_or(SetupError::Incompatible)?;
    let key=|v:&str|serde_yaml::Value::String(v.into());
    map.insert(key("model"),key(route));
    // Same explicit history revocation as manual model setup. Preserve the
    // old conversation preference and native_reviewed_agent flag verbatim:
    // a different route makes that explicit preference ReviewRequired.
    map.remove(&key("native_reviewed_history"));
    let output=serde_yaml::to_string(&document).map_err(|_|SetupError::Incompatible)?.into_bytes();
    if output.len()>2*1024*1024{return Err(SetupError::Incompatible);}
    let after:crate::GatewayConfig=serde_yaml::from_slice(&output).map_err(|_|SetupError::Incompatible)?;
    crate::validate_config(&after).map_err(|_|SetupError::Incompatible)?;
    if after.model.as_deref()!=Some(route)||after.llm_providers!=config.llm_providers
        ||after.native_reviewed_agent!=config.native_reviewed_agent||after.native_conversation_default!=config.native_conversation_default
        ||after.native_reviewed_history.is_some(){return Err(SetupError::Incompatible);}
    Ok((output,candidate))
}

/// Consume the exact unexpired selected metadata list into the existing
/// owner-private config review. Selection never saves or calls any provider.
pub fn review_configured_route(home:&Path,selection:ConfiguredModelSelection,route:&str)->Result<LocalModelReview,SetupError>{
    if !selection.still_current(home){return Err(SetupError::Changed);}
    #[cfg(unix)]{
        let selected=selection.entries.iter().find(|c|c.route==route).ok_or(SetupError::Invalid)?;
        if selected.selected{return Err(SetupError::Changed);}
        let(raw,revision)=crate::private_file::read_reviewed_profile_config(home).map_err(|_|SetupError::Changed)?;
        if revision!=selection.revision||Instant::now()>=selection.expires{return Err(SetupError::Changed);}
        let(_,candidate)=build_configured_route(raw.as_deref(),route)?;
        if &candidate!=selected||!selection.still_current(home){return Err(SetupError::Changed);}
        Ok(LocalModelReview{home:home.to_path_buf(),model:candidate.model,route:candidate.route,endpoint:candidate.endpoint,
            port:0,agent_enabled:None,history_enabled:None,conversation_choice:None,timing_choice:None,configured_route:true,expires:Instant::now()+REVIEW_TTL,revision})
    }
    #[cfg(not(unix))]{let _=(selection,route);Err(SetupError::Unavailable)}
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
            let output=match (review.agent_enabled,review.history_enabled,review.conversation_choice,review.timing_choice,review.configured_route){
                (Some(enabled),None,None,None,false)=>build_agent(raw.as_deref(),enabled).map(|(bytes,_,_)|bytes),
                (None,Some(enabled),None,None,false)=>build_history(raw.as_deref(),enabled).map(|(bytes,_,_,_)|bytes),
                (None,None,Some(choice),None,false)=>build_conversation(raw.as_deref(),&review.revision.conversation_binding(home),choice).map(|(bytes,_,_)|bytes),
                (None,None,None,Some(choice),false)=>build_timing(raw.as_deref(),home,&review.revision,choice).and_then(|(bytes,d,_)|
                    if d.route==review.route&&d.model==review.model&&d.base==review.endpoint{Ok(bytes)}else{Err(SetupError::Changed)}),
                (None,None,None,None,true)=>build_configured_route(raw.as_deref(),&review.route).map(|(bytes,_)|bytes),
                (None,None,None,None,false)=>build(raw.as_deref(),&review.model,review.port),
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
    const CONVERSATION_CONFIG:&[u8]=b"model: 'nero-local:qwen3.5:0.8b'\nllm_providers:\n  nero-local: {base_url: 'http://127.0.0.1:11434/v1'}\n  other: {api_key: 'SYNTHETIC_NOT_A_REAL_KEY'}\nunknown_future_value: {hello: [1, 2]}\n";
    fn timing_fixture(home:&Path){
        write(home,CONVERSATION_CONFIG);
        save(home,review_conversation_default(home,ConversationChoice::AgentDefault).unwrap()).unwrap();
        save(home,review_history_mode(home,true).unwrap()).unwrap();
    }
    fn value(home:&Path)->serde_yaml::Value{
        serde_yaml::from_slice(&std::fs::read(home.join("config.yaml")).unwrap()).unwrap()
    }
    fn put_value(home:&Path,doc:&serde_yaml::Value){
        write(home,serde_yaml::to_string(doc).unwrap().as_bytes());
    }
    #[test]
    fn reviewed_read_only_timing_exact_review_save_loaded_match_and_standard_clear(){
        let temp=private();let home=temp.path().canonicalize().unwrap();timing_fixture(&home);
        let path=home.join("config.yaml");let before=std::fs::read(&path).unwrap();
        assert_eq!(agent_timing_status(&home),Some(AgentTimingMode::Standard));
        assert!(matches!(review_agent_timing(&home,AgentTimingChoice::Standard),Err(SetupError::Changed)));
        let old:crate::GatewayConfig=serde_yaml::from_slice(&before).unwrap();
        let reviewed=review_agent_timing(&home,AgentTimingChoice::ReadOnlySlow).unwrap();
        assert_eq!(reviewed.timing_choice(),Some(AgentTimingChoice::ReadOnlySlow));
        assert_eq!(reviewed.model(),"qwen3.5:0.8b");assert_eq!(reviewed.route(),"nero-local:qwen3.5:0.8b");
        assert_eq!(reviewed.endpoint(),"http://127.0.0.1:11434/v1");assert!(reviewed.still_current(&home));
        assert_eq!(std::fs::read(&path).unwrap(),before);
        let saved=save(&home,reviewed).unwrap();assert!(saved.still_current(&home));
        assert_eq!(agent_timing_status(&home),Some(AgentTimingMode::ReadOnlySlow));
        assert_eq!(loaded_agent_timing_status(&home,&old),None);assert!(capture_agent_timing_scope(&home,&old).is_none());
        let raw=std::fs::read(&path).unwrap();let loaded:crate::GatewayConfig=serde_yaml::from_slice(&raw).unwrap();
        assert_eq!(loaded_agent_timing_status(&home,&loaded),Some(AgentTimingMode::ReadOnlySlow));
        let scope=capture_agent_timing_scope(&home,&loaded).unwrap();assert_eq!(scope.mode(),AgentTimingMode::ReadOnlySlow);assert!(scope.still_current(&home));
        let typed=loaded.native_reviewed_timing.as_ref().unwrap();
        assert_eq!(typed.choice,AgentTimingChoice::ReadOnlySlow);
        assert!(typed.profile_binding.starts_with("sha256:")&&typed.config_binding.starts_with("sha256:"));
        assert_eq!(typed.profile_binding.len(),71);assert_eq!(typed.config_binding.len(),71);
        let mut after=value(&home);after.as_mapping_mut().unwrap().remove(&serde_yaml::Value::String(TIMING_KEY.into()));
        assert_eq!(after,serde_yaml::from_slice::<serde_yaml::Value>(&before).unwrap());
        assert_eq!(history_mode_status(&home),Some(true));
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::AgentDefault));
        assert!(matches!(review_agent_timing(&home,AgentTimingChoice::ReadOnlySlow),Err(SetupError::Changed)));
        let clear=review_agent_timing(&home,AgentTimingChoice::Standard).unwrap();
        assert_eq!(clear.timing_choice(),Some(AgentTimingChoice::Standard));assert!(clear.still_current(&home));
        save(&home,clear).unwrap();assert!(!saved.still_current(&home));assert!(!scope.still_current(&home));
        assert_eq!(value(&home),after);assert_eq!(agent_timing_status(&home),Some(AgentTimingMode::Standard));
        assert!(loaded_agent_timing_status(&home,&loaded).is_none());
    }
    #[test]
    fn reviewed_timing_stale_route_unknown_value_foreign_copy_and_exact_clear(){
        let temp=private();let home=temp.path().canonicalize().unwrap();timing_fixture(&home);
        save(&home,review_agent_timing(&home,AgentTimingChoice::ReadOnlySlow).unwrap()).unwrap();
        let original=value(&home);
        let foreign=private();let foreign=foreign.path().canonicalize().unwrap();put_value(&foreign,&original);
        assert_eq!(agent_timing_status(&foreign),Some(AgentTimingMode::ReviewRequired));
        assert!(matches!(review_agent_timing(&foreign,AgentTimingChoice::ReadOnlySlow),Err(SetupError::Incompatible)));
        for change in 0..4{
            let mut changed=original.clone();
            match change{
                0=>{changed["unknown_future_value"]["hello"]=serde_yaml::from_str("[1,3]").unwrap();},
                1=>{changed["llm_providers"]["nero-local"]["base_url"]="http://127.0.0.1:11435/v1".into();},
                2=>{changed["native_reviewed_agent"]=false.into();},
                _=>{changed[TIMING_KEY]=serde_yaml::Value::Null;},
            }
            put_value(&home,&changed);
            assert_eq!(agent_timing_status(&home),Some(AgentTimingMode::ReviewRequired),"change {change}");
            let loaded:crate::GatewayConfig=serde_yaml::from_value(changed.clone()).unwrap();
            assert_eq!(loaded_agent_timing_status(&home,&loaded),Some(AgentTimingMode::ReviewRequired));
            let clear=review_agent_timing(&home,AgentTimingChoice::Standard).unwrap();
            save(&home,clear).unwrap();
            changed.as_mapping_mut().unwrap().remove(&serde_yaml::Value::String(TIMING_KEY.into()));
            assert_eq!(value(&home),changed);assert_eq!(agent_timing_status(&home),Some(AgentTimingMode::Standard));
        }
        put_value(&home,&original);
        let mut malformed=original.clone();malformed[TIMING_KEY]["choice"]="invented".into();
        put_value(&home,&malformed);assert_eq!(agent_timing_status(&home),None);
        assert!(matches!(review_agent_timing(&home,AgentTimingChoice::Standard),Err(SetupError::Incompatible)));
        let mut stale=original.clone();stale["unknown_future_value"]["hello"]=serde_yaml::from_str("[1,4]").unwrap();
        put_value(&home,&stale);assert_eq!(agent_timing_status(&home),Some(AgentTimingMode::ReviewRequired));
        save(&home,review_agent_timing(&home,AgentTimingChoice::ReadOnlySlow).unwrap()).unwrap();
        assert_eq!(agent_timing_status(&home),Some(AgentTimingMode::ReadOnlySlow));
    }
    #[test]
    fn explicit_timing_never_admits_legacy_generic_agent_fallback(){
        let temp=private();let home=temp.path().canonicalize().unwrap();
        write(&home,CONVERSATION_CONFIG);
        save(&home,review_agent_mode(&home,true).unwrap()).unwrap();
        let before:crate::GatewayConfig=serde_yaml::from_value(value(&home)).unwrap();
        assert!(legacy_generic_dispatch_allowed(&home,&before));
        save(&home,review_agent_timing(&home,AgentTimingChoice::ReadOnlySlow).unwrap()).unwrap();
        let after:crate::GatewayConfig=serde_yaml::from_value(value(&home)).unwrap();
        assert!(!legacy_generic_dispatch_allowed(&home,&before));
        assert!(!legacy_generic_dispatch_allowed(&home,&after));
        let mut stale=value(&home);stale[TIMING_KEY]=serde_yaml::Value::Null;put_value(&home,&stale);
        assert!(!legacy_generic_dispatch_allowed(&home,&before));
    }
    #[test]
    fn reviewed_timing_private_cas_rejects_same_bytes_inode_swap_foreign_save_and_expiry(){
        let temp=private();let home=temp.path().canonicalize().unwrap();timing_fixture(&home);
        let foreign=private();let foreign=foreign.path().canonicalize().unwrap();timing_fixture(&foreign);
        let path=home.join("config.yaml");let raw=std::fs::read(&path).unwrap();
        let foreign_raw=std::fs::read(foreign.join("config.yaml")).unwrap();
        let review=review_agent_timing(&home,AgentTimingChoice::ReadOnlySlow).unwrap();
        assert!(matches!(save(&foreign,review),Err(SetupError::Changed)));
        assert_eq!(std::fs::read(foreign.join("config.yaml")).unwrap(),foreign_raw);
        let review=review_agent_timing(&home,AgentTimingChoice::ReadOnlySlow).unwrap();
        write(&home,&raw);assert!(!review.still_current(&home));
        assert!(matches!(save(&home,review),Err(SetupError::Changed)));assert_eq!(std::fs::read(&path).unwrap(),raw);
        let mut expired=review_agent_timing(&home,AgentTimingChoice::ReadOnlySlow).unwrap();
        expired.expires=Instant::now()-Duration::from_secs(1);
        assert!(matches!(save(&home,expired),Err(SetupError::Expired)));assert_eq!(std::fs::read(&path).unwrap(),raw);
        let saved=save(&home,review_agent_timing(&home,AgentTimingChoice::ReadOnlySlow).unwrap()).unwrap();
        let exact=std::fs::read(&path).unwrap();let exact_loaded=serde_yaml::from_slice(&exact).unwrap();
        let timing_scope=capture_agent_timing_scope(&home,&exact_loaded).unwrap();write(&home,&exact);assert!(!timing_scope.still_current(&home));
        assert!(!saved.still_current(&home),"same-value replacement revokes the exact pending reload receipt");
        std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(agent_timing_status(&home),None);assert!(matches!(review_agent_timing(&home,AgentTimingChoice::Standard),Err(SetupError::Unavailable)));
    }
    const ROUTE_ROSTER_CONFIG:&[u8]=br#"
model: 'nero-local:qwen3.5:0.8b'
llm_providers:
  nero-local:
    base_url: 'http://127.0.0.1:11434/v1'
    model: 'qwen3.5:0.8b'
    unknown_provider_value: 'preserve exactly'
  local-second:
    base_url: 'http://127.0.0.1:11435/v1'
    model: 'gemma4:2b'
    temperature: 0.2
  keyed:
    base_url: 'http://127.0.0.1:11434/v1'
    model: 'keyed-only'
    api_key: 'fixture-credential-value'
  no-model:
    base_url: 'http://127.0.0.1:11434/v1'
  remote:
    base_url: 'https://example.invalid/v1'
    model: 'remote-model'
  cloud:
    base_url: 'http://127.0.0.1:11434/v1'
    model: 'qwen3:cloud'
  path:
    base_url: 'http://127.0.0.1:11434/v1'
    model: 'private/path/model'
  disguised:
    base_url: 'http://127.0.0.1:11434/v1'
    model: 'fixture-credential-value'
  hidden:
    base_url: 'http://127.0.0.1:11434/v1'
    model: 'opaque-unknown-value'
  token:
    base_url: 'http://127.0.0.1:11434/v1'
    model: 'normal-tag'
  'local-second:bogus':
    base_url: 'http://127.0.0.1:11434/v1'
    model: 'should-not-reinterpret'
  process:
    base_url: 'http://127.0.0.1:11434/v1'
    model: 'process-model'
    command: 'never-run-this'
future_unknown:
  client_secret: 'opaque-unknown-value'
  nested: [1, {x: y}]
"#;
    #[test]
    fn configured_route_metadata_exact_local_candidates_without_write_or_discovery(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        write(&home,ROUTE_ROSTER_CONFIG);
        let select=configured_models(&home).unwrap();
        let candidates=select.entries(&home).unwrap();
        assert_eq!(candidates.len(),2);
        assert_eq!(candidates.iter().map(|c|c.route.as_str()).collect::<Vec<_>>(),vec!["local-second:gemma4:2b","nero-local:qwen3.5:0.8b"]);
        assert_eq!(candidates[0].model,"gemma4:2b");assert_eq!(candidates[0].endpoint,"http://127.0.0.1:11435/v1");assert!(!candidates[0].selected);
        assert_eq!(candidates[1].model,"qwen3.5:0.8b");assert!(candidates[1].selected);
        assert_eq!(std::fs::read(&path).unwrap(),ROUTE_ROSTER_CONFIG);
        assert!(matches!(review_configured_route(&home,select,"nero-local:qwen3.5:0.8b"),Err(SetupError::Changed)));
        let select=configured_models(&home).unwrap();
        assert!(matches!(review_configured_route(&home,select,"local-second:invented"),Err(SetupError::Invalid)));
        let select=configured_models(&home).unwrap();
        assert!(matches!(review_configured_route(&home,select,"keyed:keyed-only"),Err(SetupError::Invalid)));
        assert_eq!(std::fs::read(&path).unwrap(),ROUTE_ROSTER_CONFIG);
    }
    #[test]
    fn configured_route_review_save_preserves_all_provider_and_unknown_fields_and_revokes_history(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        write(&home,ROUTE_ROSTER_CONFIG);
        save(&home,review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap()).unwrap();
        save(&home,review_history_mode(&home,true).unwrap()).unwrap();
        let before=std::fs::read(&path).unwrap();
        let selection=configured_models(&home).unwrap();
        let reviewed=review_configured_route(&home,selection,"local-second:gemma4:2b").unwrap();
        assert!(reviewed.configured_route());assert_eq!(reviewed.route(),"local-second:gemma4:2b");assert_eq!(reviewed.endpoint(),"http://127.0.0.1:11435/v1");
        assert_eq!(reviewed.model(),"gemma4:2b");assert_eq!(std::fs::read(&path).unwrap(),before);
        let saved=save(&home,reviewed).unwrap();assert!(saved.still_current(&home));
        let after=std::fs::read(&path).unwrap();
        let mut expected:serde_yaml::Value=serde_yaml::from_slice(&before).unwrap();
        let map=expected.as_mapping_mut().unwrap();let key=|s:&str|serde_yaml::Value::String(s.into());
        map.insert(key("model"),key("local-second:gemma4:2b"));map.remove(&key("native_reviewed_history"));
        assert_eq!(serde_yaml::from_slice::<serde_yaml::Value>(&after).unwrap(),expected);
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::ReviewRequired));
        assert_eq!(history_mode_status(&home),Some(false));
        let selection=configured_models(&home).unwrap();
        assert!(selection.entries(&home).unwrap().iter().any(|c|c.selected&&c.route=="local-second:gemma4:2b"));
    }
    #[test]
    fn configured_route_selection_and_review_refuse_stale_foreign_replaced_or_expired_scope(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        let other=private();let foreign=other.path().canonicalize().unwrap();
        write(&home,ROUTE_ROSTER_CONFIG);write(&foreign,ROUTE_ROSTER_CONFIG);
        let selection=configured_models(&home).unwrap();
        assert!(selection.entries(&foreign).is_none());
        assert!(matches!(review_configured_route(&foreign,selection,"local-second:gemma4:2b"),Err(SetupError::Changed)));
        assert_eq!(std::fs::read(foreign.join("config.yaml")).unwrap(),ROUTE_ROSTER_CONFIG);
        let selection=configured_models(&home).unwrap();
        // Same bytes, different physical revision.
        write(&home,ROUTE_ROSTER_CONFIG);
        assert!(selection.entries(&home).is_none());
        assert!(matches!(review_configured_route(&home,selection,"local-second:gemma4:2b"),Err(SetupError::Changed)));
        let mut selection=configured_models(&home).unwrap();selection.expires=Instant::now()-Duration::from_secs(1);
        assert!(!selection.still_current(&home));
        assert!(matches!(review_configured_route(&home,selection,"local-second:gemma4:2b"),Err(SetupError::Changed)));
        let selection=configured_models(&home).unwrap();
        let reviewed=review_configured_route(&home,selection,"local-second:gemma4:2b").unwrap();
        let changed=[ROUTE_ROSTER_CONFIG,b"\nfuture_edit: true\n"].concat();write(&home,&changed);
        assert!(matches!(save(&home,reviewed),Err(SetupError::Changed)));assert_eq!(std::fs::read(&path).unwrap(),changed);
        std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(configured_models(&home),Err(SetupError::Unavailable)));
        std::fs::remove_file(&path).unwrap();
        symlink(foreign.join("config.yaml"),&path).unwrap();
        assert!(matches!(configured_models(&home),Err(SetupError::Unavailable)));
        assert_eq!(std::fs::read(foreign.join("config.yaml")).unwrap(),ROUTE_ROSTER_CONFIG);
    }
    #[test]
    fn configured_route_cap_fails_closed_no_truncated_choices_or_writes(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        let mut raw=String::from("model: 'route0:model0'\nllm_providers:\n");
        for index in 0..32{raw.push_str(&format!("  route{index}: {{base_url: 'http://127.0.0.1:11434/v1', model: 'model{index}'}}\n"));}
        write(&home,raw.as_bytes());
        let selection=configured_models(&home).unwrap();assert_eq!(selection.entries(&home).unwrap().len(),MAX_CONFIGURED_ROUTES);
        raw.push_str("  overflow: {base_url: 'http://127.0.0.1:11434/v1', model: 'model-overflow'}\n");
        write(&home,raw.as_bytes());
        assert!(matches!(configured_models(&home),Err(SetupError::Incompatible)));
        assert_eq!(std::fs::read(&path).unwrap(),raw.as_bytes());
    }

    #[test]
    fn legacy_generic_dispatch_requires_matching_legacy_private_config_or_genuinely_absent(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        let mut loaded=crate::GatewayConfig::default();
        assert!(legacy_generic_dispatch_allowed(&home,&loaded));
        loaded.native_reviewed_agent=true;
        assert!(!legacy_generic_dispatch_allowed(&home,&loaded));
        loaded.native_reviewed_agent=false;
        write(&home,CONVERSATION_CONFIG);
        assert!(legacy_generic_dispatch_allowed(&home,&loaded));
        save(&home,review_agent_mode(&home,true).unwrap()).unwrap();
        assert!(!legacy_generic_dispatch_allowed(&home,&loaded));
        loaded.native_reviewed_agent=true;
        assert!(legacy_generic_dispatch_allowed(&home,&loaded));
        save(&home,review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap()).unwrap();
        assert!(!legacy_generic_dispatch_allowed(&home,&loaded));
        let explicit:crate::GatewayConfig=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(!legacy_generic_dispatch_allowed(&home,&explicit));
        save(&home,review_conversation_default(&home,ConversationChoice::ChatOnly).unwrap()).unwrap();
        loaded.native_reviewed_agent=false;
        assert!(!legacy_generic_dispatch_allowed(&home,&loaded));
        let explicit:crate::GatewayConfig=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(!legacy_generic_dispatch_allowed(&home,&explicit));
        write(&home,b"invalid: [");
        assert!(!legacy_generic_dispatch_allowed(&home,&loaded));
        write(&home,b"native_conversation_default: null\n");
        assert!(!legacy_generic_dispatch_allowed(&home,&loaded));
        write(&home,CONVERSATION_CONFIG);
        std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!legacy_generic_dispatch_allowed(&home,&loaded));
    }
    #[test]
    fn conversation_default_present_null_requires_explicit_review_not_native_fallback(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        for enabled in [false,true]{
            let mut raw=CONVERSATION_CONFIG.to_vec();
            raw.extend_from_slice(format!("native_reviewed_agent: {enabled}\nnative_conversation_default: null\n").as_bytes());
            write(&home,&raw);
            assert_eq!(conversation_mode_status(&home),Some(ConversationMode::ReviewRequired));
            assert_eq!(std::fs::read(&path).unwrap(),raw,"status must not migrate invalid metadata");
            let loaded:crate::GatewayConfig=serde_yaml::from_slice(&raw).unwrap();
            assert!(!legacy_generic_dispatch_allowed(&home,&loaded));
            let review=review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(),raw,"review must not change invalid metadata");
            save(&home,review).unwrap();
            assert_eq!(conversation_mode_status(&home),Some(ConversationMode::AgentDefault));
        }
        let mut raw=CONVERSATION_CONFIG.to_vec();
        raw.extend_from_slice(b"native_conversation_default: {choice: unknown}\n");
        write(&home,&raw);
        assert_eq!(conversation_mode_status(&home),None);
        write(&home,b"invalid: [");
        assert_eq!(conversation_mode_status(&home),None);
        write(&home,CONVERSATION_CONFIG);
        std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(conversation_mode_status(&home),None);
    }
    #[test]
    fn conversation_default_old_configs_stay_legacy_or_on_demand_explicit_choices_only(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        let defaults=crate::GatewayConfig::default();
        assert!(!defaults.native_reviewed_agent&&defaults.native_conversation_default.is_none());
        write(&home,CONVERSATION_CONFIG);
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::LegacyChatOnly));
        assert_eq!(agent_mode_status(&home),Some(false));
        // The existing on-demand flag is not equivalent to a reviewed default.
        save(&home,review_agent_mode(&home,true).unwrap()).unwrap();
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::OnDemand));
        let before=std::fs::read(&path).unwrap();
        let review=review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap();
        assert_eq!(review.conversation_choice(),Some(ConversationChoice::AgentDefault));
        assert_eq!(review.route(),"nero-local:qwen3.5:0.8b");
        assert_eq!(review.endpoint(),"http://127.0.0.1:11434/v1");
        assert_eq!(std::fs::read(&path).unwrap(),before);
        let stale=review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap();
        let saved=save(&home,review).unwrap();
        assert!(saved.still_current(&home));
        assert!(matches!(save(&home,stale),Err(SetupError::Changed)));
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::AgentDefault));
        assert_eq!(history_mode_status(&home),Some(false));
        let actual:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let old:serde_yaml::Value=serde_yaml::from_slice(&before).unwrap();
        for name in ["model","llm_providers","unknown_future_value","native_reviewed_agent"]{assert_eq!(actual[name],old[name]);}
        assert_eq!(actual["native_conversation_default"]["choice"],"agent_default");
        assert!(actual["native_conversation_default"]["profile_binding"].as_str().unwrap().starts_with("sha256:"));
        save(&home,review_history_mode(&home,true).unwrap()).unwrap();
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::AgentDefault));
        save(&home,review_conversation_default(&home,ConversationChoice::ChatOnly).unwrap()).unwrap();
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::ChatOnly));
        assert_eq!(agent_mode_status(&home),Some(false));assert_eq!(history_mode_status(&home),None);
        let actual:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(actual.get("native_reviewed_history").is_none());
        for name in ["model","llm_providers","unknown_future_value"]{assert_eq!(actual[name],old[name]);}
        // Explicit old capability toggle remains compatible, selecting only
        // on-demand; it cannot resurrect the old default or history.
        save(&home,review_agent_mode(&home,true).unwrap()).unwrap();
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::OnDemand));
        assert_eq!(history_mode_status(&home),Some(false));
    }
    #[test]
    fn conversation_default_stale_destination_and_profile_requires_new_review(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        write(&home,CONVERSATION_CONFIG);
        save(&home,review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap()).unwrap();
        save(&home,review_history_mode(&home,true).unwrap()).unwrap();
        let bytes=std::fs::read(&path).unwrap();
        let other=private();let other_home=other.path().canonicalize().unwrap();
        write(&other_home,&bytes);
        assert_eq!(conversation_mode_status(&other_home),Some(ConversationMode::ReviewRequired));
        let fresh=review_conversation_default(&other_home,ConversationChoice::AgentDefault).unwrap();
        assert!(matches!(save(&home,fresh),Err(SetupError::Changed)));
        save(&other_home,review_conversation_default(&other_home,ConversationChoice::AgentDefault).unwrap()).unwrap();
        assert_eq!(conversation_mode_status(&other_home),Some(ConversationMode::AgentDefault));
        assert_eq!(history_mode_status(&other_home),Some(true),"rebind must preserve existing history preference; each send still requires exact review");
        let copied:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(other_home.join("config.yaml")).unwrap()).unwrap();
        let original:serde_yaml::Value=serde_yaml::from_slice(&bytes).unwrap();
        assert_eq!(copied["native_reviewed_history"],original["native_reviewed_history"]);
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        let original:serde_yaml::Value=serde_yaml::from_slice(&bytes).unwrap();
        for (model,base) in [("nero-local:other","http://127.0.0.1:11434/v1"),("nero-local:qwen3.5:0.8b","http://127.0.0.1:11435/v1")]{
            let mut changed=original.clone();changed["model"]=serde_yaml::Value::String(model.into());
            changed["llm_providers"]["nero-local"]["base_url"]=serde_yaml::Value::String(base.into());
            write(&home,serde_yaml::to_string(&changed).unwrap().as_bytes());
            assert_eq!(conversation_mode_status(&home),Some(ConversationMode::ReviewRequired));
        }
        // Same model but different route is not the reviewed choice.
        let mut changed=original.clone();
        changed["model"]=serde_yaml::Value::String("alternate:qwen3.5:0.8b".into());
        changed["llm_providers"]["alternate"]=original["llm_providers"]["nero-local"].clone();
        write(&home,serde_yaml::to_string(&changed).unwrap().as_bytes());
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::ReviewRequired));
        write(&home,&bytes);
        // Existing reviewed model edit preserves the invalidated preference;
        // it does not silently fallback or select a new default.
        save(&home,review(&home,"other",11435).unwrap()).unwrap();
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::ReviewRequired));
        let reviewed=review_conversation_default(&home,ConversationChoice::ChatOnly).unwrap();
        assert_eq!(reviewed.route(),"nero-local:other");
        save(&home,reviewed).unwrap();assert_eq!(conversation_mode_status(&home),Some(ConversationMode::ChatOnly));
    }

    #[test]
    fn agent_default_rebind_preserves_stale_history_until_separate_explicit_choice(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        write(&home,CONVERSATION_CONFIG);
        save(&home,review_agent_mode(&home,true).unwrap()).unwrap();
        save(&home,review_history_mode(&home,true).unwrap()).unwrap();
        let mut stale:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        stale["native_reviewed_history"]["model"]="stale-other-model".into();
        write(&home,serde_yaml::to_string(&stale).unwrap().as_bytes());
        assert!(stale_history_preference(&home));
        save(&home,review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap()).unwrap();
        let actual:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(actual["native_reviewed_history"],stale["native_reviewed_history"]);
        assert!(stale_history_preference(&home));
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::AgentDefault));
        save(&home,review_history_mode(&home,false).unwrap()).unwrap();
        assert!(!stale_history_preference(&home));
        assert_eq!(history_mode_status(&home),Some(false));
    }

    #[test]
    fn conversation_default_refuses_ineligible_route_and_stale_exact_settings(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        for bad in [
            "model: 'local:m'\nllm_providers: {local: {base_url: 'http://127.0.0.1:11434/v1', api_key: 'SYNTHETIC'}}\n",
            "model: 'local:m'\nllm_providers: {local: {base_url: 'https://example.invalid/v1'}}\n",
            "model: 'local:m'\nllm_providers: {local: {base_url: 'http://127.0.0.1:11434/v1'}}\nstreaming: {enabled: true}\n",
        ]{
            write(&home,bad.as_bytes());
            assert!(review_conversation_default(&home,ConversationChoice::AgentDefault).is_err());
            assert!(review_conversation_default(&home,ConversationChoice::ChatOnly).is_err());
            assert_eq!(std::fs::read(&path).unwrap(),bad.as_bytes());
            assert_eq!(conversation_mode_status(&home),Some(ConversationMode::LegacyChatOnly));
        }
        write(&home,CONVERSATION_CONFIG);
        let stale=review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap();
        let replacement=home.join("replacement.yaml");
        crate::private_file::write_private_file(&replacement,CONVERSATION_CONFIG).unwrap();
        std::fs::rename(&replacement,&path).unwrap();
        assert!(matches!(save(&home,stale),Err(SetupError::Changed)));
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::LegacyChatOnly));
        let mut expired=review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap();
        expired.expires=Instant::now();assert!(matches!(save(&home,expired),Err(SetupError::Expired)));
        assert_eq!(std::fs::read(&path).unwrap(),CONVERSATION_CONFIG);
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
    fn stale_explicit_history_can_only_be_cleared_by_current_owner_review(){
        let temp=private();let home=temp.path().canonicalize().unwrap();let path=home.join("config.yaml");
        write(&home,CONVERSATION_CONFIG);
        save(&home,review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap()).unwrap();
        assert_eq!(history_mode_status(&home),Some(false));
        assert!(!stale_history_preference(&home));
        assert!(matches!(review_history_mode(&home,false),Err(SetupError::Changed)));
        save(&home,review_history_mode(&home,true).unwrap()).unwrap();
        let mut stale:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        stale["native_reviewed_history"]["model"]="stale".into();
        let bytes=serde_yaml::to_string(&stale).unwrap().into_bytes();write(&home,&bytes);
        assert_eq!(history_mode_status(&home),Some(false));
        assert!(stale_history_preference(&home));
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::AgentDefault));
        let first=review_history_mode(&home,false).unwrap();
        let replay=review_history_mode(&home,false).unwrap();
        assert_eq!(first.history_enabled(),Some(false));
        assert_eq!(first.route(),"nero-local:qwen3.5:0.8b");
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        let saved=save(&home,first).unwrap();assert!(saved.still_current(&home));
        assert!(matches!(save(&home,replay),Err(SetupError::Changed)));
        let mut expected=stale;expected.as_mapping_mut().unwrap().remove(&serde_yaml::Value::String("native_reviewed_history".into()));
        let actual:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(actual,expected,"only stale explicit history removed");
        assert_eq!(history_mode_status(&home),Some(false));assert!(!stale_history_preference(&home));
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::AgentDefault));
        assert!(matches!(review_history_mode(&home,false),Err(SetupError::Changed)));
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

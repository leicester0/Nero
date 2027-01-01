//! Held selected-profile context policy metadata and exact private config CAS.
//! Native host must independently own the opaque reviewed source assembly and
//! approval. No handler, model, HTTP, tool, provider or history grant here.
use serde::{Deserialize,Serialize,Deserializer};
use std::fmt;

/// Existing v1 remains byte-compatible aggregate-only. V2 is held until
/// explicit native host/UI adoption of a separately reviewed skill schema.
/// A recognized metadata mode is not itself a runtime grant.
#[derive(Clone,Copy,PartialEq,Eq,Debug)]
pub enum ProfileContextMode{AggregateOnly,CandidateSkillView}
impl ProfileContextMode{
    fn version(self)->u16{match self{Self::AggregateOnly=>1,Self::CandidateSkillView=>2}}
    fn from_version(version:u16)->Option<Self>{match version{1=>Some(Self::AggregateOnly),2=>Some(Self::CandidateSkillView),_=>None}}
}
#[derive(Clone,PartialEq,Eq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedProfileContextPreference{
    version:u16,
    profile_binding:String,
    route:String,model:String,endpoint:String,
    source_binding:[u8;32],
    settings_binding:[u8;32],
}
impl fmt::Debug for ReviewedProfileContextPreference{
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{
        f.debug_struct("ReviewedProfileContextPreference").field("version",&self.version).finish_non_exhaustive()
    }
}
// Preserve malformed present metadata in the raw YAML. Its typed projection
// is unavailable, never an admission to genuinely absent policy.
pub(crate) fn deserialize_preference<'de,D:Deserializer<'de>>(d:D)->Result<Option<ReviewedProfileContextPreference>,D::Error>{
    let value=serde_yaml::Value::deserialize(d)?;
    Ok(serde_yaml::from_value::<ReviewedProfileContextPreference>(value).ok())
}
#[derive(Clone,Copy,PartialEq,Eq,Debug)]
pub enum ProfileContextPolicyStatus{Absent,EnabledCheckSources,ReviewRequired}
#[derive(Clone,Copy,PartialEq,Eq,Debug)]
pub enum PolicySaveOutcome{Saved,Refused,PublicationUncertain}

#[cfg(unix)]
mod unix{
    use super::*;
    use crate::{GatewayConfig,config::ConversationChoice,private_file::{
        read_reviewed_profile_config,update_reviewed_profile_config_guarded,ProfileConfigRevision,
    },reviewed_local::{reviewed_local_destination,ReviewedLocalDestination}};
    use sha2::{Digest,Sha256};
    use std::{collections::BTreeMap,io,path::{Path,PathBuf},time::{Duration,Instant},cell::Cell};
    const KEY:&str="native_reviewed_profile_context";
    fn refusal()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"Selected profile context policy unavailable or changed.")}
    struct Selected{
        raw:Vec<u8>,value:serde_yaml::Value,config:GatewayConfig,revision:ProfileConfigRevision,
    }
    fn selected(home:&Path)->io::Result<Selected>{
        let(raw,revision)=read_reviewed_profile_config(home)?;
        let raw=raw.ok_or_else(refusal)?;
        let value:serde_yaml::Value=serde_yaml::from_slice(&raw).map_err(|_|refusal())?;
        value.as_mapping().ok_or_else(refusal)?;
        let config:GatewayConfig=serde_yaml::from_slice(&raw).map_err(|_|refusal())?;
        crate::validate_config(&config).map_err(|_|refusal())?;
        if !read_reviewed_profile_config(home).is_ok_and(|(again,r)|again.as_deref()==Some(raw.as_slice())&&r==revision){return Err(refusal());}
        Ok(Selected{raw,value,config,revision})
    }
    fn key()->serde_yaml::Value{serde_yaml::Value::String(KEY.into())}
    fn destination(selected:&Selected,home:&Path)->Option<ReviewedLocalDestination>{
        let d=reviewed_local_destination(&selected.config)?;
        let p=selected.config.native_conversation_default.as_ref()?;
        if p.choice!=ConversationChoice::AgentDefault||p.profile_binding!=selected.revision.conversation_binding(home)
            ||p.route!=d.route||p.model!=d.model||p.endpoint!=d.base{return None;}
        Some(d)
    }
    // Deliberately exclude unrelated credentials and the policy field's own
    // bytes/inode; actual host independently binds live full config each turn.
    fn settings_binding(c:&GatewayConfig)->Option<[u8;32]>{
        if !c.skills.policy_available{return None;}
        let platform:BTreeMap<_,_>=c.skills.platform_disabled.iter().collect();
        let tools:BTreeMap<_,_>=c.approval.tools.iter().collect();
        let evidence=serde_json::to_vec(&(&c.personality,&c.skills.enabled,&c.skills.disabled,platform,
            c.approval.enabled,c.approval.require_approval,&c.approval.dangerous_commands,&c.approval.whitelist_commands,tools,
            c.system_prompt.is_some())).ok()?;
        let mut hash=Sha256::new();hash.update(b"nero-profile-context-settings-v1\0");hash.update(evidence);Some(hash.finalize().into())
    }
    fn status(home:&Path,s:&Selected)->ProfileContextPolicyStatus{
        if !s.value.as_mapping().is_some_and(|m|m.contains_key(&key())){return ProfileContextPolicyStatus::Absent;}
        let Some(p)=s.config.native_reviewed_profile_context.as_ref()else{return ProfileContextPolicyStatus::ReviewRequired;};
        let Some(d)=destination(s,home)else{return ProfileContextPolicyStatus::ReviewRequired;};
        if ProfileContextMode::from_version(p.version).is_none()||p.profile_binding!=s.revision.conversation_binding(home)
            ||p.route!=d.route||p.model!=d.model||p.endpoint!=d.base||Some(p.settings_binding)!=settings_binding(&s.config){
            return ProfileContextPolicyStatus::ReviewRequired;
        }
        ProfileContextPolicyStatus::EnabledCheckSources
    }
    pub fn profile_context_policy_status(home:&Path)->Option<ProfileContextPolicyStatus>{
        let s=selected(home).ok()?;Some(status(home,&s))
    }
    /// Host-only check after actual frozen source capture at explicit Send.
    /// This digest is generated by trusted combined source/skill/prompt
    /// evidence in nero-agent, never accepted from a model or UI form.
    pub fn profile_context_policy_matches(home:&Path,config_hash:[u8;32],source_binding:[u8;32])->bool{
        profile_context_policy_matches_mode(home,config_hash,source_binding,ProfileContextMode::AggregateOnly)
    }
    /// Recognized structural metadata only. Sources still need exact capture
    /// and mode-sensitive matching before any reviewed turn.
    pub fn profile_context_policy_mode(home:&Path)->Option<ProfileContextMode>{
        let s=selected(home).ok()?;
        if status(home,&s)!=ProfileContextPolicyStatus::EnabledCheckSources{return None;}
        ProfileContextMode::from_version(s.config.native_reviewed_profile_context.as_ref()?.version)
    }
    /// Legacy explicit ad-hoc profile review may use actual absence or
    /// a current structurally valid v1 record, never a present invalid or
    /// v2 policy. Bind the same captured full config bytes, not an unrelated
    /// metadata read. This alone grants neither data nor provider access.
    pub fn profile_context_allows_aggregate_review(home:&Path,config_hash:[u8;32])->bool{
        selected(home).is_ok_and(|s|<[u8;32]>::from(Sha256::digest(&s.raw))==config_hash
            &&match status(home,&s){
                ProfileContextPolicyStatus::Absent=>true,
                ProfileContextPolicyStatus::EnabledCheckSources=>s.config.native_reviewed_profile_context.as_ref()
                    .is_some_and(|p|p.version==ProfileContextMode::AggregateOnly.version()),
                ProfileContextPolicyStatus::ReviewRequired=>false,
            })
    }
    pub fn profile_context_policy_matches_mode(home:&Path,config_hash:[u8;32],source_binding:[u8;32],mode:ProfileContextMode)->bool{
        selected(home).is_ok_and(|s|status(home,&s)==ProfileContextPolicyStatus::EnabledCheckSources
            &&<[u8;32]>::from(Sha256::digest(&s.raw))==config_hash
            &&s.config.native_reviewed_profile_context.as_ref().is_some_and(|p|p.version==mode.version()&&p.source_binding==source_binding))
    }
    /// Narrow config storage step. Held by the opaque nero-agent review,
    /// which owns actual source proof and independent explicit owner choice.
    /// This low-level API is trusted host-only, not an owner/model form parser.
    pub struct ProfileContextStorageReview{
        home:PathBuf,revision:ProfileConfigRevision,config_hash:[u8;32],policy:Option<ReviewedProfileContextPreference>,
        route:String,destination:String,expires:Instant,
    }
    impl ProfileContextStorageReview{
        pub fn enable(home:&Path,config_hash:[u8;32],source_binding:[u8;32])->io::Result<Self>{
            Self::enable_inner(home,config_hash,source_binding,ProfileContextMode::AggregateOnly,true)
        }
        /// Held trusted review storage. Callers must independently capture
        /// the exact mode-specific prompt/source evidence and owner decision.
        pub fn enable_mode(home:&Path,config_hash:[u8;32],source_binding:[u8;32],mode:ProfileContextMode)->io::Result<Self>{
            Self::enable_inner(home,config_hash,source_binding,mode,false)
        }
        fn enable_inner(home:&Path,config_hash:[u8;32],source_binding:[u8;32],mode:ProfileContextMode,legacy:bool)->io::Result<Self>{
            let s=selected(home)?;
            if <[u8;32]>::from(Sha256::digest(&s.raw))!=config_hash{return Err(refusal());}
            // Old Settings label cannot silently downgrade a v2 policy;
            // future explicit version-aware review may choose v1 or clear.
            if legacy&&s.value.as_mapping().and_then(|m|m.get(&key()))
                .and_then(|v|v.as_mapping()).and_then(|m|m.get(serde_yaml::Value::String("version".into())))
                .and_then(|v|v.as_u64())==Some(2){return Err(refusal());}
            let d=destination(&s,home).ok_or_else(refusal)?;
            let policy=ReviewedProfileContextPreference{version:mode.version(),profile_binding:s.revision.conversation_binding(home),
                route:d.route.clone(),model:d.model.clone(),endpoint:d.base.clone(),source_binding,
                settings_binding:settings_binding(&s.config).ok_or_else(refusal)?};
            Self::finish(home,s,Some(policy),d)
        }
        pub fn clear(home:&Path)->io::Result<Self>{
            let s=selected(home)?;
            let d=destination(&s,home).ok_or_else(refusal)?;
            if !s.value.as_mapping().ok_or_else(refusal)?.contains_key(&key()){return Err(refusal());}
            Self::finish(home,s,None,d)
        }
        fn output(raw:&[u8],policy:Option<&ReviewedProfileContextPreference>)->io::Result<Vec<u8>>{
            let mut value:serde_yaml::Value=serde_yaml::from_slice(raw).map_err(|_|refusal())?;
            let map=value.as_mapping_mut().ok_or_else(refusal)?;
            match policy{
                Some(policy)=>{map.insert(key(),serde_yaml::to_value(policy).map_err(|_|refusal())?);},
                None=>{map.remove(&key());},
            }
            let output=serde_yaml::to_string(&value).map_err(|_|refusal())?.into_bytes();
            if output.len()>2*1024*1024{return Err(refusal());}
            let decoded:GatewayConfig=serde_yaml::from_slice(&output).map_err(|_|refusal())?;
            crate::validate_config(&decoded).map_err(|_|refusal())?;
            if decoded.native_reviewed_profile_context.as_ref()!=policy{return Err(refusal());}
            Ok(output)
        }
        fn finish(home:&Path,s:Selected,policy:Option<ReviewedProfileContextPreference>,d:ReviewedLocalDestination)->io::Result<Self>{
            Self::output(&s.raw,policy.as_ref())?;
            Ok(Self{home:home.to_owned(),revision:s.revision,config_hash:Sha256::digest(&s.raw).into(),policy,
                route:d.route,destination:d.base,expires:Instant::now()+Duration::from_secs(120)})
        }
        pub fn route(&self)->&str{&self.route}
        pub fn destination(&self)->&str{&self.destination}
        pub fn still_current(&self)->bool{
            self.expires>Instant::now()&&read_reviewed_profile_config(&self.home).is_ok_and(|(raw,r)|{
                raw.as_ref().is_some_and(|bytes|<[u8;32]>::from(Sha256::digest(bytes))==self.config_hash)&&r==self.revision
            })
        }
        /// Caller separately validates exact owner scope and frozen data.
        /// Recheck after temp fsync, exact config CAS and immediately before
        /// publication; uncertainty is never translated to successful save.
        pub fn save(self,owner_current:impl Fn()->bool)->PolicySaveOutcome{
            self.save_with_clock(owner_current,Instant::now)
        }
        fn save_with_clock(self,owner_current:impl Fn()->bool,now:impl Fn()->Instant)->PolicySaveOutcome{
            // The trusted source/scope callback can itself take time. Check
            // again AFTER it returns, including the final prepublication
            // guard after temp fsync and exact config CAS.
            let permission=||self.expires>now()
                &&std::panic::catch_unwind(std::panic::AssertUnwindSafe(&owner_current)).unwrap_or(false)
                &&self.expires>now();
            if !self.still_current()||!permission(){return PolicySaveOutcome::Refused;}
            let published=Cell::new(false);
            let result=update_reviewed_profile_config_guarded(&self.home,&self.revision,|current|{
                let current=current.ok_or_else(refusal)?;
                if <[u8;32]>::from(Sha256::digest(&current))!=self.config_hash||!permission(){return Err(refusal());}
                Ok((Some(Self::output(&current,self.policy.as_ref())?),()))
            },&permission,&|_,_|published.set(true));
            match result{
                Ok(()) if published.get()=>PolicySaveOutcome::Saved,
                Err(_) if published.get()=>PolicySaveOutcome::PublicationUncertain,
                _=>PolicySaveOutcome::Refused,
            }
        }
    }
    #[cfg(test)]
    mod tests{
        use super::*;
        use std::os::unix::fs::PermissionsExt;
        #[test]
        fn held_profile_policy_expiry_and_generic_dispatch_invalid_metadata_refuse(){
            let tmp=tempfile::tempdir().unwrap();let home=tmp.path().canonicalize().unwrap();
            std::fs::set_permissions(&home,std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut config=GatewayConfig::default();config.native_reviewed_agent=true;
            config.model=Some("local:fixture-model".into());
            config.llm_providers.insert("local".into(),crate::LlmProviderConfig{base_url:Some("http://127.0.0.1:8912/v1".into()),..Default::default()});
            let config_path=home.join("config.yaml");
            crate::private_file::write_private_file(&config_path,serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
            crate::local_model_setup::save(&home,crate::local_model_setup::review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap()).unwrap();
            let original=std::fs::read(&config_path).unwrap();
            let mut review=ProfileContextStorageReview::enable(&home,Sha256::digest(&original).into(),[1;32]).unwrap();
            review.expires=Instant::now();
            assert_eq!(review.save(||panic!("expired")),PolicySaveOutcome::Refused);
            assert_eq!(std::fs::read(&config_path).unwrap(),original);
            // Deterministically cross the exact TTL inside the final owner
            // callback, not before it; no wall-clock sleep or flaky timing.
            let review=ProfileContextStorageReview::enable(&home,Sha256::digest(&original).into(),[1;32]).unwrap();
            let deadline=review.expires;
            let clock=Cell::new(deadline-Duration::from_secs(1));
            let calls=Cell::new(0);
            let result=review.save_with_clock(||{
                calls.set(calls.get()+1);
                if calls.get()==3{clock.set(deadline);}
                true
            },||clock.get());
            assert_eq!(calls.get(),3);assert_eq!(result,PolicySaveOutcome::Refused);
            assert_eq!(std::fs::read(&config_path).unwrap(),original);
            let legacy=GatewayConfig::default();
            crate::private_file::write_private_file(&config_path,serde_yaml::to_string(&legacy).unwrap().as_bytes()).unwrap();
            assert!(crate::local_model_setup::legacy_generic_dispatch_allowed(&home,&legacy));
            crate::private_file::write_private_file(&config_path,b"native_reviewed_profile_context: null\n").unwrap();
            assert_eq!(profile_context_policy_status(&home),Some(ProfileContextPolicyStatus::ReviewRequired));
            assert!(!crate::local_model_setup::legacy_generic_dispatch_allowed(&home,&legacy));
        }
    }

}
#[cfg(unix)]
pub use unix::{profile_context_policy_status,profile_context_policy_matches,profile_context_policy_mode,profile_context_policy_matches_mode,profile_context_allows_aggregate_review,ProfileContextStorageReview};
#[cfg(not(unix))]
pub fn profile_context_policy_status(_:&std::path::Path)->Option<ProfileContextPolicyStatus>{None}

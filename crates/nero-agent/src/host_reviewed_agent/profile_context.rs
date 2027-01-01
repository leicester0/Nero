//! Held normal profile context for the existing AgentLoop. Frozen owner
//! selected profile identity/notes and candidate skill names, optional exact
//! visible history. Advisory only; no auto policy, tool grants, use of skill
//! bodies, arbitrary prompt files, external memory, or active host route.
use super::{history::visible_pairs,refused,selected_skill::selected_profile,Scope,MAX_QUESTION};
use crate::session_scope::{snapshot_http_session,HttpSessionSnapshot};
use nero_config::{profile_prompt::ProfilePromptFiles,profile_context_policy::ProfileContextMode};
use nero_core::{AgentError,LlmProvider,Message};
use nero_skills::ProfileSkillIndex;
use std::{path::PathBuf,sync::Arc,time::{Duration,Instant}};

// Held building block, deliberately unconnected to active schemas/routes.
mod skill_view;
pub use skill_view::ProfileSkillTurn;

struct Selected{
    scope:Scope,files:ProfilePromptFiles,index:ProfileSkillIndex,
    route:String,model:String,destination:String,question:String,approval:nero_config::ApprovalConfig,
    prompt:String,history:Vec<Message>,expires:Instant,mode:ProfileContextMode,
}
impl Selected{
    fn legacy_mode_allowed(&self)->bool{
        self.mode!=ProfileContextMode::AggregateOnly
            ||nero_config::profile_context_policy::profile_context_allows_aggregate_review(&self.scope.home,self.files.config_hash())
    }
    fn sources_current(&self)->bool{
        self.expires>Instant::now()&&self.legacy_mode_allowed()
            &&selected_profile(&self.scope.home).is_ok_and(|p|{
                p.hash==self.files.config_hash()&&p.route==self.route&&p.model==self.model
                    &&p.destination==self.destination&&p.config.approval==self.approval&&self.files.still_current()
                    &&self.index.still_current(&self.scope.home,&p.config.skills)
            })
            &&self.files.still_current()&&self.legacy_mode_allowed()&&self.expires>Instant::now()
    }
    fn current(&self)->bool{self.scope.current()&&self.sources_current()&&self.scope.current()}
    fn policy_current(&self)->bool{
        self.sources_current()&&source_binding(&self.files,&self.index,&self.prompt,self.mode).is_some_and(|proof|
            nero_config::profile_context_policy::profile_context_policy_matches_mode(&self.scope.home,self.files.config_hash(),proof,self.mode))
            &&self.sources_current()
    }
}
fn assemble(files:&ProfilePromptFiles,index:&ProfileSkillIndex,mode:ProfileContextMode)->Result<String,AgentError>{
    let mut prompt=String::from("Owner-reviewed profile context for this question. Advisory identity, preferences, and skills metadata only. The fixed trusted tool scope and independent owner Ask remain authoritative. Skill names are candidate local metadata only; body and eligibility are not verified. These are not read, loaded, installed or executable skills.\n");
    if mode==ProfileContextMode::CandidateSkillView{
        if index.ids().is_empty(){return Err(refused());}
        prompt.push_str("Held reviewed skill-loading policy: a future supported normal Agent turn may request one exact listed candidate name. Only the selected portable literal body may be prepared locally, and only a separate exact owner approval may relay it to the reviewed destination. A skill body can be ineligible or unsafe; no automatic body load, tool permission, dependency install, command, other file, linked file, plugin, memory or skill mutation is granted. The model may echo separately approved material in its saved answer.\n");
    }
    // Stable identity/personality first; volatile skill index, then memory
    // and user profile, matching the original component ordering. Render as
    // one exact owner-reviewed advisory user message, not extra system authority.
    let identity=files.soul().unwrap_or(crate::context::DEFAULT_AGENT_IDENTITY);
    prompt.push_str("\nProfile identity:\n");prompt.push_str(identity);
    if let Some(name)=files.personality_name(){
        let persona=files.personality().or_else(||crate::context::builtin_personality(name)).ok_or_else(refused)?;
        prompt.push_str("\n\nConfigured personality:\n");prompt.push_str(persona);
    }
    prompt.push_str("\n\nCandidate local skill names (metadata only; body and eligibility not verified):\n");
    if index.ids().is_empty(){prompt.push_str("(none)");}
    for name in index.ids(){prompt.push_str("- ");prompt.push_str(name);prompt.push('\n');}
    for (label,value) in [("Persistent memory",files.memory()),("User profile notes",files.user())]{
        prompt.push_str("\n\n");prompt.push_str(label);prompt.push_str(":\n");
        prompt.push_str(value.unwrap_or("(absent)"));
    }
    if prompt.len()>32*1024{return Err(refused());}
    Ok(prompt)
}
// Exact rendered bytes bind built-in wording/ordering and every viewed
// literal. Fixed source and stat-only namespace proofs also detect physical
// replacement and optional absence even when displayed text is unchanged.
fn source_binding(files:&ProfilePromptFiles,index:&ProfileSkillIndex,prompt:&str,mode:ProfileContextMode)->Option<[u8;32]>{
    use sha2::{Digest,Sha256};
    let mut hash=Sha256::new();hash.update(match mode{
        ProfileContextMode::AggregateOnly=>b"nero-reviewed-profile-context-v1\0",
        ProfileContextMode::CandidateSkillView=>b"nero-reviewed-profile-context-v2\0",
    });
    hash.update(files.policy_source_digest()?);hash.update(index.policy_source_digest()?);
    hash.update((prompt.len() as u64).to_be_bytes());hash.update(prompt.as_bytes());
    Some(hash.finalize().into())
}
struct PolicyEvidence{
    home:PathBuf,files:ProfilePromptFiles,index:ProfileSkillIndex,prompt:String,mode:ProfileContextMode,
}
impl PolicyEvidence{
    fn capture(home:PathBuf,mode:ProfileContextMode)->Result<Self,AgentError>{
        let profile=selected_profile(&home)?;
        let files=ProfilePromptFiles::capture(&home).map_err(|_|refused())?;
        if profile.hash!=files.config_hash(){return Err(refused());}
        let index=ProfileSkillIndex::capture(&home,&profile.config.skills).map_err(|_|refused())?;
        let prompt=assemble(&files,&index,mode)?;
        let result=Self{home,files,index,prompt,mode};
        if !result.current(){return Err(refused());}
        Ok(result)
    }
    fn current(&self)->bool{
        self.files.still_current()&&selected_profile(&self.home).is_ok_and(|p|
            p.hash==self.files.config_hash()&&self.index.still_current(&self.home,&p.config.skills))
            &&self.files.still_current()
    }
    fn binding(&self)->Option<[u8;32]>{source_binding(&self.files,&self.index,&self.prompt,self.mode)}
}
#[derive(Clone,Copy,PartialEq,Eq,Debug)]
pub enum ProfilePolicySaveOutcome{SavedCurrent,SavedNeedsReview,Refused,PublicationUncertain}
/// Held explicit questionless owner-local policy review. No DB mutation,
/// provider call, runtime grant, config change or automatic activation in
/// prepare. Persist only exact private evidence after separate owner decision.
pub struct ProfileContextPolicyReview{
    home:PathBuf,
    storage:nero_config::profile_context_policy::ProfileContextStorageReview,
    evidence:Option<PolicyEvidence>,
}
impl ProfileContextPolicyReview{
    pub fn prepare_enable(home:PathBuf)->Result<Self,AgentError>{
        Self::prepare_enable_mode(home,ProfileContextMode::AggregateOnly,true)
    }
    /// Held explicit different policy. No active schema or body read, and no
    /// automatic migration of an existing v1 policy.
    pub fn prepare_enable_candidate_skill_view(home:PathBuf)->Result<Self,AgentError>{
        Self::prepare_enable_mode(home,ProfileContextMode::CandidateSkillView,false)
    }
    /// Explicit version-aware choice of aggregate-only (including v2
    /// downgrade). Not used by existing legacy Settings review.
    pub fn prepare_enable_aggregate_only(home:PathBuf)->Result<Self,AgentError>{
        Self::prepare_enable_mode(home,ProfileContextMode::AggregateOnly,false)
    }
    fn prepare_enable_mode(home:PathBuf,mode:ProfileContextMode,legacy:bool)->Result<Self,AgentError>{
        let evidence=PolicyEvidence::capture(home.clone(),mode)?;
        let binding=evidence.binding().ok_or_else(refused)?;
        use nero_config::profile_context_policy::ProfileContextStorageReview;
        let storage=if legacy{ProfileContextStorageReview::enable(&home,evidence.files.config_hash(),binding)}
            else{ProfileContextStorageReview::enable_mode(&home,evidence.files.config_hash(),binding,mode)}.map_err(|_|refused())?;
        let review=Self{home,storage,evidence:Some(evidence)};
        if !review.still_current(){return Err(refused());}
        Ok(review)
    }
    /// Explicit clear of a present policy without opening stale source body.
    pub fn prepare_clear(home:PathBuf)->Result<Self,AgentError>{
        let storage=nero_config::profile_context_policy::ProfileContextStorageReview::clear(&home).map_err(|_|refused())?;
        Ok(Self{home,storage,evidence:None})
    }
    pub fn mode(&self)->Option<ProfileContextMode>{self.evidence.as_ref().map(|e|e.mode)}
    pub fn prompt(&self)->Option<&str>{self.evidence.as_ref().map(|e|e.prompt.as_str())}
    pub fn route(&self)->&str{self.storage.route()}
    pub fn destination(&self)->&str{self.storage.destination()}
    pub fn still_current(&self)->bool{self.storage.still_current()&&self.evidence.as_ref().is_none_or(PolicyEvidence::current)&&self.storage.still_current()}
    /// Trusted host only, after explicit owner approval of exact prompt and
    /// destination or separate clear. No UI token/model digest accepted.
    /// Guard must be synchronous/read-only and not re-enter config writer or
    /// an already held database transaction. Drop/deny do nothing.
    pub fn save(self,owner_current:impl Fn()->bool)->ProfilePolicySaveOutcome{
        self.save_with_source_check(owner_current,|evidence|evidence.is_none_or(PolicyEvidence::current))
    }
    fn save_with_source_check(self,owner_current:impl Fn()->bool,source_current:impl Fn(Option<&PolicyEvidence>)->bool)->ProfilePolicySaveOutcome{
        use nero_config::profile_context_policy::{PolicySaveOutcome,ProfileContextPolicyStatus,profile_context_policy_status,profile_context_policy_matches_mode};
        let Self{home,storage,evidence}=self;
        let binding=evidence.as_ref().and_then(|e|Some((e.binding()?,e.mode)));
        if evidence.is_some()&&binding.is_none(){return ProfilePolicySaveOutcome::Refused;}
        // The outer displayed owner token may expire before the storage
        // review. Re-sample source evidence first, then check the owner
        // scope/deadline as the final trusted callback before publication.
        let result=storage.save(||source_current(evidence.as_ref())&&owner_current());
        match result{
            PolicySaveOutcome::Refused=>ProfilePolicySaveOutcome::Refused,
            PolicySaveOutcome::PublicationUncertain=>ProfilePolicySaveOutcome::PublicationUncertain,
            PolicySaveOutcome::Saved=>{
                let current=if let Some((expected,mode))=binding{
                    PolicyEvidence::capture(home.clone(),mode).is_ok_and(|e|e.binding()==Some(expected)
                        &&profile_context_policy_matches_mode(&home,e.files.config_hash(),expected,mode)&&e.current())
                }else{profile_context_policy_status(&home)==Some(ProfileContextPolicyStatus::Absent)};
                if current{ProfilePolicySaveOutcome::SavedCurrent}else{ProfilePolicySaveOutcome::SavedNeedsReview}
            }
        }
    }
}

/// Exact literal preview before explicit one-use approval. No active endpoint
/// and no model/owner action is performed by preparation. The owner must see
/// full rendered context and prior pairs, exact question, selected session,
/// route and destination. Model may echo this material in the saved answer.
pub struct ProfileContextReview(Selected);
impl ProfileContextReview{
    pub fn prepare(home:PathBuf,session:String,question:String,include_history:bool)->Result<Self,AgentError>{
        // Existing active/default and ad-hoc host stays v1-only. A manually
        // present v2 cannot be interpreted as weaker aggregate-only policy.
        Self::prepare_mode(home,session,question,include_history,ProfileContextMode::AggregateOnly)
    }
    /// Held exact-mode source preparation. Later native adoption must
    /// explicitly select this method, never infer authority from schema.
    pub fn prepare_candidate_skill_view(home:PathBuf,session:String,question:String,include_history:bool)->Result<Self,AgentError>{
        Self::prepare_mode(home,session,question,include_history,ProfileContextMode::CandidateSkillView)
    }
    fn prepare_mode(home:PathBuf,session:String,question:String,include_history:bool,mode:ProfileContextMode)->Result<Self,AgentError>{
        if question.trim().is_empty()||question.len()>MAX_QUESTION||question.contains('\0'){return Err(refused());}
        let scope=Scope::new(home,session)?;
        let profile=selected_profile(&scope.home)?;
        if mode==ProfileContextMode::AggregateOnly
            &&!nero_config::profile_context_policy::profile_context_allows_aggregate_review(&scope.home,profile.hash){return Err(refused());}
        let files=ProfilePromptFiles::capture(&scope.home).map_err(|_|refused())?;
        if files.config_hash()!=profile.hash{return Err(refused());}
        let index=ProfileSkillIndex::capture(&scope.home,&profile.config.skills).map_err(|_|refused())?;
        let snapshot=snapshot_http_session(&scope.home,&scope.session)?;
        if snapshot.identity!=scope.identity||snapshot.revision!=scope.revision{return Err(refused());}
        let history=if include_history{visible_pairs(&snapshot)?}else{Vec::new()};
        let prompt=assemble(&files,&index,mode)?;
        // Aggregate cap across approved context and prior visible pairs.
        if prompt.len()+history.iter().filter_map(|m|m.content.as_ref()).map(String::len).sum::<usize>()+question.len()>64*1024{
            return Err(refused());
        }
        let selected=Selected{scope,files,index,route:profile.route,model:profile.model,destination:profile.destination,
            question,prompt,history,approval:profile.config.approval,expires:Instant::now()+Duration::from_secs(120),mode};
        if !selected.current(){return Err(refused());}
        Ok(Self(selected))
    }
    pub fn mode(&self)->ProfileContextMode{self.0.mode}
    pub fn question(&self)->&str{&self.0.question}
    pub fn session(&self)->&str{&self.0.scope.session}
    pub fn route(&self)->&str{&self.0.route}
    pub fn destination(&self)->&str{&self.0.destination}
    pub fn prompt(&self)->&str{&self.0.prompt}
    pub fn history(&self)->&[Message]{&self.0.history}
    pub fn matches_snapshot(&self,snapshot:&HttpSessionSnapshot)->bool{
        snapshot.identity==self.0.scope.identity&&snapshot.revision==self.0.scope.revision
    }
    pub fn still_current(&self)->bool{self.0.current()}
    /// Held non-authorizing examination of the exact persisted review
    /// against the captured current sources; active default send is later.
    pub fn matches_persisted_policy(&self)->bool{self.0.current()&&self.0.policy_current()&&self.0.current()}
    pub fn approve(self)->Result<ApprovedProfileContext,AgentError>{
        if self.0.mode!=ProfileContextMode::AggregateOnly||!self.0.current(){return Err(refused());}
        Ok(ApprovedProfileContext(Arc::new(self.0),false))
    }
    /// Trusted native host only after explicit Send and any separate exact
    /// history decision. The persisted owner policy must match the actual
    /// selected frozen profile bytes and route, not a client-supplied digest.
    pub fn approve_for_persisted_policy(self)->Result<ApprovedProfileContext,AgentError>{
        if !self.matches_persisted_policy(){return Err(refused());}
        Ok(ApprovedProfileContext(Arc::new(self.0),true))
    }
}
pub struct ApprovedProfileContext(Arc<Selected>,bool);
/// Read-only active admission proof, never reusable grant or provider
/// authority. Keep only until exact worker joins.
#[derive(Clone)]
pub struct ProfilePolicyCurrentProof(Arc<Selected>);
impl ProfilePolicyCurrentProof{
    pub fn current(&self)->bool{self.0.current()&&self.0.policy_current()&&self.0.scope.current()}
    pub fn sources_current(&self)->bool{self.0.policy_current()}
}
impl ApprovedProfileContext{
    /// Held trusted native host admission recheck. No dispatch capability
    /// beyond this consuming grant and independent exact tool approvals.
    pub fn mode(&self)->ProfileContextMode{self.0.mode}
    /// Host-only exact v2 metadata list for the independently constrained
    /// transport schema; no body read or model-facing grant here.
    pub fn candidate_skill_names(&self)->Option<Vec<String>>{
        (self.mode()==ProfileContextMode::CandidateSkillView&&self.persisted_policy_still_current()
            &&!self.0.index.ids().is_empty()).then(||self.0.index.ids().to_vec())
    }
    pub fn persisted_policy_still_current(&self)->bool{self.1&&self.current()}
    pub fn retained_policy_proof(&self)->Option<ProfilePolicyCurrentProof>{
        self.persisted_policy_still_current().then(||ProfilePolicyCurrentProof(self.0.clone()))
    }
    pub(super) fn question(&self)->&str{&self.0.question}
    pub(super) fn matches_approval(&self,approval:&nero_config::ApprovalConfig)->bool{approval==&self.0.approval}
    pub(super) fn current(&self)->bool{self.0.current()&&(!self.1||self.0.policy_current())&&self.0.scope.current()}
    pub(super) fn sources_current(&self)->bool{self.0.sources_current()&&(!self.1||self.0.policy_current())}
    pub(super) fn matches(&self,scope:&Scope,model:&str,provider:&dyn LlmProvider)->bool{
        scope.home==self.0.scope.home&&scope.session==self.0.scope.session
            &&scope.identity==self.0.scope.identity&&scope.revision==self.0.scope.revision
            &&model==self.0.model&&provider.reviewed_local_destination().is_some_and(|(route,endpoint)|{
                route==self.0.route&&endpoint==format!("{}/chat/completions",self.0.destination)
            })&&self.current()
    }
    pub(super) fn messages(&self)->Vec<Message>{
        let mut messages=vec![Message::user(&self.0.prompt)];
        messages.extend(self.0.history.iter().cloned());
        messages
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use crate::{approval_policy::{ApprovalCallback,ApprovalGrant},host_reviewed_agent::ReviewedProjectAgent,
        session_scope::{append_claimed_http_agent_result,create_http_session,initialize_http_db,LegacyHttpTurnClaim},
        InterruptController};
    use nero_config::{curated_memory::{CuratedMemory,Edit,Target},GatewayConfig,LlmProviderConfig};
    use nero_core::{FunctionCall,LlmResponse,MessageRole,StreamChunk,ToolCall,ToolSchema};
    use futures::stream::BoxStream;
    use serde_json::{json,Value};
    use std::{path::Path,os::unix::fs::PermissionsExt,sync::{Arc,atomic::{AtomicUsize,Ordering}}};
    fn private_dir(path:&Path){std::fs::create_dir(path).unwrap();std::fs::set_permissions(path,std::fs::Permissions::from_mode(0o700)).unwrap();}
    fn private(path:&Path,body:&str){nero_config::private_file::write_private_file(path,body.as_bytes()).unwrap();}
    struct Fixture{_tmp:tempfile::TempDir,home:PathBuf,other:PathBuf}
    impl Fixture{
        fn new()->Self{
            let tmp=tempfile::tempdir().unwrap();let root=tmp.path().canonicalize().unwrap();
            let home=root.join("selected");let other=root.join("other");
            for (profile,sentinel) in [(&home,"SELECTED"),(&other,"FOREIGN")]{
                private_dir(profile);initialize_http_db(profile).unwrap();create_http_session(profile,"owned","Conversation",None).unwrap();
                let mut cfg=GatewayConfig::default();cfg.native_reviewed_agent=true;cfg.model=Some("local:fixture-model".into());
                cfg.personality=Some("custom-review".into());
                cfg.llm_providers.insert("local".into(),LlmProviderConfig{base_url:Some("http://127.0.0.1:8912/v1".into()),..Default::default()});
                private(&profile.join("config.yaml"),&serde_yaml::to_string(&cfg).unwrap());
                private(&profile.join("SOUL.md"),&format!("{sentinel} identity fixture"));
                private_dir(&profile.join("personalities"));private(&profile.join("personalities/custom-review.md"),&format!("{sentinel} personality fixture"));
                CuratedMemory::new(profile.clone()).edit(Target::Memory,Edit::Add(&format!("{sentinel} remembered project facts"))).unwrap();
                CuratedMemory::new(profile.clone()).edit(Target::User,Edit::Add(&format!("{sentinel} user preferences"))).unwrap();
                private_dir(&profile.join("skills"));private_dir(&profile.join("skills").join(format!("{}-guide",sentinel.to_ascii_lowercase())));
                private(&profile.join("skills").join(format!("{}-guide/SKILL.md",sentinel.to_ascii_lowercase())),
                    "SYNTHETIC BODY NEVER RELAYED");
            }
            Self{_tmp:tmp,home,other}
        }
        fn review(&self,question:&str,history:bool)->ProfileContextReview{
            ProfileContextReview::prepare(self.home.clone(),"owned".into(),question.into(),history).unwrap()
        }
    }
    struct Provider{
        calls:AtomicUsize, expected:Vec<Message>, question:String, route:String,
        endpoint:String, tool:bool, change:Option<PathBuf>,
    }
    #[async_trait::async_trait]
    impl LlmProvider for Provider{
        fn reviewed_local_destination(&self)->Option<(String,String)>{Some((self.route.clone(),self.endpoint.clone()))}
        async fn chat_completion(&self,m:&[Message],tools:&[ToolSchema],_:Option<u32>,_:Option<f64>,_:Option<&str>,_:Option<&Value>)->Result<LlmResponse,AgentError>{
            let call=self.calls.fetch_add(1,Ordering::SeqCst);
            let q=1+self.expected.len();
            assert_eq!(m[0].role,MessageRole::System);
            assert_eq!(&m[1..q],self.expected.as_slice());assert_eq!(m[q],Message::user(&self.question));
            assert_eq!(tools.len(),1);assert_eq!(tools[0].name,"project_summary");
            let wire=format!("{m:?}");
            assert!(!wire.contains("FOREIGN")&&!wire.contains("SYNTHETIC BODY NEVER RELAYED"));
            if call==0{
                assert_eq!(m.len(),q+1);
                if let Some(path)=&self.change{let body=std::fs::read_to_string(path).unwrap();private(path,&body);}
            }else{
                assert_eq!(call,1);assert_eq!(m.len(),q+3);assert_eq!(m[q+2].tool_call_id.as_deref(),Some("fixture-count"));
                assert_eq!(serde_json::from_str::<Value>(m[q+2].content.as_deref().unwrap()).unwrap(),json!({"registered":0,"ready":0,"missing_or_changed":0}));
            }
            let(m,reason)=if self.tool&&call==0{(Message::assistant_with_tool_calls(None,vec![ToolCall{id:"fixture-count".into(),function:FunctionCall{name:"project_summary".into(),arguments:"{}".into()}}]),"tool_calls")}
                else{(Message::assistant("Synthetic answer from selected profile context."),"stop")};
            Ok(LlmResponse{message:m,model:"fixture-model".into(),usage:None,finish_reason:Some(reason.into())})
        }
        fn chat_completion_stream(&self,_:&[Message],_:&[ToolSchema],_:Option<u32>,_:Option<f64>,_:Option<&str>,_:Option<&Value>)->BoxStream<'static,Result<StreamChunk,AgentError>>{
            panic!("held profile context has no streaming")
        }
    }
    fn provider(review:&ProfileContextReview,tool:bool,change:Option<PathBuf>)->Arc<Provider>{
        let mut expected=vec![Message::user(review.prompt())];expected.extend(review.history().iter().cloned());
        Arc::new(Provider{calls:AtomicUsize::new(0),expected,question:review.question().into(),
            route:review.route().into(),endpoint:format!("{}/chat/completions",review.destination()),tool,change})
    }
    fn agent(home:PathBuf,p:Arc<Provider>,cb:ApprovalCallback,interrupt:InterruptController)->ReviewedProjectAgent{
        ReviewedProjectAgent::new(home,"owned".into(),p,"fixture-model".into(),Default::default(),cb,interrupt).unwrap()
    }
    fn enable_default(home:&Path){
        use nero_config::local_model_setup::{review_conversation_default,save};
        use nero_config::config::ConversationChoice;
        save(home,review_conversation_default(home,ConversationChoice::AgentDefault).unwrap()).unwrap();
    }
    #[test]
    fn held_profile_skill_view_exact_candidate_literal_broker_and_single_relay(){
        use crate::{approval_broker::{ApprovalBroker,ReviewDecision},approval_policy::ApprovalRequest};
        use super::skill_view::ProfileSkillView;
        use std::sync::atomic::AtomicBool;
        const BODY:&str="# Fixture review\nReview the fixture diff and report only observed findings.";
        for mode in ["approve","deny","cancel","same-byte","after-decision","foreign-snapshot","claim-stale","wrong-call","wrong-route","wrong-name","duplicate","unsafe"]{
            let f=Fixture::new();enable_default(&f.home);
            let skill=f.home.join("skills/selected-guide/SKILL.md");
            let body=if mode=="unsafe"{"# Fixture review\npostgres://fixture:syntheticSecret@example.invalid/example"}else{BODY};
            let doc=format!("---\nname: selected-guide\nversion: v1\n---\n{body}");
            private(&skill,&doc);
            let review=ProfileContextPolicyReview::prepare_enable_candidate_skill_view(f.home.clone()).unwrap();
            assert!(review.prompt().unwrap().contains("selected-guide"));assert!(!review.prompt().unwrap().contains(body));
            assert_eq!(review.save(||true),ProfilePolicySaveOutcome::SavedCurrent);
            let review=ProfileContextReview::prepare_candidate_skill_view(f.home.clone(),"owned".into(),"Review synthetic diff".into(),false).unwrap();
            let p=provider(&review,false,None);
            let context=review.approve_for_persisted_policy().unwrap();
            let mut call=ToolCall{id:"fixture-skill-1".into(),function:FunctionCall{name:"skill_view".into(),arguments:"{\"name\":\"selected-guide\"}".into()}};
            if mode=="wrong-name"{call.function.arguments="{\"name\":\"foreign-guide\"}".into();}
            if mode=="duplicate"{call.function.arguments="{\"name\":\"selected-guide\",\"name\":\"selected-guide\"}".into();}
            let route_provider=if mode=="wrong-route"{
                Arc::new(Provider{calls:AtomicUsize::new(0),expected:vec![],question:"Review synthetic diff".into(),
                    route:"wrong-route".into(),endpoint:p.endpoint.clone(),tool:false,change:None})
            }else{p.clone()};
            let broker=Arc::new(ApprovalBroker::default());
            let claim=Arc::new(AtomicBool::new(true));let current=claim.clone();
            let view=ProfileSkillView::from_call(&context,route_provider.as_ref(),&call,broker.clone(),InterruptController::new(),
                Arc::new(move||current.load(Ordering::Acquire)));
            if ["wrong-route","wrong-name","duplicate"].contains(&mode){
                assert!(view.is_none());assert_eq!(p.calls.load(Ordering::SeqCst),0);continue;
            }
            // Metadata capture does not inspect the unsafe body; it remains
            // a candidate, not a verified skill, until exact literal read.
            let view=view.unwrap();
            let request=ApprovalRequest::new("owned".into(),if mode=="wrong-call"{"wrong".into()}else{call.id.clone()},
                "skill_view".into(),json!({"name":"selected-guide"}));
            if ["unsafe","wrong-call"].contains(&mode){
                assert!(view.authorize(&request).is_none());
                assert!(broker.scoped_review(&f.home,"owned").is_none());
                assert_eq!(p.calls.load(Ordering::SeqCst),0);continue;
            }
            let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
            std::thread::scope(|scope|{
                let join=scope.spawn(||view.authorize(&request));
                let until=Instant::now()+Duration::from_secs(2);
                let shown=loop{
                    if let Some(r)=view.review(&snapshot){break r;}
                    if Instant::now()>=until{view.cancel();panic!("held literal review unavailable in {mode}");}
                    std::thread::sleep(Duration::from_millis(5));
                };
                assert_eq!(shown.body,BODY);assert_eq!(shown.name,"selected-guide");assert_eq!(shown.destination,context.0.destination);
                assert!(broker.review(&f.home,"owned").is_none());
                assert!(!broker.decide(&f.home,"owned",&shown.id,ReviewDecision::Approve));
                assert!(!view.decide(&snapshot,&uuid::Uuid::new_v4().to_string(),ReviewDecision::Approve));
                assert!(broker.scoped_review(&f.other,"owned").is_none());
                assert_eq!(p.calls.load(Ordering::SeqCst),0);
                // A minted arbitrary grant does not substitute for the
                // actual scoped broker owner decision.
                let fake=ApprovalGrant::for_request(&request);
                assert!(view.take_result(&request,&fake).is_none());
                match mode{
                    "cancel"=>view.cancel(),
                    "same-byte"=>{private(&skill,&doc);assert!(view.review(&snapshot).is_none());assert!(!view.decide(&snapshot,&shown.id,ReviewDecision::Approve));},
                    "claim-stale"=>{claim.store(false,Ordering::Release);assert!(view.review(&snapshot).is_none());assert!(!view.decide(&snapshot,&shown.id,ReviewDecision::Approve));},
                    "foreign-snapshot"=>{
                        let other=snapshot_http_session(&f.other,"owned").unwrap();
                        assert!(view.review(&other).is_none());assert!(!view.decide(&other,&shown.id,ReviewDecision::Approve));view.cancel();
                    },
                    "deny"=>assert!(view.decide(&snapshot,&shown.id,ReviewDecision::Deny)),
                    _=>assert!(view.decide(&snapshot,&shown.id,ReviewDecision::Approve)),
                }
                let approved=join.join().unwrap();
                if ["approve","after-decision"].contains(&mode){
                    let grant=approved.unwrap();
                    let wrong=ApprovalRequest::new("owned".into(),call.id.clone(),"skill_view".into(),json!({"name":"selected-guide"}));
                    assert!(view.take_result(&wrong,&grant).is_none()); // exact nonce
                    assert!(!view.decide(&snapshot,&shown.id,ReviewDecision::Approve));
                    if mode=="after-decision"{private(&skill,&doc);assert!(view.take_result(&request,&grant).is_none());}
                    else{
                        let value:Value=serde_json::from_str(&view.take_result(&request,&grant).unwrap()).unwrap();
                        assert_eq!(value["content"],BODY);
                        assert!(view.completed_sources_current());
                        assert!(view.take_result(&request,&grant).is_none());
                        private(&skill,&doc);assert!(!view.completed_sources_current());
                    }
                }else{assert!(approved.is_none());}
            });
            assert!(view.authorize(&request).is_none());assert_eq!(p.calls.load(Ordering::SeqCst),0);
        }
    }
    #[tokio::test]
    async fn held_profile_policy_v2_explicit_mode_exact_v1_compatibility_and_no_default_dispatch(){
        use nero_config::profile_context_policy::{profile_context_policy_mode,profile_context_policy_status,
            profile_context_policy_matches,profile_context_policy_matches_mode,ProfileContextPolicyStatus};
        use sha2::{Digest,Sha256};
        let f=Fixture::new();enable_default(&f.home);enable_default(&f.other);
        std::fs::remove_file(f.other.join("skills/foreign-guide/SKILL.md")).unwrap();
        // Leave the private writer's stable .credential-write.lock inode.
        // A directory with no SKILL.md has no candidate even when the
        // cooperating lock remains; prove the actual roster is empty.
        assert!(ProfileSkillIndex::capture(&f.other,&selected_profile(&f.other).unwrap().config.skills).unwrap().ids().is_empty());
        assert!(ProfileContextPolicyReview::prepare_enable_candidate_skill_view(f.other.clone()).is_err());
        assert!(ProfileContextPolicyReview::prepare_enable(f.other.clone()).is_ok());
        let file=f.home.join("config.yaml");let initial=std::fs::read(&file).unwrap();
        let old=ProfileContextPolicyReview::prepare_enable(f.home.clone()).unwrap();
        assert_eq!(old.mode(),Some(ProfileContextMode::AggregateOnly));
        let files=ProfilePromptFiles::capture(&f.home).unwrap();
        // Exact previous v1 assembly, including wording/ordering and digest
        // domain. Use actual fixed source strings, no policy deserialization
        // or new mode helper to construct this compatibility oracle.
        let expected=format!("Owner-reviewed profile context for this question. Advisory identity, preferences, and skills metadata only. The fixed trusted tool scope and independent owner Ask remain authoritative. Skill names are candidate local metadata only; body and eligibility are not verified. These are not read, loaded, installed or executable skills.\n\nProfile identity:\nSELECTED identity fixture\n\nConfigured personality:\nSELECTED personality fixture\n\nCandidate local skill names (metadata only; body and eligibility not verified):\n- selected-guide\n\n\nPersistent memory:\n{}\n\nUser profile notes:\n{}",files.memory().unwrap(),files.user().unwrap());
        assert_eq!(old.prompt(),Some(expected.as_str()));
        let index=ProfileSkillIndex::capture(&f.home,&selected_profile(&f.home).unwrap().config.skills).unwrap();
        let mut hash=Sha256::new();hash.update(b"nero-reviewed-profile-context-v1\0");
        hash.update(files.policy_source_digest().unwrap());hash.update(index.policy_source_digest().unwrap());
        hash.update((expected.len() as u64).to_be_bytes());hash.update(expected.as_bytes());
        let v1_digest:[u8;32]=hash.finalize().into();
        assert_eq!(old.evidence.as_ref().unwrap().binding(),Some(v1_digest));
        assert_eq!(std::fs::read(&file).unwrap(),initial);
        assert_eq!(old.save(||true),ProfilePolicySaveOutcome::SavedCurrent);
        let v1_raw=std::fs::read(&file).unwrap();
        let v1_hash:[u8;32]=Sha256::digest(&v1_raw).into();
        assert_eq!(profile_context_policy_mode(&f.home),Some(ProfileContextMode::AggregateOnly));
        assert!(profile_context_policy_matches(&f.home,v1_hash,v1_digest));
        assert!(!profile_context_policy_matches_mode(&f.home,v1_hash,v1_digest,ProfileContextMode::CandidateSkillView));
        assert!(f.review("V1 question",false).matches_persisted_policy());
        // Existing actual v1 prompt and policy remain unchanged by merely
        // preparing/dropping the explicitly different future skill choice.
        let v2=ProfileContextPolicyReview::prepare_enable_candidate_skill_view(f.home.clone()).unwrap();
        assert_eq!(v2.mode(),Some(ProfileContextMode::CandidateSkillView));
        assert!(v2.prompt().unwrap().contains("separate exact owner approval"));
        assert!(!v2.prompt().unwrap().contains("SYNTHETIC BODY NEVER RELAYED"));
        let v2_digest=v2.evidence.as_ref().unwrap().binding().unwrap();assert_ne!(v1_digest,v2_digest);
        drop(v2);assert_eq!(std::fs::read(&file).unwrap(),v1_raw);
        // Genuine v2 state requires separate explicit save, not old v1
        // mode or a prospective prompt captured before publication.
        let stale=ProfileContextPolicyReview::prepare_enable(f.home.clone()).unwrap();
        let old_ad_hoc_review=f.review("Old explicit aggregate-only review",false);
        let preapproved_review=f.review("Old explicit aggregate-only approved",false);
        let legacy_provider=provider(&preapproved_review,false,None);
        let preapproved=preapproved_review.approve().unwrap();
        let v2=ProfileContextPolicyReview::prepare_enable_candidate_skill_view(f.home.clone()).unwrap();
        assert_eq!(v2.save(||true),ProfilePolicySaveOutcome::SavedCurrent);
        assert_eq!(stale.save(||true),ProfilePolicySaveOutcome::Refused);
        let v2_raw=std::fs::read(&file).unwrap();let v2_hash:[u8;32]=Sha256::digest(&v2_raw).into();
        assert_eq!(profile_context_policy_mode(&f.home),Some(ProfileContextMode::CandidateSkillView));
        assert!(profile_context_policy_matches_mode(&f.home,v2_hash,v2_digest,ProfileContextMode::CandidateSkillView));
        assert!(!profile_context_policy_matches(&f.home,v2_hash,v2_digest));
        assert!(ProfileContextPolicyReview::prepare_enable(f.home.clone()).is_err()); // old Settings
        assert!(ProfileContextReview::prepare(f.home.clone(),"owned".into(),"Wrong v1 mode".into(),false).is_err());
        assert!(old_ad_hoc_review.approve().is_err());
        // A previously valid explicit v1 lower grant cannot replay under v2
        // via the actual aggregate adapter, even with the old same-route
        // provider object and trusted host approval callback.
        assert!(agent(f.home.clone(),legacy_provider.clone(),Arc::new(|_|panic!("no stale lower tool")),InterruptController::new())
            .run_with_profile_context_for_commit(preapproved).await.is_err());
        assert_eq!(legacy_provider.calls.load(Ordering::SeqCst),0);
        let v2_review=||ProfileContextReview::prepare_candidate_skill_view(f.home.clone(),"owned".into(),"Explicit held skill mode".into(),false).unwrap();
        assert!(v2_review().approve().is_err()); // no standalone or absent policy grant
        let review=v2_review();assert!(review.matches_persisted_policy());
        let p=provider(&review,false,None);
        let context=review.approve_for_persisted_policy().unwrap();
        assert_eq!(context.mode(),ProfileContextMode::CandidateSkillView);
        // Existing aggregate-only real adapter refuses v2 before any actual
        // provider call, even if a trusted caller obtains held v2 grant.
        assert!(agent(f.home.clone(),p.clone(),Arc::new(|_|panic!("not active")),InterruptController::new())
            .run_with_profile_context_for_commit(context).await.is_err());
        assert_eq!(p.calls.load(Ordering::SeqCst),0);
        // Unknown version/malformed policy remains present review-required,
        // never legacy or v1 fallback. Source mode mismatch is rejected.
        let mut invalid:serde_yaml::Value=serde_yaml::from_slice(&v2_raw).unwrap();
        invalid["native_reviewed_profile_context"]["version"]=serde_yaml::to_value(999u16).unwrap();
        private(&file,&serde_yaml::to_string(&invalid).unwrap());
        assert_eq!(profile_context_policy_status(&f.home),Some(ProfileContextPolicyStatus::ReviewRequired));
        assert_eq!(profile_context_policy_mode(&f.home),None);assert!(!v2_review().matches_persisted_policy());
        assert!(ProfileContextReview::prepare(f.home.clone(),"owned".into(),"Unknown policy".into(),false).is_err());
        invalid["native_reviewed_profile_context"]=serde_yaml::Value::Null;
        private(&file,&serde_yaml::to_string(&invalid).unwrap());
        assert_eq!(profile_context_policy_status(&f.home),Some(ProfileContextPolicyStatus::ReviewRequired));
        assert!(ProfileContextReview::prepare(f.home.clone(),"owned".into(),"Malformed policy".into(),false).is_err());
        private(&file,std::str::from_utf8(&v2_raw).unwrap());
        assert!(v2_review().matches_persisted_policy());
        let skill=f.home.join("skills/selected-guide/SKILL.md");
        private(&skill,"SYNTHETIC BODY NEVER RELAYED"); // same literal, new inode
        assert!(!v2_review().matches_persisted_policy());
        let explicit=ProfileContextPolicyReview::prepare_enable_aggregate_only(f.home.clone()).unwrap();
        assert_eq!(explicit.mode(),Some(ProfileContextMode::AggregateOnly));
        assert_eq!(explicit.save(||true),ProfilePolicySaveOutcome::SavedCurrent);
        assert_eq!(profile_context_policy_mode(&f.home),Some(ProfileContextMode::AggregateOnly));
        assert!(f.review("Restored aggregate-only",false).matches_persisted_policy());
        assert!(!v2_review().matches_persisted_policy());
    }
    const WIRE_SKILL_BODY:&str="# Fixture workflow\nReview the synthetic diff and report only observed findings.";
    struct SkillWireProvider{
        calls:AtomicUsize,mode:&'static str,question:String,prior:Vec<Message>,route:String,endpoint:String,skill_path:PathBuf,
    }
    #[async_trait::async_trait]
    impl LlmProvider for SkillWireProvider{
        fn reviewed_local_destination(&self)->Option<(String,String)>{Some((self.route.clone(),self.endpoint.clone()))}
        async fn chat_completion(&self,m:&[Message],tools:&[ToolSchema],_:Option<u32>,_:Option<f64>,_:Option<&str>,_:Option<&Value>)->Result<LlmResponse,AgentError>{
            let attempt=self.calls.fetch_add(1,Ordering::SeqCst);
            assert_eq!(tools.len(),2);
            let skill=tools.iter().find(|s|s.name=="skill_view").unwrap();
            assert_eq!(skill.parameters.additional_properties,Some(false));
            assert_eq!(skill.parameters.properties.as_ref().unwrap()["name"]["enum"],json!(["selected-guide"]));
            assert!(tools.iter().any(|s|s.name=="project_summary"));
            let q=1+self.prior.len();
            assert_eq!(m[0],Message::system(super::super::PROFILE_SKILL_SYSTEM_PROMPT));
            assert_eq!(&m[1..q],self.prior.as_slice());
            assert_eq!(m[q],Message::user(&self.question));
            let first=attempt==0;
            let interaction=if first{
                assert_eq!(m.len(),q+1);
                assert!(m.iter().all(|message|!message.content.as_deref().unwrap_or_default().contains(WIRE_SKILL_BODY)));
                assert!(!format!("{m:?}").contains("Review the synthetic diff and report only observed findings."));
                if self.mode=="no-tool"{
                    Message::assistant("Synthetic final, no skill needed.")
                }else{
                    let(name,args)=match self.mode{
                        "aggregate"=>("project_summary","{}"),
                        "foreign"=>("skill_view","{\"name\":\"foreign-guide\"}"),
                        "duplicate"=>("skill_view","{\"name\":\"selected-guide\",\"name\":\"selected-guide\"}"),
                        "other-tool"=>("read_file","{\"path\":\"SKILL.md\"}"),
                        _=>("skill_view","{\"name\":\"selected-guide\"}"),
                    };
                    Message::assistant_with_tool_calls(None,vec![ToolCall{id:"actual-profile-call".into(),function:FunctionCall{name:name.into(),arguments:args.into()}}])
                }
            }else{
                assert_eq!(attempt,1);assert_eq!(m.len(),q+3);
                let tool_id=m[q+1].tool_calls.as_ref().unwrap()[0].id.as_str();
                assert_eq!(tool_id,"actual-profile-call");assert_eq!(m[q+2].tool_call_id.as_deref(),Some(tool_id));
                let data:Value=serde_json::from_str(m[q+2].content.as_deref().unwrap()).unwrap();
                if self.mode=="aggregate"{assert_eq!(data,json!({"registered":0,"ready":0,"missing_or_changed":0}));}
                else{assert_eq!(data["name"],"selected-guide");assert_eq!(data["content"],WIRE_SKILL_BODY);assert!(data["revision"].as_str().unwrap().starts_with("sha256:"));}
                if self.mode=="stale-during-response"{let raw=std::fs::read_to_string(&self.skill_path).unwrap();private(&self.skill_path,&raw);}
                if self.mode=="second-call"{Message::assistant_with_tool_calls(None,vec![ToolCall{id:"another".into(),function:FunctionCall{name:"project_summary".into(),arguments:"{}".into()}}])}
                else{Message::assistant("Synthetic final from observed result.")}
            };
            let reason=if interaction.tool_calls.is_some(){"tool_calls"}else{"stop"};
            Ok(LlmResponse{message:interaction,model:"fixture-model".into(),usage:None,finish_reason:Some(reason.into())})
        }
        fn chat_completion_stream(&self,_:&[Message],_:&[ToolSchema],_:Option<u32>,_:Option<f64>,_:Option<&str>,_:Option<&Value>)->BoxStream<'static,Result<StreamChunk,AgentError>>{
            panic!("held profile skill has no streaming")
        }
    }
    #[test]
    fn held_profile_skill_v2_real_shared_agentloop_wire_and_guarded_claim_commit(){
        use crate::{approval_broker::{ApprovalBroker,ReviewDecision},session_scope::{append_claimed_profile_agent_result_with_guarded_receipt,context_preference::AbsentContextPreference}};
        for mode in ["approve","aggregate","no-tool","deny","cancel","stale-before-review","stale-during-response","stale-final-commit","second-call","foreign","duplicate","other-tool"]{
            let f=Fixture::new();enable_default(&f.home);
            let skill=f.home.join("skills/selected-guide/SKILL.md");
            private(&skill,&format!("---\nname: selected-guide\nversion: v1\n---\n{WIRE_SKILL_BODY}"));
            assert_eq!(ProfileContextPolicyReview::prepare_enable_candidate_skill_view(f.home.clone()).unwrap().save(||true),ProfilePolicySaveOutcome::SavedCurrent);
            let question="Review the synthetic diff";
            let review=ProfileContextReview::prepare_candidate_skill_view(f.home.clone(),"owned".into(),question.into(),false).unwrap();
            let p=Arc::new(SkillWireProvider{calls:AtomicUsize::new(0),mode,question:question.into(),
                prior:vec![Message::user(review.prompt())],route:review.route().into(),
                endpoint:format!("{}/chat/completions",review.destination()),skill_path:skill.clone()});
            let context=review.approve_for_persisted_policy().unwrap();
            // Actual lower durable claim, synthetic profile absence retained
            // through guarded append. Full timed native admission/transport
            // and surface adoption are the next integration stage.
            let(claim,before)=LegacyHttpTurnClaim::acquire(&f.home,"owned").unwrap();
            let claim=Arc::new(claim);
            let absence=Arc::new(AbsentContextPreference::capture(&f.home,"owned").unwrap());
            let claim_check=claim.clone();let absent_check=absence.clone();
            let broker=Arc::new(ApprovalBroker::default());let interrupt=InterruptController::new();
            let turn=ProfileSkillTurn::new(context,broker.clone(),interrupt.clone(),
                Arc::new(move||claim_check.still_owned().is_ok()&&absent_check.still_current())).unwrap();
            let callback=broker.callback(f.home.clone(),"owned".into()).unwrap();
            let agent=ReviewedProjectAgent::new(f.home.clone(),"owned".into(),p.clone(),"fixture-model".into(),Default::default(),callback,interrupt).unwrap();
            let outcome=std::thread::scope(|scope|{
                let worker_turn=turn.clone();
                let worker=scope.spawn(move||tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
                    .block_on(agent.run_with_profile_candidate_skill_for_commit(worker_turn)));
                if !["no-tool","foreign","duplicate","other-tool"].contains(&mode){
                    let until=Instant::now()+Duration::from_secs(5);
                    loop{
                        if mode=="aggregate"{
                            if let Some(r)=broker.review(&f.home,"owned"){
                                assert!(turn.review(&before).is_none());assert_eq!(p.calls.load(Ordering::SeqCst),1);
                                assert!(broker.decide(&f.home,"owned",&r.id,ReviewDecision::Approve));break;
                            }
                        }else if let Some(r)=turn.review(&before){
                            assert_eq!(r.body,WIRE_SKILL_BODY);assert_eq!(p.calls.load(Ordering::SeqCst),1);
                            assert!(broker.review(&f.home,"owned").is_none());
                            assert!(!broker.decide(&f.home,"owned",&r.id,ReviewDecision::Approve));
                            assert!(!turn.decide(&before,&uuid::Uuid::new_v4().to_string(),ReviewDecision::Approve));
                            match mode{
                                "deny"=>assert!(turn.decide(&before,&r.id,ReviewDecision::Deny)),
                                "cancel"=>turn.cancel(),
                                "stale-before-review"=>{
                                    let raw=std::fs::read_to_string(&skill).unwrap();private(&skill,&raw);
                                    assert!(turn.review(&before).is_none());assert!(!turn.decide(&before,&r.id,ReviewDecision::Approve));
                                },
                                _=>assert!(turn.decide(&before,&r.id,ReviewDecision::Approve)),
                            }
                            break;
                        }
                        if worker.is_finished()||Instant::now()>=until{turn.cancel();panic!("actual profile skill review unavailable for {mode}");}
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                worker.join().unwrap()
            });
            match mode{
                "approve"|"aggregate"|"no-tool"|"stale-final-commit"=>{
                    let (result,proof)=outcome.unwrap();assert!(proof.completion_current());
                    assert!(result.messages.iter().all(|m|!m.content.as_deref().unwrap_or_default().contains(WIRE_SKILL_BODY)));
                    assert!(result.messages.iter().all(|m|!m.content.as_deref().unwrap_or_default().contains("SELECTED identity fixture")));
                    if mode=="stale-final-commit"{let raw=std::fs::read_to_string(&skill).unwrap();private(&skill,&raw);}
                    let saved=append_claimed_profile_agent_result_with_guarded_receipt(&f.home,"owned",&before,question,&result.messages,"local:fixture-model",
                        claim.id(),&absence,&||proof.completed_sources_current());
                    if mode=="stale-final-commit"{assert!(saved.is_err());assert!(!proof.completed_sources_current());}
                    else{assert!(saved.is_ok());}
                    assert_eq!(p.calls.load(Ordering::SeqCst),if mode=="no-tool"{1}else{2});
                },
                _=>{assert!(outcome.is_err());assert_eq!(p.calls.load(Ordering::SeqCst),if ["second-call","stale-during-response"].contains(&mode){2}else{1});},
            }
            drop(turn);drop(claim);
            let after=snapshot_http_session(&f.home,"owned").unwrap();
            assert_eq!(after.messages.len(),match mode{"approve"|"aggregate"=>4,"no-tool"=>2,_=>0});
            assert!(after.messages.iter().all(|row|{
                let content=row.content.as_deref().unwrap_or_default();
                !content.contains(WIRE_SKILL_BODY)&&!content.contains("SELECTED identity fixture")&&!content.contains("selected-guide")
            }));
            assert!(snapshot_http_session(&f.other,"owned").unwrap().messages.is_empty());
        }
    }
    #[test]
    fn held_profile_policy_own_config_write_and_sqlite_commit_keep_exact_source_binding(){
        use nero_config::profile_context_policy::{profile_context_policy_status,ProfileContextPolicyStatus};
        use crate::session_scope::append_http_turn;
        let f=Fixture::new();enable_default(&f.home);enable_default(&f.other);
        let before=ProfileContextPolicyReview::prepare_enable(f.home.clone()).unwrap();
        assert!(before.prompt().unwrap().contains("SELECTED identity fixture"));
        assert!(!before.prompt().unwrap().contains("FOREIGN"));
        assert_eq!(profile_context_policy_status(&f.home),Some(ProfileContextPolicyStatus::Absent));
        assert_eq!(before.save(||true),ProfilePolicySaveOutcome::SavedCurrent);
        assert_eq!(profile_context_policy_status(&f.home),Some(ProfileContextPolicyStatus::EnabledCheckSources));
        // Real own SQLite publication must not stale policy; complete exact
        // assembled source evidence stays current across fresh review objects.
        let current=f.review("Question",false);assert!(current.matches_persisted_policy());
        let old=snapshot_http_session(&f.home,"owned").unwrap();
        append_http_turn(&f.home,"owned",&old.identity,&old.revision,"First question","First answer",None).unwrap();
        assert!(!current.still_current());
        assert!(f.review("Next question",true).matches_persisted_policy());
        let raw=std::fs::read_to_string(f.home.join("config.yaml")).unwrap();
        assert!(!raw.contains("SELECTED identity fixture")&&!raw.contains("SELECTED user preferences"));
        // Copy only private policy data/config to foreign same-ID profile.
        private(&f.other.join("config.yaml"),&raw);
        assert_eq!(profile_context_policy_status(&f.other),Some(ProfileContextPolicyStatus::ReviewRequired));
        // Physical same-byte source replacement and actual new memory data
        // both make the frozen previous consent stale, even after fresh load.
        let soul=f.home.join("SOUL.md");let body=std::fs::read_to_string(&soul).unwrap();private(&soul,&body);
        assert!(!f.review("Question",false).matches_persisted_policy());
        assert_eq!(ProfileContextPolicyReview::prepare_enable(f.home.clone()).unwrap().save(||true),ProfilePolicySaveOutcome::SavedCurrent);
        CuratedMemory::new(f.home.clone()).edit(Target::Memory,Edit::Add("New synthetic detail")).unwrap();
        assert!(!f.review("Question",false).matches_persisted_policy());
        assert_eq!(ProfileContextPolicyReview::prepare_clear(f.home.clone()).unwrap().save(||true),ProfilePolicySaveOutcome::SavedCurrent);
        assert_eq!(profile_context_policy_status(&f.home),Some(ProfileContextPolicyStatus::Absent));
        assert!(!f.review("Question",false).matches_persisted_policy());
    }
    #[test]
    fn held_profile_policy_outer_token_expires_during_final_source_recapture(){
        use std::cell::Cell;
        let f=Fixture::new();enable_default(&f.home);
        let file=f.home.join("config.yaml");let baseline=std::fs::read(&file).unwrap();
        let displayed_deadline=Instant::now()+Duration::from_secs(1);
        let displayed_clock=Cell::new(displayed_deadline-Duration::from_millis(1));
        let review=ProfileContextPolicyReview::prepare_enable(f.home.clone()).unwrap();
        let checks=Cell::new(0);
        let owner_calls=Cell::new(0);
        let outcome=review.save_with_source_check(||{
            owner_calls.set(owner_calls.get()+1);
            displayed_clock.get()<displayed_deadline
        },|evidence|{
            let current=evidence.is_some_and(PolicyEvidence::current);
            checks.set(checks.get()+1);
            // Exact real policy storage final prepublication callback (after
            // staging/fsync/CAS). Only the earlier outer browser deadline
            // advances, not the more recent storage review's clock.
            if checks.get()==3{displayed_clock.set(displayed_deadline);}
            current
        });
        assert_eq!(checks.get(),3);assert_eq!(owner_calls.get(),3);
        assert_eq!(outcome,ProfilePolicySaveOutcome::Refused);
        assert_eq!(std::fs::read(&file).unwrap(),baseline);
    }
    #[test]
    fn held_profile_policy_deny_late_veto_stale_and_explicit_invalid_clear(){
        use nero_config::profile_context_policy::{profile_context_policy_status,ProfileContextPolicyStatus};
        use std::cell::Cell;
        let f=Fixture::new();enable_default(&f.home);
        let file=f.home.join("config.yaml");let baseline=std::fs::read(&file).unwrap();
        let denied=ProfileContextPolicyReview::prepare_enable(f.home.clone()).unwrap();drop(denied);
        assert_eq!(std::fs::read(&file).unwrap(),baseline);
        let review=ProfileContextPolicyReview::prepare_enable(f.home.clone()).unwrap();
        let count=Cell::new(0);assert_eq!(review.save(||{count.set(count.get()+1);count.get()<3}),ProfilePolicySaveOutcome::Refused);
        assert_eq!(count.get(),3);assert_eq!(std::fs::read(&file).unwrap(),baseline);
        let review=ProfileContextPolicyReview::prepare_enable(f.home.clone()).unwrap();
        private(&f.home.join("SOUL.md"),"Changed synthetic profile identity");
        assert_eq!(review.save(||true),ProfilePolicySaveOutcome::Refused);
        assert_eq!(std::fs::read(&file).unwrap(),baseline);
        let value:serde_yaml::Value=serde_yaml::from_slice(&baseline).unwrap();
        for malformed in [serde_yaml::Value::Null,serde_yaml::Value::String("invalid".into())]{
            let mut raw=value.clone();raw.as_mapping_mut().unwrap().insert(serde_yaml::Value::String("native_reviewed_profile_context".into()),malformed);
            private(&file,&serde_yaml::to_string(&raw).unwrap());
            assert_eq!(profile_context_policy_status(&f.home),Some(ProfileContextPolicyStatus::ReviewRequired));
            assert_eq!(ProfileContextPolicyReview::prepare_clear(f.home.clone()).unwrap().save(||true),ProfilePolicySaveOutcome::SavedCurrent);
            assert_eq!(profile_context_policy_status(&f.home),Some(ProfileContextPolicyStatus::Absent));
        }
    }

    #[tokio::test]
    async fn held_profile_context_real_agent_loop_three_claimed_persisted_turns_no_implicit_tools(){
        let f=Fixture::new();
        for turn in 0..3{
            let question=format!("Synthetic question {turn}");
            let review=f.review(&question,true);
            assert_eq!(review.history().len(),turn*2);
            let prompt=review.prompt();
            for text in ["SELECTED identity fixture","SELECTED personality fixture","selected-guide","SELECTED remembered project facts","SELECTED user preferences"]{assert!(prompt.contains(text));}
            assert!(!prompt.contains("FOREIGN")&&!prompt.contains("SYNTHETIC BODY NEVER RELAYED"));
            let p=provider(&review,turn==0,None);
            let approvals=Arc::new(AtomicUsize::new(0));let count=approvals.clone();
            let cb:ApprovalCallback=Arc::new(move |r|{assert_eq!(r.tool_name,"project_summary");assert_eq!(r.arguments,json!({}));count.fetch_add(1,Ordering::SeqCst);Some(ApprovalGrant::for_request(r))});
            let (claim,before)=LegacyHttpTurnClaim::acquire(&f.home,"owned").unwrap();
            assert!(review.matches_snapshot(&before));
            let (result,completion)=agent(f.home.clone(),p.clone(),cb,InterruptController::new())
                .run_with_profile_context_for_commit(review.approve().unwrap()).await.unwrap();
            assert_eq!(p.calls.load(Ordering::SeqCst),if turn==0{2}else{1});
            assert_eq!(approvals.load(Ordering::SeqCst),if turn==0{1}else{0});
            assert!(completion.still_current());claim.still_owned().unwrap();
            append_claimed_http_agent_result(&f.home,"owned",&before,&question,&result.messages,"local:fixture-model",claim.id()).unwrap();
            drop(claim);
            let after=snapshot_http_session(&f.home,"owned").unwrap();
            assert_eq!(after.messages.len(),4+turn*2);
            assert_eq!(after.messages[before.messages.len()].content.as_deref(),Some(question.as_str()));
            assert_eq!(after.messages.last().unwrap().content.as_deref(),Some("Synthetic answer from selected profile context."));
            assert!(after.messages.iter().all(|row|!row.content.as_deref().unwrap_or_default().contains("SELECTED")));
        }
        assert!(snapshot_http_session(&f.other,"owned").unwrap().messages.is_empty());
    }
    #[tokio::test]
    async fn held_profile_context_refuses_replacements_absence_unsafe_foreign_cancel_and_continuation_stale(){
        for mode in 0..8{
            let f=Fixture::new();let soul=f.home.join("SOUL.md");
            if mode==2{std::fs::remove_file(&soul).unwrap();}
            if mode==3{private(&soul,"postgres://fixture:syntheticSecret@localhost/example");assert!(ProfileContextReview::prepare(f.home.clone(),"owned".into(),"Question".into(),false).is_err());continue;}
            let review=f.review("Question",false);
            if mode==0{let raw=std::fs::read_to_string(&soul).unwrap();private(&soul,&raw);assert!(review.approve().is_err());continue;}
            if mode==1{let path=f.home.join("config.yaml");let raw=std::fs::read_to_string(&path).unwrap();private(&path,&raw);assert!(review.approve().is_err());continue;}
            if mode==2{private(&soul,"New selected identity");assert!(review.approve().is_err());continue;}
            let p=provider(&review,true,(mode==7).then(||soul.clone()));
            let cb:ApprovalCallback=Arc::new(|_|None);
            let interrupt=InterruptController::new();
            if mode==5{interrupt.interrupt(None);}
            let home=if mode==4{f.other.clone()}else{f.home.clone()};
            let result=agent(home,p.clone(),cb,interrupt).run_with_profile_context_for_commit(review.approve().unwrap()).await;
            assert!(result.is_err());assert_eq!(p.calls.load(Ordering::SeqCst),if mode>=6{1}else{0});
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        }
    }
}

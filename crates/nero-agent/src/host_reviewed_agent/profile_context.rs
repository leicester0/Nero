//! Held normal profile context for the existing AgentLoop. Frozen owner
//! selected profile identity/notes and eligible skill names, optional exact
//! visible history. Advisory only; no auto policy, tool grants, use of skill
//! bodies, arbitrary prompt files, external memory, or active host route.
use super::{history::visible_pairs,refused,selected_skill::selected_profile,Scope,MAX_QUESTION};
use crate::session_scope::{snapshot_http_session,HttpSessionSnapshot};
use nero_config::profile_prompt::ProfilePromptFiles;
use nero_core::{AgentError,LlmProvider,Message};
use nero_skills::ProfileSkillIndex;
use std::{path::PathBuf,time::{Duration,Instant}};

struct Selected{
    scope:Scope,files:ProfilePromptFiles,index:ProfileSkillIndex,
    route:String,model:String,destination:String,question:String,approval:nero_config::ApprovalConfig,
    prompt:String,history:Vec<Message>,expires:Instant,
}
impl Selected{
    fn current(&self)->bool{
        self.expires>Instant::now()&&self.scope.current()
            &&selected_profile(&self.scope.home).is_ok_and(|p|{
                p.hash==self.files.config_hash()&&p.route==self.route&&p.model==self.model
                    &&p.destination==self.destination&&p.config.approval==self.approval&&self.files.still_current()
                    &&self.index.still_current(&self.scope.home,&p.config.skills)
            })
            &&self.files.still_current()&&self.scope.current()&&self.expires>Instant::now()
    }
}
fn assemble(files:&ProfilePromptFiles,index:&ProfileSkillIndex)->Result<String,AgentError>{
    let mut prompt=String::from("Owner-reviewed profile context for this question. Advisory identity, preferences, and skills metadata only. The fixed trusted tool scope and independent owner Ask remain authoritative. Skill names are eligible local metadata, not read, loaded, installed or executable skills.\n");
    // Stable identity/personality first; volatile skill index, then memory
    // and user profile, matching the original component ordering. Render as
    // one exact owner-reviewed advisory user message, not extra system authority.
    let identity=files.soul().unwrap_or(crate::context::DEFAULT_AGENT_IDENTITY);
    prompt.push_str("\nProfile identity:\n");prompt.push_str(identity);
    if let Some(name)=files.personality_name(){
        let persona=files.personality().or_else(||crate::context::builtin_personality(name)).ok_or_else(refused)?;
        prompt.push_str("\n\nConfigured personality:\n");prompt.push_str(persona);
    }
    prompt.push_str("\n\nEligible local skill names (metadata only):\n");
    if index.ids().is_empty(){prompt.push_str("(none)");}
    for name in index.ids(){prompt.push_str("- ");prompt.push_str(name);prompt.push('\n');}
    for (label,value) in [("Persistent memory",files.memory()),("User profile notes",files.user())]{
        prompt.push_str("\n\n");prompt.push_str(label);prompt.push_str(":\n");
        prompt.push_str(value.unwrap_or("(absent)"));
    }
    if prompt.len()>32*1024{return Err(refused());}
    Ok(prompt)
}
/// Exact literal preview before explicit one-use approval. No active endpoint
/// and no model/owner action is performed by preparation. The owner must see
/// full rendered context and prior pairs, exact question, selected session,
/// route and destination. Model may echo this material in the saved answer.
pub struct ProfileContextReview(Selected);
impl ProfileContextReview{
    pub fn prepare(home:PathBuf,session:String,question:String,include_history:bool)->Result<Self,AgentError>{
        if question.trim().is_empty()||question.len()>MAX_QUESTION||question.contains('\0'){return Err(refused());}
        let scope=Scope::new(home,session)?;
        let profile=selected_profile(&scope.home)?;
        let files=ProfilePromptFiles::capture(&scope.home).map_err(|_|refused())?;
        if files.config_hash()!=profile.hash{return Err(refused());}
        let index=ProfileSkillIndex::capture(&scope.home,&profile.config.skills).map_err(|_|refused())?;
        let snapshot=snapshot_http_session(&scope.home,&scope.session)?;
        if snapshot.identity!=scope.identity||snapshot.revision!=scope.revision{return Err(refused());}
        let history=if include_history{visible_pairs(&snapshot)?}else{Vec::new()};
        let prompt=assemble(&files,&index)?;
        // Aggregate cap across approved context and prior visible pairs.
        if prompt.len()+history.iter().filter_map(|m|m.content.as_ref()).map(String::len).sum::<usize>()+question.len()>64*1024{
            return Err(refused());
        }
        let selected=Selected{scope,files,index,route:profile.route,model:profile.model,destination:profile.destination,
            question,prompt,history,approval:profile.config.approval,expires:Instant::now()+Duration::from_secs(120)};
        if !selected.current(){return Err(refused());}
        Ok(Self(selected))
    }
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
    pub fn approve(self)->Result<ApprovedProfileContext,AgentError>{
        if !self.0.current(){return Err(refused());}
        Ok(ApprovedProfileContext(self.0))
    }
}
pub struct ApprovedProfileContext(Selected);
impl ApprovedProfileContext{
    pub(super) fn question(&self)->&str{&self.0.question}
    pub(super) fn matches_approval(&self,approval:&nero_config::ApprovalConfig)->bool{approval==&self.0.approval}
    pub(super) fn current(&self)->bool{self.0.current()}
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

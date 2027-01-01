//! Held developer operation review protocol, not an execution tool registry.
//! Integrates the same physical session, strict selected local provider and
//! exact AgentLoop approval request. No worker can be admitted without actual
//! engine attestation, and this build has no such attestor or launcher.
use super::{refused, selected_skill::selected_profile, Scope, MAX_QUESTION};
use crate::approval_policy::{self,ApprovalRequest, ApprovalGrant,PolicyVerb};
use nero_config::project_registry::{
    safe_reviewed_conversation_text, ProjectStore, SourceStageReceipt, WorkerProposalSubject,
};
use nero_core::AgentError;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{path::{Path, PathBuf},time::{Duration,Instant}};

const TTL:Duration=Duration::from_secs(60);
const MAX_REPLACEMENT:usize=32*1024;
const TEST_EXE:&str="/nero-fixture/worker-test";
const TEST_ARG:&str="--synthetic-only";

/// No production value can currently be constructed, including from a
/// SourceStageReceipt, EnginePreflightEvidence or synthetic fixture. A future
/// engine adapter must replace this boundary after real acceptance; do not
/// make it constructible from serialized metadata or a generic callback.
pub struct VerifiedIsolatedWorkerLease{
    _actual_attestation: std::convert::Infallible,
}

/// Fixed operation preview. No host path or actual executable launch.
#[derive(PartialEq,Eq)]
pub enum DeveloperOperation{
    ReplaceExisting{
        relative_path:String,
        old_sha256:String,
        replacement:String,
        replacement_sha256:String,
    },
    FixedFixtureTest{
        executable:&'static str,
        argv:[&'static str;1],
        cwd:&'static str,
        timeout_ms:u64,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgs{path:String,content:String}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalArgs{command:String,timeout:u64,workdir:String,background:bool,pty:bool}

fn operation(subject:&WorkerProposalSubject,request:&ApprovalRequest)->Option<DeveloperOperation>{
    if request.call_id.is_empty()||request.call_id.len()>128
        ||!request.call_id.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_')){
        return None;
    }
    match request.tool_name.as_str(){
        "write_file"=>{
            let args:WriteArgs=serde_json::from_value(request.arguments.clone()).ok()?;
            if args.content.trim().is_empty()||args.content.len()>MAX_REPLACEMENT
                ||!safe_reviewed_conversation_text(&args.content){return None;}
            let old=subject.old_file_hash(Path::new(&args.path))?;
            let new=format!("{:x}",Sha256::digest(args.content.as_bytes()));
            if old==new{return None;}
            Some(DeveloperOperation::ReplaceExisting{relative_path:args.path,old_sha256:old.into(),replacement:args.content,replacement_sha256:new})
        }
        "terminal"=>{
            let args:TerminalArgs=serde_json::from_value(request.arguments.clone()).ok()?;
            // The original terminal schema accepts command text. Only this
            // exact fixed fixture maps into a typed argv; no shell parsing,
            // flags, user scripts, environment, foreground override or cwd.
            if args.command!=format!("{TEST_EXE} {TEST_ARG}")||args.timeout!=30_000
                ||args.workdir!="/workspace"||args.background||args.pty{return None;}
            Some(DeveloperOperation::FixedFixtureTest{executable:TEST_EXE,argv:[TEST_ARG],cwd:"/workspace",timeout_ms:30_000})
        }
        _=>None,
    }
}

/// A one-use owner-local operation review. It has no tool registration,
/// provider send, filesystem mutation, subprocess or backend dispatch.
pub struct DeveloperWorkReview<'stage>{
    stage:&'stage SourceStageReceipt,
    scope:Scope,
    subject:WorkerProposalSubject,
    config_hash:[u8;32],
    model:String,
    route:String,
    destination:String,
    question:String,
    request:ApprovalRequest,
    operation:DeveloperOperation,
    reviewed_at:Instant,
    review_id:String,
}
impl<'stage> DeveloperWorkReview<'stage>{
    pub fn prepare(
        home:PathBuf,session:String,question:String,
        stage:&'stage SourceStageReceipt,request:&ApprovalRequest,
    )->Result<Self,AgentError>{
        if question.trim().is_empty()||question.len()>MAX_QUESTION
            ||!safe_reviewed_conversation_text(&question)||request.session_id!=session{return Err(refused());}
        let scope=Scope::new(home,session)?;
        let selected=selected_profile(&scope.home)?;
        if !selected.config.native_reviewed_agent||approval_policy::decide(Some(&selected.config.approval),&request.tool_name,&request.arguments)!=Ok(PolicyVerb::Ask){return Err(refused());}
        let subject=ProjectStore::open(&scope.home).and_then(|store|stage.proposal_subject(&store)).map_err(|_|refused())?;
        let operation=operation(&subject,request).ok_or_else(refused)?;
        let review=Self{stage,scope,subject,config_hash:selected.hash,model:selected.model,route:selected.route,destination:selected.destination,
            question,request:request.clone(),operation,reviewed_at:Instant::now(),review_id:uuid::Uuid::new_v4().to_string()};
        if !review.current(){return Err(refused());}
        Ok(review)
    }
    pub fn subject(&self)->&WorkerProposalSubject{&self.subject}
    pub fn review_id(&self)->&str{&self.review_id}
    pub fn operation(&self)->&DeveloperOperation{&self.operation}
    pub fn question(&self)->&str{&self.question}
    pub fn route(&self)->&str{&self.route}
    pub fn destination(&self)->&str{&self.destination}
    pub fn model(&self)->&str{&self.model}
    pub fn session(&self)->&str{&self.scope.session}
    pub fn current(&self)->bool{
        self.reviewed_at.elapsed()<TTL&&self.scope.current()
            &&selected_profile(&self.scope.home).is_ok_and(|p|p.config.native_reviewed_agent&&p.hash==self.config_hash&&p.route==self.route&&p.model==self.model&&p.destination==self.destination)
            &&ProjectStore::open(&self.scope.home).and_then(|store|self.stage.proposal_subject(&store)).is_ok_and(|s|s==self.subject)
            &&self.scope.current()&&self.reviewed_at.elapsed()<TTL
    }
    /// Consumes the review after a separately trusted exact approval. This
    /// records owner-reviewed planning only, *not* permission to execute.
    /// The grant must belong to this original AgentLoop request nonce.
    pub fn confirm(self,review_id:&str,grant:ApprovalGrant)->Result<DeveloperWorkProposal,AgentError>{
        if review_id!=self.review_id||!grant.matches(&self.request)||!self.current(){return Err(refused());}
        let operation_sha256=match &self.operation{
            DeveloperOperation::ReplaceExisting{relative_path,old_sha256,replacement_sha256,..}=>format!("{:x}",Sha256::digest(serde_json::to_vec(&(relative_path,old_sha256,replacement_sha256)).map_err(|_|refused())?)),
            DeveloperOperation::FixedFixtureTest{..}=>format!("{:x}",Sha256::digest(format!("{TEST_EXE}\0{TEST_ARG}").as_bytes())),
        };
        Ok(DeveloperWorkProposal{
            subject:self.subject,operation_sha256,proposal_id:uuid::Uuid::new_v4().to_string(),
        })
    }
}
/// A confirmed historical proposal has no executable body, subprocess,
/// engine handle, permit to mutate source, or ability to promote a candidate.
pub struct DeveloperWorkProposal{
    subject:WorkerProposalSubject,
    operation_sha256:String,
    proposal_id:String,
}
impl DeveloperWorkProposal{
    pub fn subject(&self)->&WorkerProposalSubject{&self.subject}
    pub fn id(&self)->&str{&self.proposal_id}
    pub fn operation_sha256(&self)->&str{&self.operation_sha256}
    pub fn execution_authorized(&self)->bool{false}
    /// Closed boundary: no guest adapter or attestor is installed. Never
    /// fallback to host tools even after exact owner proposal confirmation.
    pub fn verified_worker_lease(&self)->Result<VerifiedIsolatedWorkerLease,AgentError>{Err(refused())}
}

#[cfg(test)]
mod tests{
    use super::*;
    use crate::session_scope::{initialize_http_db,create_http_session,rename_http_session};
    use nero_config::{GatewayConfig,LlmProviderConfig,project_registry::{TaskPlan,TaskRole,TaskChange}};
    use serde_json::json;
    use std::{fs,os::unix::fs::PermissionsExt,process::Command};
    const OLD:&str="fn main() {}\n";
    const NEW:&str="fn main() { println!(\"fixture\"); }\n";
    fn git(dir:&Path,args:&[&str])->String{
        let o=Command::new("/usr/bin/git").env_clear().env("PATH","/usr/bin:/bin").env("HOME","/nonexistent")
            .env("GIT_CONFIG_NOSYSTEM","1").env("GIT_CONFIG_GLOBAL","/dev/null").current_dir(dir)
            .args(["-c","user.name=Fixture","-c","user.email=fixture@invalid"]).args(args).output().unwrap();
        assert!(o.status.success(),"synthetic git fixture failed");
        String::from_utf8(o.stdout).unwrap().trim().into()
    }
    struct Fixture{_temp:tempfile::TempDir,home:PathBuf,project:PathBuf,worker:PathBuf,stage:SourceStageReceipt}
    impl Fixture{
        fn new()->Self{
            let temp=tempfile::tempdir().unwrap();
            let base=temp.path().canonicalize().unwrap();
            let home=base.join("profile");let project=base.join("project");let worker=base.join("worker");
            fs::create_dir(&home).unwrap();fs::set_permissions(&home,fs::Permissions::from_mode(0o700)).unwrap();
            fs::create_dir(&project).unwrap();
            initialize_http_db(&home).unwrap();create_http_session(&home,"owned","Owned",None).unwrap();
            create_http_session(&home,"other","Other",None).unwrap();
            let mut config=GatewayConfig::default();
            config.model=Some("fixture:fixture-model".into());config.native_reviewed_agent=true;
            config.llm_providers.insert("fixture".into(),LlmProviderConfig{base_url:Some("http://127.0.0.1:32123/v1".into()),..Default::default()});
            nero_config::private_file::write_private_file(&home.join("config.yaml"),serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
            git(&project,&["init","-q"]);fs::write(project.join("main.rs"),OLD).unwrap();
            git(&project,&["add","."]);git(&project,&["commit","-qm","fixture"]);
            let commit=git(&project,&["rev-parse","HEAD"]);
            git(&project,&["worktree","add","--detach",worker.to_str().unwrap(),&commit]);
            let store=ProjectStore::open(&home).unwrap();
            store.register_reviewed(store.review("project","Fixture",&project).unwrap()).unwrap();
            store.apply_reviewed_task(store.review_task_proposal(TaskPlan{id:"dev".into(),project_id:"project".into(),
                role:TaskRole::Developer,title:"Fixture".into(),description:"Synthetic only".into(),worker_directory:worker.clone(),commit,dependencies:vec![]}).unwrap()).unwrap();
            store.apply_reviewed_task(store.review_task_change("project","dev",1,TaskChange::ReviewPlan).unwrap()).unwrap();
            let image=format!("registry.example.invalid/nero/fixture@sha256:{}","a".repeat(64));
            let plan=store.confirm_container_plan(store.review_container_plan("project","dev",2,&image).unwrap()).unwrap();
            let stage=store.confirm_source_export(store.review_source_export(plan).unwrap()).unwrap();
            Self{_temp:temp,home,project,worker,stage}
        }
        fn review(&self,request:&ApprovalRequest)->Result<DeveloperWorkReview<'_>,AgentError>{
            DeveloperWorkReview::prepare(self.home.clone(),"owned".into(),"Review fixture change.".into(),&self.stage,request)
        }
        fn original_unchanged(&self){
            assert_eq!(fs::read_to_string(self.project.join("main.rs")).unwrap(),OLD);
            assert_eq!(fs::read_to_string(self.worker.join("main.rs")).unwrap(),OLD);
        }
    }
    fn write(path:&str,content:&str)->ApprovalRequest{
        ApprovalRequest::new("owned".into(),"edit-call".into(),"write_file".into(),json!({"path":path,"content":content}))
    }
    fn terminal(command:&str,workdir:&str,background:bool)->ApprovalRequest{
        ApprovalRequest::new("owned".into(),"test-call".into(),"terminal".into(),json!({"command":command,"workdir":workdir,"timeout":30000,"background":background,"pty":false}))
    }
    #[test]
    fn reviewed_developer_proposal_is_exact_and_cannot_admit_worker(){
        let f=Fixture::new();let request=write("main.rs",NEW);
        let review=f.review(&request).unwrap();
        let subject=review.subject();assert_eq!(subject.project_id,"project");assert_eq!(subject.task_id,"dev");assert_eq!(subject.task_revision,2);
        assert_eq!(review.session(),"owned");assert_eq!(review.destination(),"http://127.0.0.1:32123/v1");
        match review.operation(){
            DeveloperOperation::ReplaceExisting{relative_path,old_sha256,replacement,replacement_sha256}=>{
                assert_eq!(relative_path,"main.rs");assert_eq!(old_sha256,&format!("{:x}",Sha256::digest(OLD.as_bytes())));
                assert_eq!(replacement,NEW);assert_eq!(replacement_sha256,&format!("{:x}",Sha256::digest(NEW.as_bytes())));
            }
            _=>panic!("unexpected operation"),
        }
        f.original_unchanged();
        let id=review.review_id().to_owned();
        let proposal=review.confirm(&id,ApprovalGrant::for_request(&request)).unwrap();
        assert!(!proposal.execution_authorized());assert!(proposal.verified_worker_lease().is_err());
        assert_eq!(proposal.operation_sha256().len(),64);f.original_unchanged();
        let request=terminal("/nero-fixture/worker-test --synthetic-only","/workspace",false);
        let review=f.review(&request).unwrap();
        assert!(matches!(review.operation(),DeveloperOperation::FixedFixtureTest{executable:TEST_EXE,argv:[TEST_ARG],cwd:"/workspace",timeout_ms:30_000}));
        let id=review.review_id().to_owned();
        assert!(review.confirm(&id,ApprovalGrant::for_request(&request)).unwrap().verified_worker_lease().is_err());
        f.original_unchanged();
    }
    #[test]
    fn developer_proposal_refuses_wrong_nonce_review_session_paths_unsafe_and_stale(){
        let f=Fixture::new();
        for request in [write("../main.rs",NEW),write("/main.rs",NEW),write("new.rs",NEW),write("main.rs",OLD),
            write("main.rs","postgres://fixture:syntheticSecret@localhost/example"),
            terminal("sh -c echo hello","/workspace",false),terminal("/nero-fixture/worker-test --synthetic-only","/tmp",false),
            terminal("/nero-fixture/worker-test --synthetic-only","/workspace",true)]{assert!(f.review(&request).is_err());}
        let request=write("main.rs",NEW);
        let review=f.review(&request).unwrap();let id=review.review_id().to_owned();
        assert!(review.confirm(&id,ApprovalGrant::for_request(&write("main.rs",NEW))).is_err());
        let review=f.review(&request).unwrap();assert!(review.confirm("wrong",ApprovalGrant::for_request(&request)).is_err());
        assert!(DeveloperWorkReview::prepare(f.home.clone(),"other".into(),"Review fixture".into(),&f.stage,&request).is_err());
        let mut review=f.review(&request).unwrap();let id=review.review_id().to_owned();review.reviewed_at=Instant::now()-TTL;
        assert!(review.confirm(&id,ApprovalGrant::for_request(&request)).is_err());
        let review=f.review(&request).unwrap();let id=review.review_id().to_owned();
        rename_http_session(&f.home,"owned","Renamed").unwrap();
        assert!(review.confirm(&id,ApprovalGrant::for_request(&request)).is_err());
        let review=f.review(&request).unwrap();let id=review.review_id().to_owned();
        let store=ProjectStore::open(&f.home).unwrap();store.apply_reviewed_task(store.review_task_change("project","dev",2,TaskChange::Cancel).unwrap()).unwrap();
        assert!(review.confirm(&id,ApprovalGrant::for_request(&request)).is_err());
        f.original_unchanged();
    }
}

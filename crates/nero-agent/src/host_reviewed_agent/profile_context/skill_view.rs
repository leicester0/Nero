//! Held building block for the existing normal profile AgentLoop.
//! No active schema, route, runtime callback, provider call or policy change.
//! A future explicit policy opt-in must enable the exact skill_view schema
//! before the host can construct this from the accepted model tool call.
use super::{selected_profile, ApprovedProfileContext, Selected};
use crate::{
    approval_broker::{ApprovalBroker, ReviewDecision, ScopedReadReview, ScopedReview},
    approval_policy::{decide, ApprovalGrant, ApprovalRequest, PolicyVerb},
    session_scope::HttpSessionSnapshot,
    InterruptController,
};
use nero_config::project_registry::safe_reviewed_conversation_text;
use nero_core::{LlmProvider, ToolCall};
use nero_skills::{FileSkillStore, ReviewedPromptSkill};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{atomic::{AtomicBool,Ordering},Arc,Mutex};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments { name: String }

struct Read {
    request: ApprovalRequest,
    skill: ReviewedPromptSkill,
    approved: bool,
    relayed: bool,
}

/// One exact candidate, one exact decision and one local literal relay.
/// Held host-only: not a reusable approval, not a public API, no default
/// provider dispatch. The runtime must retain the actual claim guard, check
/// current scope before/after every provider call, and validate sources
/// again inside the guarded final SQLite append.
#[allow(dead_code)]
pub(super) struct ProfileSkillView {
    selected: Arc<Selected>,
    call_id: String,
    arguments: Value,
    name: String,
    broker: Arc<ApprovalBroker>,
    interrupt: InterruptController,
    claim_current: Arc<dyn Fn()->bool+Send+Sync>,
    used: AtomicBool,
    read: Mutex<Option<Read>>,
}

#[allow(dead_code)]
impl ProfileSkillView {
    /// Metadata-only. The enclosing trusted host must already have accepted
    /// the configured provider's actual response, verified its exact call
    /// shape, and enabled a separately reviewed skill-view policy. Existing
    /// aggregate-only mode does not invoke this constructor.
    pub(super) fn from_call(context:&ApprovedProfileContext, provider:&dyn LlmProvider,
        call:&ToolCall, broker:Arc<ApprovalBroker>, interrupt:InterruptController,
        claim_current:Arc<dyn Fn()->bool+Send+Sync>)->Option<Self>{
        if context.mode()!=super::ProfileContextMode::CandidateSkillView||!context.persisted_policy_still_current()||interrupt.is_interrupted()||!claim_current()
            ||!provider.reviewed_local_destination().is_some_and(|(route,endpoint)|
                route==context.0.route&&endpoint==format!("{}/chat/completions",context.0.destination))
            ||call.function.name!="skill_view"||call.id.is_empty()||call.id.len()>128
            ||!call.id.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'))
            ||call.function.arguments.len()>1024{return None;}
        // serde's typed struct rejects unknown and duplicate fields.
        let args:Arguments=serde_json::from_str(&call.function.arguments).ok()?;
        if !context.0.index.ids().contains(&args.name){return None;}
        let arguments=json!({"name":args.name});
        let mut approval=context.0.approval.clone();approval.require_approval=true;
        if decide(Some(&approval),"skill_view",&arguments)!=Ok(PolicyVerb::Ask){return None;}
        let this=Self{selected:context.0.clone(),call_id:call.id.clone(),arguments,
            name:args.name,broker,interrupt,claim_current,used:AtomicBool::new(false),read:Mutex::new(None)};
        this.scope_current().then_some(this)
    }
    fn scope_current(&self)->bool{
        !self.interrupt.is_interrupted()&&(self.claim_current)()
            &&self.selected.current()&&self.selected.policy_current()
            &&!self.interrupt.is_interrupted()&&(self.claim_current)()
    }
    fn exact_request(&self,request:&ApprovalRequest)->bool{
        request.session_id==self.selected.scope.session&&request.call_id==self.call_id
            &&request.tool_name=="skill_view"&&request.arguments==self.arguments
    }
    /// Exact descriptor-based portable body read; no alias search, hub,
    /// plugin, managed catalog, linked file, shell preprocessing or deps.
    /// Existing names metadata is not evidence that any body is eligible.
    fn capture_body(&self)->Option<ReviewedPromptSkill>{
        if !self.selected.policy_current(){return None;}
        let first=selected_profile(&self.selected.scope.home).ok()?;
        if first.hash!=self.selected.files.config_hash(){return None;}
        let skill=FileSkillStore::new(self.selected.scope.home.join("skills"))
            .reviewed_prompt_at(&self.name,&first.config.skills).ok()?;
        if skill.id()!=self.name||!safe_reviewed_conversation_text(skill.body())
            ||!self.selected.policy_current(){return None;}
        Some(skill)
    }
    /// Non-DB evidence for a future guarded final commit. Never call the
    /// external live-claim/session guard from inside SQLite append.
    fn sources_current(&self)->bool{
        let Ok(read)=self.read.lock()else{return false;};
        read.as_ref().is_some_and(|r|self.capture_body().is_some_and(|s|s==r.skill))
    }
    /// Final read-only non-DB evidence requires actual one-use relay, never
    /// treat an unopened or merely approved review as a completed read.
    pub(super) fn completed_sources_current(&self)->bool{
        self.read.lock().is_ok_and(|read|read.as_ref().is_some_and(|r|r.approved&&r.relayed))&&self.sources_current()
    }
    fn current(&self)->bool{self.scope_current()&&self.sources_current()&&self.scope_current()}
    pub(super) fn cancel(&self){
        self.interrupt.interrupt(None);self.broker.cancel_all();
        if let Ok(mut read)=self.read.lock(){*read=None;}
    }
    /// Actual AgentLoop exact approval request (not model-generated grant).
    /// Prepare local body only for the owner literal review, then wait on
    /// the existing broker. No general/generic Ask accepts this request.
    pub(super) fn authorize(&self,request:&ApprovalRequest)->Option<ApprovalGrant>{
        if self.used.swap(true,Ordering::AcqRel){return None;}
        let outcome=(||{
            if !self.exact_request(request)||!self.scope_current(){return None;}
            let skill=self.capture_body()?;
            if !self.scope_current(){return None;}
            let projection=ScopedReadReview{id:String::new(),tool:"skill_view",name:skill.id().into(),
                revision:skill.revision().into(),body:skill.body().into(),destination:self.selected.destination.clone()};
            *self.read.lock().ok()?=Some(Read{request:request.clone(),skill,approved:false,relayed:false});
            let wait=self.broker.scoped_callback(self.selected.scope.home.clone(),self.selected.scope.session.clone(),
                request,ScopedReview::Read(projection)).ok()?;
            if !self.current(){return None;}
            let grant=wait()?;
            if !grant.matches(request)||!self.current(){return None;}
            let mut read=self.read.lock().ok()?;
            let read=read.as_mut()?;
            if read.request!=*request||read.approved{return None;}
            read.approved=true;
            Some(grant)
        })();
        if outcome.is_none(){self.cancel();}
        outcome
    }
    /// Safe exact pending projection; never return a stale or foreign
    /// literal. Renderer should recheck the same snapshot after rendering.
    pub(super) fn review(&self,snapshot:&HttpSessionSnapshot)->Option<ScopedReadReview>{
        if snapshot.identity!=self.selected.scope.identity||snapshot.revision!=self.selected.scope.revision||!self.current(){return None;}
        let review=self.broker.scoped_review(&self.selected.scope.home,&self.selected.scope.session)?;
        {
            let read=self.read.lock().ok()?;
            let r=read.as_ref()?;
            if r.approved||r.relayed||review.tool!="skill_view"||review.name!=r.skill.id()
                ||review.revision!=r.skill.revision()||review.body!=r.skill.body()
                ||review.destination!=self.selected.destination{return None;}
        }
        self.current().then_some(review)
    }
    pub(super) fn decide(&self,snapshot:&HttpSessionSnapshot,id:&str,decision:ReviewDecision)->bool{
        if !self.current(){self.cancel();return false;}
        if !self.review(snapshot).is_some_and(|r|r.id==id){return false;}
        self.broker.decide_scoped(&self.selected.scope.home,&self.selected.scope.session,id,decision)
    }
    /// Actual tool execution result for precisely the already-approved
    /// request. Consumed once. Caller must correlate original call ID and
    /// exact JSON value in the provider continuation, not trust arguments
    /// or a model-generated assertion of approval. No raw result in ledger.
    pub(super) fn take_result(&self,request:&ApprovalRequest,grant:&ApprovalGrant)->Option<String>{
        if !self.exact_request(request)||!grant.matches(request)||!self.current(){return None;}
        let result={
            let mut read=self.read.lock().ok()?;
            let read=read.as_mut()?;
            if read.request!=*request||!read.approved||read.relayed{return None;}
            let result=json!({"name":read.skill.id(),"revision":read.skill.revision(),"content":read.skill.body()}).to_string();
            if result.len()>64*1024{return None;}
            read.relayed=true;
            result
        };
        self.current().then_some(result)
    }
}

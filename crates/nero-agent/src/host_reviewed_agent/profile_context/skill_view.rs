//! Held building block for the existing normal profile AgentLoop.
//! No active schema, route, runtime callback, provider call or policy change.
//! A future explicit policy opt-in must enable the exact skill_view schema
//! before the host can construct this from the accepted model tool call.
use super::{selected_profile, ApprovedProfileContext, Selected};
use super::super::{ApprovedContext,TOOL};
use crate::{
    approval_policy::ApprovalCallback,
    approval_broker::{ApprovalBroker, ReviewDecision, ScopedReadReview, ScopedReview},
    approval_policy::{decide, ApprovalGrant, ApprovalRequest, PolicyVerb},
    session_scope::HttpSessionSnapshot,
    InterruptController,
};
use nero_config::project_registry::safe_reviewed_conversation_text;
use nero_core::{JsonSchema,LlmProvider,Message,ToolCall,ToolSchema};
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
        if !self.read.lock().is_ok_and(|r|r.as_ref().is_some_and(|r|r.request==*request)){return None;}
        self.dispatch(request.arguments.clone())
    }
    // Actual registry handler receives parsed args after AgentLoop's exact
    // grant gate. Only this private immutable handler can consume the
    // already-authorized retained nonce/call/body. No duplicate grant.
    fn dispatch(&self,args:Value)->Option<String>{
        if args!=self.arguments||!self.current(){return None;}
        let result={
            let mut read=self.read.lock().ok()?;
            let read=read.as_mut()?;
            if !self.exact_request(&read.request)||!read.approved||read.relayed{return None;}
            let result=json!({"name":read.skill.id(),"revision":read.skill.revision(),"content":read.skill.body()}).to_string();
            if result.len()>64*1024{return None;}
            read.relayed=true;
            result
        };
        self.current().then_some(result)
    }
    fn relayed_result(&self)->Option<String>{
        if !self.current()||!self.completed_sources_current(){return None;}
        let read=self.read.lock().ok()?;
        let read=read.as_ref()?;
        Some(json!({"name":read.skill.id(),"revision":read.skill.revision(),"content":read.skill.body()}).to_string())
    }
}

/// Held v2 shared AgentLoop controller. One real accepted call per turn
/// (aggregate OR exact candidate skill) and one final response. The trusted
/// outer native host owns the claim, worker, broker/view and final append.
/// Existing v1 host never constructs this.
#[derive(Clone)]
pub struct ProfileSkillTurn(Arc<Turn>);
enum Accepted {
    Aggregate { call:ToolCall, approved:bool },
    Skill { call:ToolCall, view:Arc<ProfileSkillView> },
}
struct Turn {
    context:Arc<ApprovedContext>,
    broker:Arc<ApprovalBroker>,
    interrupt:InterruptController,
    claim_current:Arc<dyn Fn()->bool+Send+Sync>,
    accepted:Mutex<Option<Accepted>>,
    started:AtomicBool,
    callback_used:AtomicBool,
    finished:AtomicBool,
    returned:AtomicBool,
    cancelled:AtomicBool,
}
impl Turn {
    fn profile(&self)->&ApprovedProfileContext {
        match self.context.as_ref(){ApprovedContext::Profile(context)=>context,_=>unreachable!("held profile-only state")}
    }
    fn current(&self)->bool{
        !self.cancelled.load(Ordering::Acquire)&&!self.interrupt.is_interrupted()&&(self.claim_current)()
            &&self.profile().persisted_policy_still_current()&&(self.claim_current)()
            &&!self.cancelled.load(Ordering::Acquire)&&!self.interrupt.is_interrupted()
    }
}
impl ProfileSkillTurn {
    pub fn new(context:ApprovedProfileContext,broker:Arc<ApprovalBroker>,interrupt:InterruptController,
        claim_current:Arc<dyn Fn()->bool+Send+Sync>)->Option<Self>{
        if context.mode()!=super::ProfileContextMode::CandidateSkillView||!context.persisted_policy_still_current()
            ||context.0.index.ids().is_empty(){return None;}
        let this=Self(Arc::new(Turn{context:Arc::new(ApprovedContext::Profile(context)),broker,interrupt,claim_current,
            accepted:Mutex::new(None),started:AtomicBool::new(false),callback_used:AtomicBool::new(false),finished:AtomicBool::new(false),returned:AtomicBool::new(false),cancelled:AtomicBool::new(false)}));
        this.0.current().then_some(this)
    }
    pub(in crate::host_reviewed_agent) fn start(&self)->bool{
        !self.0.started.swap(true,Ordering::AcqRel)&&self.0.current()
    }
    pub(in crate::host_reviewed_agent) fn selected(&self)->Arc<ApprovedContext>{self.0.context.clone()}
    pub(in crate::host_reviewed_agent) fn context(&self)->&ApprovedProfileContext{self.0.profile()}
    pub(in crate::host_reviewed_agent) fn current(&self)->bool{self.0.current()}
    /// Exact live scope check for the outer selected native host. Not a
    /// body projection or permission to dispatch.
    pub fn still_current(&self)->bool{self.0.current()}
    pub(in crate::host_reviewed_agent) fn interrupt(&self)->InterruptController{self.0.interrupt.clone()}
    pub(in crate::host_reviewed_agent) fn skill_policy(&self)->Option<nero_config::SkillsSettings>{
        let selected=selected_profile(&self.0.profile().0.scope.home).ok()?;
        (selected.hash==self.0.profile().0.files.config_hash()&&self.0.current()).then_some(selected.config.skills)
    }
    pub(in crate::host_reviewed_agent) fn skill_schema(&self)->ToolSchema{
        ToolSchema::new("skill_view","Request one exact listed portable skill body for separate literal owner approval. No other file, mutation, dependency installation or execution.",
            JsonSchema::object([("name".into(),json!({"type":"string","enum":self.0.profile().0.index.ids()}))].into_iter().collect(),vec!["name".into()]))
    }
    /// Only called by the strict provider adapter on its actual accepted
    /// first response. Raw form/model arguments cannot mint this state.
    pub(in crate::host_reviewed_agent) fn accept(&self,call:&ToolCall,provider:&dyn LlmProvider)->bool{
        if !self.0.current()||!self.0.started.load(Ordering::Acquire)||call.id.is_empty()
            ||call.id.len()>128||!call.id.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_')){return false;}
        let accepted=match call.function.name.as_str(){
            TOOL if call.function.arguments.trim()=="{}"=>Accepted::Aggregate{call:call.clone(),approved:false},
            "skill_view"=>{
                // Weak owner guard keeps cancellation sticky even if the
                // AgentLoop consumes its interrupt flag, without Arc cycle.
                let weak=Arc::downgrade(&self.0);
                let guarded=Arc::new(move||weak.upgrade().is_some_and(|owner|owner.current()));
                let Some(view)=ProfileSkillView::from_call(self.0.profile(),provider,call,self.0.broker.clone(),
                    self.0.interrupt.clone(),guarded)else{return false;};
                Accepted::Skill{call:call.clone(),view:Arc::new(view)}
            },
            _=>return false,
        };
        if !self.0.current(){return false;}
        let Ok(mut state)=self.0.accepted.lock()else{return false;};
        if state.is_some(){return false;}
        *state=Some(accepted);true
    }
    fn selected_skill(&self)->Option<Arc<ProfileSkillView>>{
        let state=self.0.accepted.lock().ok()?;
        match state.as_ref()?{Accepted::Skill{view,..}=>Some(view.clone()),_=>None}
    }
    pub fn review(&self,snapshot:&HttpSessionSnapshot)->Option<ScopedReadReview>{
        if !self.0.current(){return None;}
        let review=self.selected_skill()?.review(snapshot)?;
        self.0.current().then_some(review)
    }
    pub fn decide(&self,snapshot:&HttpSessionSnapshot,id:&str,decision:ReviewDecision)->bool{
        if !self.0.current(){self.cancel();return false;}
        self.selected_skill().is_some_and(|v|v.decide(snapshot,id,decision))
    }
    pub fn cancel(&self){
        self.0.cancelled.store(true,Ordering::Release);
        self.0.interrupt.interrupt(None);self.0.broker.cancel_all();
        if let Some(view)=self.selected_skill(){view.cancel();}
    }
    /// Exact callback dispatched only for the accepted one-call state. The
    /// aggregate callback is already trusted by the actual owner host;
    /// profile skill bypasses generic Ask and uses literal scoped broker.
    pub(in crate::host_reviewed_agent) fn callback(&self,aggregate:ApprovalCallback)->ApprovalCallback{
        let this=self.clone();
        Arc::new(move|request|{
            if this.0.callback_used.swap(true,Ordering::AcqRel){this.cancel();return None;}
            let outcome=(||{
                if !this.0.current(){return None;}
                if let Some(view)=this.selected_skill(){return view.authorize(request);}
                let matching=|call:&ToolCall|request.session_id==this.0.profile().0.scope.session
                    &&request.call_id==call.id&&request.tool_name==TOOL&&request.arguments==json!({});
                {
                    let state=this.0.accepted.lock().ok()?;
                    if !matches!(state.as_ref(),Some(Accepted::Aggregate{call,approved:false}) if matching(call)){return None;}
                }
                let grant=aggregate(request)?;
                if !grant.matches(request)||!this.0.current(){return None;}
                let mut state=this.0.accepted.lock().ok()?;
                let Some(Accepted::Aggregate{call,approved})=state.as_mut()else{return None;};
                if *approved||!matching(call){return None;}
                *approved=true;Some(grant)
            })();
            if outcome.is_none(){this.cancel();}
            outcome
        })
    }
    pub(in crate::host_reviewed_agent) fn aggregate_authorized(&self)->bool{
        self.0.current()&&self.0.accepted.lock().is_ok_and(|s|matches!(s.as_ref(),Some(Accepted::Aggregate{approved:true,..})))
    }
    pub(in crate::host_reviewed_agent) fn skill_dispatch(&self,args:Value)->Option<String>{
        if !self.0.current(){return None;}
        let result=self.selected_skill()?.dispatch(args)?;
        self.0.current().then_some(result)
    }
    pub(in crate::host_reviewed_agent) fn continuation_matches(&self,assistant:&Message,tool:&Message,aggregate:Option<&str>)->bool{
        if !self.0.current(){return false;}
        let (call,view)={
            let Ok(state)=self.0.accepted.lock()else{return false;};
            match state.as_ref(){
                Some(Accepted::Aggregate{call,approved:true})=>(call.clone(),None),
                Some(Accepted::Skill{call,view})=>(call.clone(),Some(view.clone())),
                _=>return false,
            }
        };
        if assistant!=&Message::assistant_with_tool_calls(None,vec![call.clone()])
            &&!(assistant.role==nero_core::MessageRole::Assistant
                &&assistant.content.as_deref()==Some("")&&assistant.reasoning_content.is_none()
                &&assistant.tool_call_id.is_none()&&assistant.name.is_none()&&assistant.cache_control.is_none()
                &&assistant.tool_calls.as_deref()==Some(std::slice::from_ref(&call))){return false;}
        if let Some(view)=view {
            if aggregate.is_some(){return false;}
            let Some(actual)=view.relayed_result()else{return false;};
            if tool.tool_call_id.as_deref()!=Some(call.id.as_str())||tool.content.as_deref()!=Some(actual.as_str()){return false;}
        }else if !aggregate.is_some_and(|actual|tool.tool_call_id.as_deref()==Some(call.id.as_str())&&tool.content.as_deref()==Some(actual)){
            return false;
        }
        tool.role==nero_core::MessageRole::Tool&&tool.tool_calls.is_none()&&tool.reasoning_content.is_none()
            &&tool.name.is_none()&&tool.cache_control.is_none()&&self.0.current()
    }
    pub(in crate::host_reviewed_agent) fn finish(&self,attempt:usize,aggregate:Option<&str>)->bool{
        if !self.0.current(){return false;}
        let completed={
            let Ok(state)=self.0.accepted.lock()else{return false;};
            match state.as_ref(){
                None=>attempt==0&&aggregate.is_none(),
                Some(Accepted::Aggregate{approved:true,..})=>attempt==1&&aggregate.is_some(),
                Some(Accepted::Skill{view,..})=>attempt==1&&aggregate.is_none()&&view.completed_sources_current(),
                _=>false,
            }
        };
        completed&&self.0.current()&&!self.0.finished.swap(true,Ordering::AcqRel)
    }
    /// Source-only completion witness retained through guarded native final
    /// SQLite append. No claim/session callback or new provider dispatch.
    fn wire_sources_current(&self)->bool{
        if self.0.cancelled.load(Ordering::Acquire)||self.0.interrupt.is_interrupted()
            ||!self.0.finished.load(Ordering::Acquire)||!self.0.profile().sources_current(){return false;}
        let completed=self.0.accepted.lock().is_ok_and(|state|match state.as_ref(){
            None=>true,Some(Accepted::Aggregate{approved,..})=>*approved,
            Some(Accepted::Skill{view,..})=>view.completed_sources_current(),
        });
        completed&&self.0.profile().sources_current()&&!self.0.cancelled.load(Ordering::Acquire)&&!self.0.interrupt.is_interrupted()
    }
    /// Seal only after the actual AgentLoop returns naturally and its
    /// current-turn result is structurally redacted; a provider stop alone
    /// is not a completed native worker proof.
    pub(in crate::host_reviewed_agent) fn seal_result(&self)->bool{
        self.0.current()&&self.wire_sources_current()&&self.0.current()
            &&!self.0.returned.swap(true,Ordering::AcqRel)
    }
    pub fn completed_sources_current(&self)->bool{
        self.0.returned.load(Ordering::Acquire)&&self.wire_sources_current()
    }
    pub fn completion_current(&self)->bool{self.0.current()&&self.completed_sources_current()&&self.0.current()}
}

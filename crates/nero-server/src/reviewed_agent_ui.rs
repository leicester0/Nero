//! Shared owner UI lifecycle for the bounded real AgentLoop host. Desktop and
//! web use the same controller so mode/intent/review/cancel semantics cannot
//! drift. No provider, registry, credentials, prompt history or raw grant
//! enters this presentation adapter.
use crate::native_chat::reviewed_agent::{NativeReviewedAgentHost,ReviewedAgentStatus};
use nero_agent::approval_broker::{ApprovalReview,ReviewDecision};
use std::{path::PathBuf,time::{Duration,Instant}};

pub const DISCLOSURE:&str="Sends only this question and fixed instructions to the shown local model, not saved chat history. The model may request aggregate project counts once; only your separate approval allows reading and sending the counts. No project names, paths, file contents, other tools or work execution. A successful reviewed turn is saved in this conversation. The loopback service may relay requests elsewhere.";
#[derive(Clone)]
pub enum AgentView {
    Ready { id:String,destination:String },
    Running { id:String,destination:String },
    Review { id:String,destination:String,review:ApprovalReview },
    Cancelling { id:String },
    Saved { id:String,message_count:usize },
    Failed { id:String },
    ClosingPrior,
}
impl AgentView {
    pub fn active_id(&self)->Option<&str>{
        match self{Self::Ready{id,..}|Self::Running{id,..}|Self::Review{id,..}|Self::Cancelling{id,..}|Self::Saved{id,..}|Self::Failed{id}=>Some(id),Self::ClosingPrior=>None}
    }
}
struct Chosen{session:String,id:String,destination:String}
struct Ready{chosen:Chosen,expires:Instant}
struct Running{chosen:Chosen,visible:bool}
pub struct ReviewedAgentUi {
    host:NativeReviewedAgentHost,
    ready:Option<Ready>,
    active:Option<Running>,
}
impl ReviewedAgentUi{
    pub fn open(home:PathBuf)->Option<Self>{
        NativeReviewedAgentHost::open(home).ok().map(Self::new)
    }
    pub fn for_listener(home:PathBuf,config:&nero_config::GatewayConfig)->Option<Self>{
        NativeReviewedAgentHost::for_listener(home,config).ok().map(Self::new)
    }
    fn new(host:NativeReviewedAgentHost)->Self{Self{host,ready:None,active:None}}
    pub fn destination(&self)->Option<String>{self.host.destination()}
    pub fn has_mode(&self)->bool{
        self.ready.is_some()||self.active.is_some()
    }
    /// Only an explicit owner mode selection prepares an intent. GET/paint
    /// projection never issues one. An unfinished old worker keeps exclusive
    /// ownership until the actual host poll has joined it.
    pub fn prepare(&mut self,session:&str)->bool{
        if self.busy()||self.destination().is_none(){return false;}
        self.leave_view();
        self.active=None;
        match self.host.issue(session){
            Ok(intent)=>{
                self.ready=Some(Ready{chosen:Chosen{session:session.into(),id:intent.id,destination:intent.destination},
                    expires:Instant::now()+Duration::from_secs(60)});
                true
            }
            Err(_)=>false,
        }
    }
    pub fn start(&mut self,session:&str,id:&str,question:String)->bool{
        if self.destination().is_none()||self.active.is_some(){return false;}
        if !self.ready.as_ref().is_some_and(|r|r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now()){
            return false;
        }
        let Some(ready)=self.ready.take()else{return false;};
        if self.host.start(session,id,question).is_err(){
            self.host.cancel(session,id);
            return false;
        }
        self.active=Some(Running{chosen:ready.chosen,visible:true});
        true
    }
    pub fn saved_matches(&mut self,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
        self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session==session&&a.chosen.id==id)
            &&self.host.saved_matches(session,id,snapshot)
    }
    pub fn decide(&mut self,session:&str,id:&str,review_id:&str,decision:ReviewDecision)->bool{
        if self.destination().is_none()||!self.active.as_ref().is_some_and(|a|
            a.visible&&a.chosen.session==session&&a.chosen.id==id){return false;}
        let ok=matches!(self.host.poll(session,id),Ok(ReviewedAgentStatus::Review(r))
            if r.id==review_id && (!matches!(decision,ReviewDecision::Approve)||r.may_approve));
        ok&&self.host.decide(session,id,review_id,decision)
    }
    pub fn cancel(&mut self,session:&str,id:&str)->bool{
        if self.ready.as_ref().is_some_and(|r|r.chosen.session==session&&r.chosen.id==id){
            self.ready=None;self.host.cancel(session,id);return true;
        }
        if !self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session==session&&a.chosen.id==id){return false;}
        // Exit only this exact mode; retain the worker until terminal reaped.
        self.host.cancel(session,id);
        if let Some(a)=self.active.as_mut(){a.visible=false;}
        true
    }
    pub fn leave_view(&mut self){
        self.ready=None;
        if let Some(active)=self.active.as_mut(){active.visible=false;}
        self.host.leave_view();
    }
    pub fn shutdown(&mut self){
        self.leave_view();
        self.host.shutdown();
    }
    fn terminal(status:&ReviewedAgentStatus)->bool{
        matches!(status,ReviewedAgentStatus::Saved{..}|ReviewedAgentStatus::Failed(_))
    }
    pub fn busy(&mut self)->bool{
        let Some(active)=self.active.as_ref()else{return false;};
        match self.host.poll(&active.chosen.session,&active.chosen.id){
            Ok(status) if Self::terminal(&status)=>{
                if !active.visible{self.active=None;}
                false
            }
            Ok(_)=>true,
            // A missing/poisoned host is not proof the worker has joined.
            Err(_)=>true,
        }
    }
    /// Keep the exact same selected conversation's dock/tab navigation in
    /// mode. A different session or stale profile cancels and hides results.
    pub fn view(&mut self,session:&str)->Option<AgentView>{
        if self.destination().is_none()
            ||self.ready.as_ref().is_some_and(|r|r.chosen.session!=session)
            ||self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session!=session){
            self.leave_view();
        }
        if self.ready.as_ref().is_some_and(|r|r.expires<=Instant::now()){
            self.ready=None;self.host.leave_view();
        }
        if let Some(r)=self.ready.as_ref(){
            return Some(AgentView::Ready{id:r.chosen.id.clone(),destination:r.chosen.destination.clone()});
        }
        let active=self.active.as_ref()?;
        if !active.visible{
            return self.busy().then_some(AgentView::ClosingPrior);
        }
        let id=active.chosen.id.clone();
        let destination=active.chosen.destination.clone();
        match self.host.poll(session,&id){
            Ok(ReviewedAgentStatus::Running)=>Some(AgentView::Running{id,destination}),
            Ok(ReviewedAgentStatus::Review(review))=>Some(AgentView::Review{id,destination,review}),
            Ok(ReviewedAgentStatus::Cancelling)=>Some(AgentView::Cancelling{id}),
            Ok(ReviewedAgentStatus::Saved{message_count})=>Some(AgentView::Saved{id,message_count}),
            Ok(ReviewedAgentStatus::Failed(_))=>Some(AgentView::Failed{id}),
            Err(_)=>Some(AgentView::ClosingPrior),
        }
    }
}

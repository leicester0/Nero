//! Shared owner UI lifecycle for the bounded real AgentLoop host. Desktop and
//! web use the same controller so mode/intent/review/cancel semantics cannot
//! drift. No provider, registry, credentials, prompt history or raw grant
//! enters this presentation adapter.
use crate::native_chat::reviewed_agent::{NativeReviewedAgentHost,DefaultAgentComposer,ReviewedAgentStatus,ReviewedSkillIntent,ReviewedProjectContextIntent,ReviewedMemoryContextIntent,ReviewedHistoryIntent,ReviewedScopedIntent,ScopedMemoryTerminalReceipt,ScopedMemoryReceiptProjection,ScopedSkillTerminalReceipt,ScopedSkillReceiptProjection,ScopedSkillPatchTerminalReceipt};
#[cfg(unix)]
use crate::native_chat::reviewed_agent::{ReviewedProfileHistoryIntent,HeldProfileDefaultSubmission};
use nero_agent::approval_broker::{ApprovalReview,ReviewDecision,ScopedReadReview,ScopedMemoryWriteReview,ScopedSkillCreateReview,ScopedSkillPatchReview};
use std::{path::{Path,PathBuf},sync::{Arc,Mutex},time::{Duration,Instant}};

#[cfg(unix)]
mod context_preference;
#[cfg(unix)]
pub use context_preference::{ContextPreferenceReviewView,ContextPreferenceChange};

pub const SKILL_DISCLOSURE:&str="Approval sends this exact question and reviewed skill body as advisory context, without saved chat history, to the shown local model. The endpoint may relay requests and the model may echo skill text into its saved answer. Project counts, if requested, still require a separate owner approval. No scripts, plugins, supporting files, additional tools, or work execution.";
pub const MEMORY_CONTEXT_DISCLOSURE:&str="Approval sends this exact question and reviewed persistent notes as advisory context, without saved chat history, to the shown local model. The endpoint may relay requests; the model may echo memory text into its saved answer. Project counts still require separate owner approval. No automatic retrieval, memory writes, skill, project file or extra tool access.";
pub const PROJECT_CONTEXT_DISCLOSURE:&str="Approval sends this exact question and the reviewed project instruction body as advisory context, without saved chat history, to the shown local model. The endpoint may relay requests; the model may echo context into its saved answer. Project counts still require a separate owner approval. It does not grant file, command, skill, or additional tool access.";
pub const HISTORY_DISCLOSURE:&str="Approval sends only the exact prior visible user/assistant pairs shown here, the new question, and fixed instructions to this local model. Up to 25 whole pairs or 48 KiB; older omitted pairs and hidden system/tool rows are not sent. Previously approved private content may be echoed into saved answers. The local service may relay requests. Project counts still require separate owner approval.";
pub const SCOPED_SCOPE_DISCLOSURE:&str="Approval sends the exact question, selected portable skill IDs, the exact reviewed prior visible conversation if shown, and only the selected reviewed persistent notes if shown, to the selected local model. It permits Nero to prepare local reads of one selected portable skill and one bounded immediate text file in the registered project. Each exact body requires a separate approval before it is sent to the local model. No command execution, file changes, memory writes, tests, plugins, or arbitrary paths. Local service may relay requests. Final replies are saved and can echo approved content; selected notes are not directly saved to conversation and raw read bodies are omitted from saved tool records.";
pub const SCOPED_MEMORY_WRITE_SCOPE_DISCLOSURE:&str="Approval sends the exact question, selected portable skill IDs, exact reviewed prior visible conversation if shown, and only the selected reviewed persistent notes if shown to the selected local model. It permits Nero to prepare local reads of one selected portable skill and one bounded immediate text file in the registered project. Each exact body requires separate approval before it is sent to the model. It also permits the model to propose one addition to the selected distinct persistent notes target, without relaying existing entries from that write target. Scope approval does not write anything; you must separately review and approve the full literal addition. No replace, delete, bulk edits, commands, file changes outside that one note addition, tests, plugins, or arbitrary paths. Local service may relay requests. Final replies are saved and can echo approved content; selected notes are not directly saved to conversation and raw read bodies and proposed additions are omitted from saved tool records. A committed note can survive cancellation or failed chat completion; uncertain publication requires inspecting notes before another addition, not retrying blindly.";
pub const SCOPED_MEMORY_WRITE_DISCLOSURE:&str="This exact addition has not been saved. Approval permits one checked persistent note addition to the specified target. The local model receives a save status, not existing note entries. A saved reply may echo the proposed note; cancellation after publication cannot undo it. Deny stops this turn.";
pub const MEMORY_RECEIPT_LIFETIME:&str="This record is kept for the current app session, not a crash-recovery ledger.";
pub const MEMORY_RECEIPT_PARTIAL:&str="Check the original notes before any further addition. Do not retry blindly or assume cancellation rolled back publication.";
pub const SCOPED_SKILL_CREATE_SCOPE_DISCLOSURE:&str="Approval sends the exact question, selected portable skill IDs, exact reviewed prior visible conversation if shown, and only the selected reviewed persistent notes if shown to the selected local model. It permits Nero to prepare local reads of one selected portable skill and one bounded immediate text file in the registered project; each exact body needs separate approval before relay. It also permits proposing one new portable SKILL.md at the selected bare skill name. Scope approval does not write; separately review and approve the full literal document. No overwrite, patch, delete, category creation, scripts, automatic use, memory addition, commands, tests, plugins or arbitrary paths. Local service may relay requests. Final replies are saved and can echo reviewed content; raw read bodies and proposed skill document are omitted from saved tool records. A committed skill may survive cancellation or failed chat completion.";
pub const SCOPED_SKILL_CREATE_DISCLOSURE:&str="This exact proposed document has not been saved. Approval permits one checked, no-overwrite local SKILL.md creation at the specified name. The local model receives a save status and the name; the proposed document came from the model and its reply may echo it. Nero will not automatically activate or use the new skill. Deny stops this turn. Cancellation after publication cannot undo it.";
pub const SKILL_RECEIPT_LIFETIME:&str="This record is kept for the current app session, not a crash-recovery ledger.";
pub const SKILL_RECEIPT_PARTIAL:&str="Inspect the original profile's skill before any further creation. Do not retry blindly or assume cancellation rolled back publication.";
pub const SCOPED_TOOL_DISCLOSURE:&str="This exact local read has been prepared for your review; its body has not yet been sent for this tool call. Approve only if you want this literal content sent to the shown local model. Local service may relay requests; the model may echo this content in its saved answer. Raw read body is omitted from saved tool records. Deny stops this turn.";
pub const DISCLOSURE:&str="Sends only this question and fixed instructions to the shown local model, not saved chat history. The model may request aggregate project counts once; only your separate approval allows reading and sending the counts. No project names, paths, file contents, other tools or work execution. A successful reviewed turn is saved in this conversation. The loopback service may relay requests elsewhere.";
pub const SCOPED_SKILL_PATCH_SCOPE_DISCLOSURE:&str="Approval sends the exact question, selected existing portable skill ID, exact reviewed prior visible conversation if shown, and only the selected reviewed persistent notes if shown to the selected local model. Nero may prepare one local read of the selected skill and one bounded immediate text file in the registered project. Each exact body needs separate approval before relay. Only after the separately approved skill read may the model propose one exact literal body replacement in that selected skill. Scope approval writes nothing. A separate review shows the complete before and candidate documents. No metadata changes, scripts, category changes, other skills, memory writes, commands, tests, plugins or arbitrary paths. Local service may relay requests. If a patch is attempted, this turn ends without saving a chat response or sending another model request. The actual publication outcome is retained separately; cancellation cannot undo a saved patch.";
pub const SCOPED_SKILL_PATCH_DISCLOSURE:&str="This exact proposed replacement has not been saved. Approval permits one checked literal body replacement in the selected existing skill; the original metadata and unrelated bytes remain unchanged. The turn stops after the attempt without another model request or saved chat reply. Nero will not automatically use the changed skill. Deny stops this turn; cancellation after publication cannot undo it.";
pub const SKILL_PATCH_RECEIPT_PARTIAL:&str="Inspect the original profile's skill before further changes. Do not retry blindly or assume cancellation rolled back publication.";
/// Held host projection only. Existing active AgentView has no patch grant
/// or literal patch-card variant until both surface adapters are reviewed.
#[derive(Clone)]
pub enum HeldSkillPatchView{
    Scope{review:Arc<ReviewedScopedIntent>,session:String,expires:Instant},
    Proposal{id:String,destination:String,review:ScopedSkillPatchReview},
}
pub const SELECTED_FILES_SCOPE_DISCLOSURE:&str="Approval sends the exact question, selected portable skill ID, exact chosen file names, and only explicitly reviewed prior conversation and persistent notes if shown to the selected local model. Nero may prepare a local read of each of the two or three selected files, and one selected portable skill. Every exact body requires its own separate approval before relay. All selected files must be approved and received before the final reply can be saved. No file discovery, repeated file read, commands, tests, writes, memory changes, skill changes, plugins, or arbitrary paths. Local service may relay requests. Final replies may echo approved content; raw bodies and file names are omitted from saved tool records. Denial, stale data, or cancellation stops the turn without a partial chat save.";
/// Held distinct scope/read projection, not a new active AgentView grant.
#[derive(Clone)]
pub enum HeldSelectedFilesView{
    Scope{review:Arc<ReviewedScopedIntent>,session:String,expires:Instant},
    Read{id:String,destination:String,review:ScopedReadReview,files:Vec<nero_config::project_registry::SelectedProjectFileMetadata>},
}
#[derive(Clone)]
pub enum AgentView {
    Ready { id:String,destination:String, project_ids:Vec<String>,history_enabled:bool },
    HistoryReview { review:Arc<ReviewedHistoryIntent>,session:String,expires:Instant },
    #[cfg(unix)]
    ProfileHistoryReview { review:Arc<ReviewedProfileHistoryIntent>,session:String,expires:Instant },
    SelectedFilesScopeReview { review:Arc<ReviewedScopedIntent>,session:String,expires:Instant },
    SelectedFilesToolReview { id:String,destination:String,review:ScopedReadReview,files:Vec<nero_config::project_registry::SelectedProjectFileMetadata> },
    ScopedScopeReview { review:Arc<ReviewedScopedIntent>,session:String,expires:Instant },
    ScopedSkillPatchScopeReview { review:Arc<ReviewedScopedIntent>,session:String,expires:Instant },
    ScopedSkillPatchReview { id:String,destination:String,review:ScopedSkillPatchReview },
    ScopedSkillCreateScopeReview { review:Arc<ReviewedScopedIntent>,session:String,expires:Instant },
    ScopedSkillCreateReview { id:String,destination:String,review:ScopedSkillCreateReview },
    ScopedMemoryWriteReview { id:String,destination:String,review:ScopedMemoryWriteReview },
    ScopedToolReview { id:String,destination:String,review:ScopedReadReview },
    MemoryContextReview { review:Arc<ReviewedMemoryContextIntent>, session:String, expires:Instant },
    ProjectContextReview { review:Arc<ReviewedProjectContextIntent>, session:String, expires:Instant },
    SkillReview { review:Arc<ReviewedSkillIntent>, session:String, expires:Instant },
    Running { id:String,destination:String },
    Review { id:String,destination:String,review:ApprovalReview },
    Cancelling { id:String },
    Saved { id:String,message_count:usize,destination:String,project_ids:Vec<String>,history_enabled:bool },
    Failed { id:String },
    ClosingPrior,
}
impl AgentView {
    pub fn active_id(&self)->Option<&str>{
        match self{Self::Ready{id,..}|Self::Running{id,..}|Self::Review{id,..}|Self::ScopedToolReview{id,..}|Self::SelectedFilesToolReview{id,..}|Self::ScopedMemoryWriteReview{id,..}|Self::ScopedSkillCreateReview{id,..}|Self::ScopedSkillPatchReview{id,..}|Self::Cancelling{id,..}|Self::Saved{id,..}|Self::Failed{id}=>Some(id),Self::SkillReview{review,..}=>Some(&review.id),Self::ProjectContextReview{review,..}=>Some(&review.id),Self::MemoryContextReview{review,..}=>Some(&review.id),Self::HistoryReview{review,..}=>Some(&review.id),#[cfg(unix)] Self::ProfileHistoryReview{review,..}=>Some(&review.id),Self::ScopedScopeReview{review,..}|Self::SelectedFilesScopeReview{review,..}|Self::ScopedSkillCreateScopeReview{review,..}|Self::ScopedSkillPatchScopeReview{review,..}=>Some(&review.id),Self::ClosingPrior=>None}
    }
}
struct Chosen{session:String,id:String,destination:String}
enum Attachment{Skill(Arc<ReviewedSkillIntent>),Project(Arc<ReviewedProjectContextIntent>),Memory(Arc<ReviewedMemoryContextIntent>),History(Arc<ReviewedHistoryIntent>),#[cfg(unix)] ProfileHistory(Arc<ReviewedProfileHistoryIntent>),Scoped(Arc<ReviewedScopedIntent>)}
struct DefaultContextEntry{
    ticket:String,session:String,identity:nero_agent::session_scope::SessionDbIdentity,
    revision:[u8;32],expires:Instant,
}
struct Ready{chosen:Chosen,expires:Instant,attachment:Option<Attachment>}
struct SelectedFilesTurn{files:Vec<nero_config::project_registry::SelectedProjectFileMetadata>,skills:Vec<String>}
struct Running{chosen:Chosen,visible:bool,write_capable:bool,skill_create:bool,skill_patch:bool,selected_files:Option<SelectedFilesTurn>}
struct LocalSkillRoster{
    session:String,id:String,identity:nero_agent::session_scope::SessionDbIdentity,revision:[u8;32],
    expires:Instant,roster:nero_skills::PortableSkillRoster,selected:Option<String>,
}
/// Only owner-local metadata IDs, never skill contents or readiness.
#[derive(Clone,PartialEq,Eq)]
pub struct LocalSkillCandidates{pub ids:Vec<String>,pub selected:Option<String>}

/// Process-lifetime opaque outcome owner for the held skill-create mode.
/// The trusted app must keep this shared handle across controller/profile
/// retirement, and serialize ordinary sends/settings/reloads with its
/// existing admission gate. No raw receipt leaves the inbox on transfer:
/// each clone references the same pending outcome and exact owner ack.
/// A poisoned inbox is fail-closed; terminal evidence may still be stored.
#[derive(Clone,Default)]
pub struct SkillCreateReceiptInbox(Arc<Mutex<SkillCreateInboxState>>);
#[derive(Default)]
struct SkillCreateInboxState{
    pending:Option<(String,SkillMutationKind)>,
    joined:Vec<SkillMutationReceipt>,
}
#[derive(Clone,Copy,PartialEq,Eq)]
enum ScopedScopeKind{Ordinary,Create,Patch,SelectedFiles}
#[derive(Clone,Copy,PartialEq,Eq)]
enum SkillMutationKind{Create,Patch}
enum SkillMutationReceipt{Create(ScopedSkillTerminalReceipt),Patch(ScopedSkillPatchTerminalReceipt)}
impl SkillMutationReceipt{
    fn id(&self)->&str{match self{Self::Create(r)=>r.operation_id(),Self::Patch(r)=>r.operation_id()}}
    fn kind(&self)->SkillMutationKind{match self{Self::Create(_)=>SkillMutationKind::Create,Self::Patch(_)=>SkillMutationKind::Patch}}
    fn for_profile(&self,home:&Path,kind:SkillMutationKind)->Option<ScopedSkillReceiptProjection>{
        match (self,kind){(Self::Create(r),SkillMutationKind::Create)=>r.for_profile(home),(Self::Patch(r),SkillMutationKind::Patch)=>r.for_profile(home),_=>None}
    }
}
impl SkillCreateReceiptInbox{
    pub fn blocked(&self)->bool{
        self.0.try_lock().map_or(true,|s|s.pending.is_some()||!s.joined.is_empty())
    }
    /// Serialize a brief trusted synchronous admission/dispatch/settings
    /// transition with skill reservation. No model wait, worker join,
    /// nested inbox access or I/O that may re-enter this inbox. The surface
    /// still owns its existing selected-profile/session admission gate.
    pub fn admit_idle<T>(&self,action:impl FnOnce()->T)->Option<T>{
        let s=self.0.try_lock().ok()?;
        if s.pending.is_some()||!s.joined.is_empty(){return None;}
        let result=action();drop(s);Some(result)
    }
    fn owns_pending(&self,id:&str,kind:SkillMutationKind)->bool{
        self.0.try_lock().is_ok_and(|s|s.pending.as_ref().is_some_and(|(i,k)|i==id&&*k==kind)&&s.joined.is_empty())
    }
    fn reserve(&self,id:&str,kind:SkillMutationKind)->bool{
        let Ok(mut s)=self.0.try_lock()else{return false;};
        if s.pending.is_some()||!s.joined.is_empty(){return false;}
        s.pending=Some((id.into(),kind));true
    }
    fn release_before_start(&self,id:&str,kind:SkillMutationKind){
        if let Ok(mut s)=self.0.lock(){
            if s.pending.as_ref().is_some_and(|(i,k)|i==id&&*k==kind){s.pending=None;}
        }
    }
    fn complete(&self,receipt:SkillMutationReceipt){
        // Only terminal observation, never a mutation grant. Keep the actual
        // receipt even if an unexpected ownership mismatch is observed;
        // any unresolved pending marker continues to block.
        let mut s=self.0.lock().unwrap_or_else(|e|e.into_inner());
        if s.pending.as_ref().is_some_and(|(i,k)|i==receipt.id()&&*k==receipt.kind()){s.pending=None;}
        if !s.joined.iter().any(|r|r.id()==receipt.id()&&r.kind()==receipt.kind()){s.joined.push(receipt);}
    }
    pub fn projection(&self,home:&Path)->Option<ScopedSkillReceiptProjection>{
        self.0.lock().ok()?.joined.iter().find_map(|r|r.for_profile(home,SkillMutationKind::Create))
    }
    pub fn patch_projection(&self,home:&Path)->Option<ScopedSkillReceiptProjection>{
        self.0.lock().ok()?.joined.iter().find_map(|r|r.for_profile(home,SkillMutationKind::Patch))
    }
    pub fn acknowledge(&self,home:&Path,id:&str)->bool{self.acknowledge_kind(home,id,SkillMutationKind::Create)}
    pub fn acknowledge_patch(&self,home:&Path,id:&str)->bool{self.acknowledge_kind(home,id,SkillMutationKind::Patch)}
    fn acknowledge_kind(&self,home:&Path,id:&str,kind:SkillMutationKind)->bool{
        let Ok(mut s)=self.0.lock()else{return false;};
        let Some(index)=s.joined.iter().position(|r|r.for_profile(home,kind).is_some_and(|p|p.id==id))else{return false;};
        // A different physical profile, including a replacement at the same
        // path, cannot disclose or consume this historical receipt.
        if !s.joined[index].for_profile(home,kind).is_some_and(|p|p.id==id){return false;}
        s.joined.remove(index);true
    }
}
pub struct ReviewedAgentUi {
    host:NativeReviewedAgentHost,
    home:PathBuf,
    ready:Option<Ready>,
    active:Option<Running>,
    local_skills:Option<LocalSkillRoster>,
    memory_receipt:Option<ScopedMemoryTerminalReceipt>,
    skill_inbox:Option<SkillCreateReceiptInbox>,
    default_session:Option<String>,
    default_context_entry:Option<DefaultContextEntry>,
    default_context_ready:Option<(String,String)>,
    #[cfg(unix)]
    pending_context_preference:Option<context_preference::PendingContextPreference>,
}
impl ReviewedAgentUi{
    pub fn open(home:PathBuf)->Option<Self>{
        NativeReviewedAgentHost::open(home.clone()).ok().map(|host|Self::new(host,home))
    }
    pub fn for_listener(home:PathBuf,config:&nero_config::GatewayConfig)->Option<Self>{
        NativeReviewedAgentHost::for_listener(home.clone(),config).ok().map(|host|Self::new(host,home))
    }
    /// Held constructors require the same application-owned inbox across
    /// controllers and profiles. Legacy constructors cannot create skills.
    pub fn open_with_skill_receipts(home:PathBuf,inbox:SkillCreateReceiptInbox)->Option<Self>{
        let mut ui=Self::open(home)?;ui.skill_inbox=Some(inbox);Some(ui)
    }
    pub fn for_listener_with_skill_receipts(home:PathBuf,config:&nero_config::GatewayConfig,inbox:SkillCreateReceiptInbox)->Option<Self>{
        let mut ui=Self::for_listener(home,config)?;ui.skill_inbox=Some(inbox);Some(ui)
    }
    fn new(host:NativeReviewedAgentHost,home:PathBuf)->Self{Self{host,home,ready:None,active:None,local_skills:None,memory_receipt:None,skill_inbox:None,default_session:None,default_context_entry:None,default_context_ready:None,#[cfg(unix)] pending_context_preference:None}}
    fn project_ids(&self)->Vec<String>{
        use nero_config::project_registry::{ProjectStatus,ProjectStore};
        ProjectStore::open(&self.home).and_then(|store|store.list()).map(|rows|rows.into_iter().filter(|p|p.status==ProjectStatus::Ready).map(|p|p.id).collect()).unwrap_or_default()
    }
    /// Held shared main-composer projection; no new Ready or worker here.
    /// Future web/native surfaces keep their existing admission and selected
    /// view guards around explicit default submission.
    pub fn default_composer(&mut self,session:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->Option<DefaultAgentComposer>{
        if self.ready.is_some()||self.busy()||self.retained_write_receipt_pending()||self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session!=session){return None;}
        let display=self.host.default_composer(session,snapshot)?;
        self.default_session=Some(session.into());Some(display)
    }
    pub fn default_composer_current(&self,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
        self.default_session.as_deref()==Some(session)&&self.ready.is_none()&&!self.retained_write_receipt_pending()&&self.active.as_ref().is_none_or(|a|!a.visible||a.chosen.session==session)&&self.host.default_composer_current(session,id,snapshot)
    }
    pub fn submit_default_question(&mut self,session:&str,id:&str,question:String)->bool{
        if self.default_session.as_deref()!=Some(session)||self.ready.is_some()||self.busy()||self.retained_write_receipt_pending()||self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session!=session){return false;}
        let Some(Ok(intent))=self.with_skill_idle(|host|host.start_default_question(session,id,question))else{return false;};
        self.default_session=None;self.default_context_entry=None;self.default_context_ready=None;self.clear_local_skills();
        self.active=Some(Running{chosen:Chosen{session:session.into(),id:intent.id,destination:intent.destination},visible:true,write_capable:false,skill_create:false,skill_patch:false,selected_files:None});
        true
    }
    fn default_context_profile_current(&self)->bool{
        use nero_config::local_model_setup::{conversation_mode_status,stale_history_preference,history_mode_status,ConversationMode};
        self.destination().is_some()&&conversation_mode_status(&self.home)==Some(ConversationMode::AgentDefault)
            &&!stale_history_preference(&self.home)&&history_mode_status(&self.home).is_some()&&self.destination().is_some()
    }
    /// GET/paint may obtain this metadata ticket; no Ready or context data is
    /// prepared. Valid explicit history ON may deliberately enter a review,
    /// never authorize the ordinary question-only default Send.
    pub fn default_context_entry(&mut self,session:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->Option<String>{
        if !self.default_context_profile_current()||self.ready.is_some()||self.busy()||self.has_pending_write_receipt(){return None;}
        if let Some(a)=self.active.as_ref().filter(|a|a.visible){
            if a.chosen.session!=session||!self.host.saved_matches(session,&a.chosen.id,snapshot){return None;}
        }
        let current=nero_agent::session_scope::snapshot_http_session(&self.home,session).ok()?;
        if current.identity!=snapshot.identity||current.revision!=snapshot.revision||!self.default_context_profile_current(){return None;}
        if !self.default_context_entry.as_ref().is_some_and(|t|t.session==session&&t.identity==snapshot.identity&&t.revision==snapshot.revision&&t.expires>Instant::now()){
            self.default_context_entry=Some(DefaultContextEntry{ticket:uuid::Uuid::new_v4().to_string(),session:session.into(),identity:snapshot.identity.clone(),revision:snapshot.revision,expires:Instant::now()+Duration::from_secs(60)});
        }
        self.default_session=Some(session.into());
        self.default_context_entry.as_ref().map(|t|t.ticket.clone())
    }
    pub fn default_context_entry_current(&self,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
        self.default_session.as_deref()==Some(session)&&self.ready.is_none()&&!self.retained_write_receipt_pending()&&self.default_context_profile_current()&&self.default_context_entry.as_ref().is_some_and(|t|
            t.ticket==id&&t.session==session&&t.identity==snapshot.identity&&t.revision==snapshot.revision&&t.expires>Instant::now()
                &&nero_agent::session_scope::snapshot_http_session(&self.home,session).is_ok_and(|s|s.identity==t.identity&&s.revision==t.revision)
                &&self.default_context_profile_current())
    }
    /// Deliberate owner Details action. Consume only the exact entry token,
    /// bind the resulting Ready against the original snapshot, and mark it
    /// context-only. This is not a grant or a provider dispatch.
    pub fn open_default_context_entry(&mut self,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
        if !self.default_context_entry_current(session,id,snapshot)||self.has_pending_write_receipt(){return false;}
        self.default_context_entry=None;
        if !self.prepare(session){return false;}
        let Some(ready)=self.ready.as_ref().map(|r|r.chosen.id.clone())else{return false;};
        if !self.default_context_profile_current()||!self.host.ready_intent_current(session,&ready,snapshot){self.leave_view();return false;}
        self.default_context_ready=Some((session.into(),ready));true
    }
    /// Only this exact Ready can authorize the existing typed context review
    /// conversion. Never a Saved receipt or arbitrary legacy Ready.
    pub fn default_context_ready_current(&mut self,session:&str,id:&str)->bool{
        if !self.default_context_ready.as_ref().is_some_and(|(s,t)|s==session&&t==id){return false;}
        let current=self.default_context_profile_current()&&self.ready.as_ref().is_some_and(|r|r.chosen.session==session&&r.chosen.id==id&&r.attachment.is_none()&&r.expires>Instant::now())
            &&nero_agent::session_scope::snapshot_http_session(&self.home,session).is_ok_and(|s|self.host.ready_intent_current(session,id,&s));
        if !current{self.leave_view();}current
    }
    /// Held history-capable main composer; callers must present the
    /// existing exact HistoryReview and separate owner decision when its
    /// returned metadata requires it. No draft or provider action here.
    pub fn conversation_default_composer(&mut self,session:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->Option<DefaultAgentComposer>{
        if self.ready.is_some()||self.busy()||self.retained_write_receipt_pending()||self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session!=session){return None;}
        let display=self.host.conversation_default_composer(session,snapshot)?;
        self.default_session=Some(session.into());Some(display)
    }
    pub fn conversation_default_composer_current(&self,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
        self.default_session.as_deref()==Some(session)&&self.ready.is_none()&&!self.retained_write_receipt_pending()&&self.active.as_ref().is_none_or(|a|!a.visible||a.chosen.session==session)&&self.host.conversation_default_composer_current(session,id,snapshot)
    }
    /// A valid explicit history preference changes Send into review only.
    /// UI uses view(session) for the exact typed HistoryReview or Running.
    /// Existing question-only surface stays unable to silently omit prior
    /// history until it explicitly adopts this held API.
    pub fn submit_default_conversation(&mut self,session:&str,id:&str,question:String)->bool{
        match self.host.default_requires_history_review(){
            Some(false)=>self.submit_default_question(session,id,question),
            Some(true)=>{
                if self.default_session.as_deref()!=Some(session)||self.ready.is_some()||self.busy()||self.retained_write_receipt_pending()||self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session!=session){return false;}
                let Some(Ok(review))=self.with_skill_idle(|host|host.review_default_history(session,id,question))else{return false;};
                self.default_session=None;self.default_context_entry=None;self.default_context_ready=None;self.clear_local_skills();self.active=None;
                let chosen=Chosen{session:session.into(),id:review.id.clone(),destination:format!("{} · {}",review.destination,review.route)};
                self.ready=Some(Ready{chosen,attachment:Some(Attachment::History(Arc::new(review))),expires:Instant::now()+Duration::from_secs(60)});
                true
            },
            None=>false,
        }
    }
    /// Profile-aware shared controller, explicitly adopted by the browser
    /// surface. Older desktop adapter remains fail-closed until it owns
    /// matching profile-history projection and Settings lifecycle.
    pub fn web_default_composer(&mut self,session:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->Option<DefaultAgentComposer>{
        use nero_config::profile_context_policy::{profile_context_policy_status,ProfileContextPolicyStatus};
        match profile_context_policy_status(&self.home){
            Some(ProfileContextPolicyStatus::Absent)=>self.conversation_default_composer(session,snapshot),
            #[cfg(unix)]
            Some(ProfileContextPolicyStatus::EnabledCheckSources)=>{
                if self.ready.is_some()||self.busy()||self.retained_write_receipt_pending()||self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session!=session){return None;}
                let display=self.host.held_profile_default_composer(session,snapshot)?;
                self.default_session=Some(session.into());Some(display)
            },
            _=>None,
        }
    }
    pub fn web_default_composer_current(&self,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
        use nero_config::profile_context_policy::{profile_context_policy_status,ProfileContextPolicyStatus};
        match profile_context_policy_status(&self.home){
            Some(ProfileContextPolicyStatus::Absent)=>self.conversation_default_composer_current(session,id,snapshot),
            #[cfg(unix)]
            Some(ProfileContextPolicyStatus::EnabledCheckSources)=>self.default_session.as_deref()==Some(session)
                &&self.ready.is_none()&&!self.retained_write_receipt_pending()
                &&self.active.as_ref().is_none_or(|a|!a.visible||a.chosen.session==session)
                &&self.host.held_profile_default_composer_current(session,id,snapshot),
            _=>false,
        }
    }
    pub fn submit_web_default(&mut self,session:&str,id:&str,question:String)->bool{
        use nero_config::profile_context_policy::{profile_context_policy_status,ProfileContextPolicyStatus};
        match profile_context_policy_status(&self.home){
            Some(ProfileContextPolicyStatus::Absent)=>self.submit_default_conversation(session,id,question),
            #[cfg(unix)]
            Some(ProfileContextPolicyStatus::EnabledCheckSources)=>{
                if self.default_session.as_deref()!=Some(session)||self.ready.is_some()||self.busy()||self.retained_write_receipt_pending()
                    ||self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session!=session){return false;}
                let Some(Ok(result))=self.with_skill_idle(|host|host.submit_held_profile_default(session,id,question))else{return false;};
                self.default_session=None;self.default_context_entry=None;self.default_context_ready=None;self.clear_local_skills();self.active=None;
                match result{
                    HeldProfileDefaultSubmission::Started(intent)=>{
                        self.active=Some(Running{chosen:Chosen{session:session.into(),id:intent.id,destination:intent.destination},visible:true,write_capable:false,skill_create:false,skill_patch:false,selected_files:None});
                    },
                    HeldProfileDefaultSubmission::HistoryReview(review)=>{
                        let chosen=Chosen{session:session.into(),id:review.id.clone(),destination:format!("{} · {}",review.destination,review.route)};
                        self.ready=Some(Ready{chosen,attachment:Some(Attachment::ProfileHistory(Arc::new(review))),expires:Instant::now()+Duration::from_secs(60)});
                    }
                }
                true
            },
            _=>false,
        }
    }
    #[cfg(unix)]
    pub fn profile_history_review_current(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        if !self.ready.as_ref().is_some_and(|r|matches!(r.attachment,Some(Attachment::ProfileHistory(_)))&&r.chosen.session==session&&r.chosen.id==id){return false;}
        let current=!self.retained_write_receipt_pending()&&self.host.held_profile_history_current(session,id,snapshot)
            &&self.ready.as_ref().is_some_and(|r|r.expires>Instant::now());
        if !current{self.ready=None;self.host.cancel(session,id);}
        current
    }
    #[cfg(unix)]
    pub fn decide_profile_history(&mut self,session:&str,id:&str,decision:ReviewDecision)->bool{
        if self.active.is_some()||!self.profile_history_review_current(session,id,None){return false;}
        let Some(ready)=self.ready.take()else{return false;};
        if !matches!(self.with_skill_idle(|host|host.decide_held_profile_history(session,id,decision)),Some(Ok(()))){
            self.host.cancel(session,id);return false;
        }
        if decision==ReviewDecision::Approve{self.active=Some(Running{chosen:ready.chosen,visible:true,write_capable:false,skill_create:false,skill_patch:false,selected_files:None});}
        true
    }
    fn with_skill_idle<T>(&self,action:impl FnOnce(&NativeReviewedAgentHost)->T)->Option<T>{
        if let Some(inbox)=self.skill_inbox.as_ref(){inbox.admit_idle(||action(&self.host))}
        else{Some(action(&self.host))}
    }
    pub fn destination(&self)->Option<String>{self.host.destination()}
    fn history_enabled(&self)->bool{
        self.destination().is_some()&&nero_config::local_model_setup::history_mode_status(&self.home)==Some(true)
            &&self.destination().is_some()
    }
    fn roster_scope_current(&mut self,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
        if self.ready.as_ref().is_some_and(|r|r.chosen.session==session&&r.chosen.id==id&&r.attachment.is_none()&&r.expires>Instant::now()){
            return self.host.ready_intent_current(session,id,snapshot);
        }
        // Do not issue a new Ready merely to find metadata from a Saved receipt.
        self.saved_matches(session,id,snapshot)
            &&nero_agent::session_scope::snapshot_http_session(&self.home,session).is_ok_and(|s|s.identity==snapshot.identity&&s.revision==snapshot.revision)
    }
    /// Explicit typed owner action; never called by GET/paint. No skill body,
    /// provider dispatch, Ready conversion, or attachment grant.
    pub fn find_local_skills(&mut self,session:&str,id:&str)->bool{
        let Ok(snapshot)=nero_agent::session_scope::snapshot_http_session(&self.home,session)else{return false;};
        if !self.roster_scope_current(session,id,&snapshot){return false;}
        self.clear_local_skills();
        let Some(policy)=self.host.roster_skill_policy()else{return false;};
        let Ok(roster)=nero_skills::PortableSkillRoster::prepare(&self.home,&policy)else{return false;};
        if self.host.roster_skill_policy().as_ref()!=Some(&policy)||!self.roster_scope_current(session,id,&snapshot){return false;}
        self.local_skills=Some(LocalSkillRoster{session:session.into(),id:id.into(),identity:snapshot.identity,revision:snapshot.revision,
            expires:Instant::now()+Duration::from_secs(60),roster,selected:None});
        true
    }
    /// Projection rechecks only previously captured metadata identities and
    /// exact owner scope, not directory enumeration or skill content discovery.
    pub fn local_skill_candidates(&mut self,session:&str,id:&str)->Option<Vec<String>>{
        self.local_skill_projection(session,id,None).map(|p|p.ids)
    }
    pub(crate) fn local_skill_projection(&mut self,session:&str,id:&str,expected:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->Option<LocalSkillCandidates>{
        self.local_skills.as_ref()?;
        let result=(||{
            let snapshot=nero_agent::session_scope::snapshot_http_session(&self.home,session).ok()?;
            if expected.is_some_and(|e|e.identity!=snapshot.identity||e.revision!=snapshot.revision){return None;}
            let r=self.local_skills.as_ref()?;
            if r.session!=session||r.id!=id||r.identity!=snapshot.identity||r.revision!=snapshot.revision||r.expires<=Instant::now(){return None;}
            if !self.roster_scope_current(session,id,&snapshot){return None;}
            let policy=self.host.roster_skill_policy()?;
            let r=self.local_skills.as_ref()?;
            let ids=r.roster.candidate_ids_if_current(&self.home,&policy).ok()?;
            let selected=r.selected.clone();
            if self.host.roster_skill_policy().as_ref()!=Some(&policy)||!self.roster_scope_current(session,id,&snapshot)
                ||self.local_skills.as_ref().is_none_or(|r|r.expires<=Instant::now()){return None;}
            Some(LocalSkillCandidates{ids,selected})
        })();
        if result.is_none(){self.clear_local_skills();}
        result
    }
    /// Selection is local draft metadata only. The normal exact body and
    /// question review remains mandatory before any model disclosure.
    pub fn select_local_skill(&mut self,session:&str,id:&str,skill_id:&str)->bool{
        if !self.local_skill_candidates(session,id).is_some_and(|ids|ids.iter().any(|s|s==skill_id)){return false;}
        if let Some(r)=self.local_skills.as_mut(){r.selected=Some(skill_id.into());true}else{false}
    }
    pub(crate) fn selected_local_skill_current(&mut self,session:&str,id:&str,skill_id:&str)->bool{
        self.local_skill_projection(session,id,None).is_some_and(|p|p.selected.as_deref()==Some(skill_id)&&p.ids.iter().any(|s|s==skill_id))
    }
    pub fn clear_local_skills(&mut self){self.local_skills=None;}
    pub(crate) fn clear_local_skills_for(&mut self,session:&str,id:&str)->bool{
        if self.local_skills.as_ref().is_some_and(|r|r.session==session&&r.id==id){self.clear_local_skills();true}else{false}
    }
    // Terminal saved token may be used for an explicit next composer submit,
    // but only after exact current receipt and selected conversation check.
    // Neither GET nor paint prepares a new intent.
    fn ready_id(&mut self,session:&str,id:&str)->Option<(String,nero_agent::session_scope::HttpSessionSnapshot)>{
        if self.has_pending_skill_receipt(){return None;}
        self.clear_local_skills();
        if self.ready.as_ref().is_some_and(|r|r.chosen.session==session&&r.chosen.id==id){
            if self.ready.as_ref().is_some_and(|r|r.attachment.is_some()){return None;}
            let snapshot=nero_agent::session_scope::snapshot_http_session(&self.home,session).ok();
            if let Some(snapshot)=snapshot.filter(|s|self.host.ready_intent_current(session,id,s)
                &&self.ready.as_ref().is_some_and(|r|r.expires>Instant::now())){
                if self.default_context_ready.as_ref().is_some_and(|(s,t)|s==session&&t==id){self.default_context_ready=None;}
                return Some((id.into(),snapshot));
            }
            self.ready=None;self.host.cancel(session,id);return None;
        }
        if !self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session==session&&a.chosen.id==id){return None;}
        let snapshot=nero_agent::session_scope::snapshot_http_session(&self.home,session).ok()?;
        if !self.saved_matches(session,id,&snapshot)||!self.prepare(session){return None;}
        let next=self.ready.as_ref()?.chosen.id.clone();
        if !self.host.ready_intent_current(session,&next,&snapshot){self.leave_view();return None;}
        Some((next,snapshot))
    }
    pub fn has_mode(&self)->bool{
        self.ready.is_some()||self.active.is_some()||self.retained_skill_receipt_pending()
    }
    /// Only an explicit owner mode selection prepares an intent. GET/paint
    /// projection never issues one. An unfinished old worker keeps exclusive
    /// ownership until the actual host poll has joined it.
    pub fn prepare(&mut self,session:&str)->bool{
        if self.busy()||self.retained_skill_receipt_pending()||self.destination().is_none(){return false;}
        self.leave_view();
        self.active=None;
        match self.host.issue(session){
            Ok(intent)=>{
                self.ready=Some(Ready{chosen:Chosen{session:session.into(),id:intent.id,destination:intent.destination},
                    expires:Instant::now()+Duration::from_secs(60),attachment:None});
                true
            }
            Err(_)=>false,
        }
    }
    pub fn start(&mut self,session:&str,id:&str,question:String)->bool{
        if self.default_context_ready.as_ref().is_some_and(|(s,t)|s==session&&t==id){return false;}
        let Some((resolved,_snapshot))=self.ready_id(session,id)else{return false;};let id=resolved.as_str();
        if self.destination().is_none()||self.active.is_some(){return false;}
        if !self.ready.as_ref().is_some_and(|r|r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now()&&r.attachment.is_none()){
            return false;
        }
        let Some(ready)=self.ready.take()else{return false;};
        if !matches!(self.with_skill_idle(|host|host.start(session,id,question)),Some(Ok(()))){
            self.host.cancel(session,id);
            return false;
        }
        self.active=Some(Running{chosen:ready.chosen,visible:true,write_capable:false,skill_create:false,skill_patch:false,selected_files:None});
        true
    }
    /// Convert only the exact ordinary Ready intent to a separately reviewed
    /// selected skill intent. No dispatch; old ordinary token is consumed.
    pub fn review_skill(&mut self,session:&str,id:&str,skill_id:&str,question:String)->bool{
        let Some((resolved,snapshot))=self.ready_id(session,id)else{return false;};let id=resolved.as_str();
        if self.destination().is_none()||self.active.is_some()||!self.ready.as_ref().is_some_and(|r|
            r.attachment.is_none()&&r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now()){return false;}
        let Some(ready)=self.ready.take()else{return false;};
        self.host.cancel(session,id);
        match self.host.issue_skill(session,skill_id,question){
            Ok(review)=>{
                // Never relabel an old question to the session generation
                // selected during the gap between cancellation and issue.
                if !self.host.skill_intent_current(session,&review.id,Some(&snapshot)){self.host.cancel(session,&review.id);return false;}
                // Retain only the selected projection, never raw grants.
                let chosen=Chosen{session:session.into(),id:review.id.clone(),destination:format!("{} · {}",review.destination,review.route)};
                self.ready=Some(Ready{chosen,attachment:Some(Attachment::Skill(Arc::new(review))),expires:Instant::now()+Duration::from_secs(60)});
                true
            }
            Err(_)=>{drop(ready);self.host.leave_view();false}
        }
    }
    pub fn decide_skill(&mut self,session:&str,id:&str,decision:ReviewDecision)->bool{
        if self.retained_skill_receipt_pending(){return false;}
        if self.destination().is_none()||self.active.is_some()||!self.ready.as_ref().is_some_and(|r|
            matches!(r.attachment,Some(Attachment::Skill(_)))&&r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now()){return false;}
        let Some(ready)=self.ready.take()else{return false;};
        if !matches!(self.with_skill_idle(|host|host.decide_skill(session,id,decision)),Some(Ok(()))){self.host.cancel(session,id);return false;}
        if decision==ReviewDecision::Approve{self.active=Some(Running{chosen:ready.chosen,visible:true,write_capable:false,skill_create:false,skill_patch:false,selected_files:None});}
        true
    }
    pub fn skill_review_current(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        let matches=self.ready.as_ref().is_some_and(|r|matches!(r.attachment,Some(Attachment::Skill(_)))&&r.chosen.session==session&&r.chosen.id==id);
        if !matches{return false;}
        let current=self.host.skill_intent_current(session,id,snapshot)
            &&self.ready.as_ref().is_some_and(|r|r.expires>Instant::now());
        if !current{self.ready=None;self.host.cancel(session,id);}
        current
    }
    /// Convert only an exact ordinary Ready to one selected project context.
    /// List contains only registered ready identifiers; no file enumeration.
    pub fn review_project_context(&mut self,session:&str,id:&str,project_id:&str,question:String)->bool{
        let Some((resolved,snapshot))=self.ready_id(session,id)else{return false;};let id=resolved.as_str();
        if self.destination().is_none()||self.active.is_some()||!self.ready.as_ref().is_some_and(|r|
            r.attachment.is_none()&&r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now())
            ||!self.project_ids().iter().any(|p|p==project_id){return false;}
        self.ready=None;self.host.cancel(session,id);
        match self.host.issue_project_context(session,project_id,question){
            Ok(review)=>{
                // Never relabel an old question to the session generation
                // selected during the gap between cancellation and issue.
                if !self.host.project_context_intent_current(session,&review.id,Some(&snapshot)){self.host.cancel(session,&review.id);return false;}
                let chosen=Chosen{session:session.into(),id:review.id.clone(),destination:format!("{} · {}",review.destination,review.route)};
                self.ready=Some(Ready{chosen,attachment:Some(Attachment::Project(Arc::new(review))),expires:Instant::now()+Duration::from_secs(60)});
                true
            }
            Err(_)=>{self.host.leave_view();false}
        }
    }
    pub fn decide_project_context(&mut self,session:&str,id:&str,decision:ReviewDecision)->bool{
        if self.retained_skill_receipt_pending(){return false;}
        if self.destination().is_none()||self.active.is_some()||!self.ready.as_ref().is_some_and(|r|
            matches!(r.attachment,Some(Attachment::Project(_)))&&r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now()){return false;}
        let Some(ready)=self.ready.take()else{return false;};
        if !matches!(self.with_skill_idle(|host|host.decide_project_context(session,id,decision)),Some(Ok(()))){self.host.cancel(session,id);return false;}
        if decision==ReviewDecision::Approve{self.active=Some(Running{chosen:ready.chosen,visible:true,write_capable:false,skill_create:false,skill_patch:false,selected_files:None});}
        true
    }
    pub fn project_context_review_current(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        if !self.ready.as_ref().is_some_and(|r|matches!(r.attachment,Some(Attachment::Project(_)))&&r.chosen.session==session&&r.chosen.id==id){return false;}
        let current=self.host.project_context_intent_current(session,id,snapshot)&&self.ready.as_ref().is_some_and(|r|r.expires>Instant::now());
        if !current{self.ready=None;self.host.cancel(session,id);}
        current
    }
    /// Convert only an exact ordinary Ready to one explicitly selected memory target.
    /// The fixed target selector does not read or enumerate either store.
    pub fn review_memory_context(&mut self,session:&str,id:&str,target:nero_config::curated_memory::Target,question:String)->bool{
        let Some((resolved,snapshot))=self.ready_id(session,id)else{return false;};let id=resolved.as_str();
        if self.destination().is_none()||self.active.is_some()||!self.ready.as_ref().is_some_and(|r|
            r.attachment.is_none()&&r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now())
            {return false;}
        self.ready=None;self.host.cancel(session,id);
        match self.host.issue_memory_context(session,target,question){
            Ok(review)=>{
                // Never relabel an old question to the session generation
                // selected during the gap between cancellation and issue.
                if !self.host.memory_context_intent_current(session,&review.id,Some(&snapshot)){self.host.cancel(session,&review.id);return false;}
                let chosen=Chosen{session:session.into(),id:review.id.clone(),destination:format!("{} · {}",review.destination,review.route)};
                self.ready=Some(Ready{chosen,attachment:Some(Attachment::Memory(Arc::new(review))),expires:Instant::now()+Duration::from_secs(60)});
                true
            }
            Err(_)=>{self.host.leave_view();false}
        }
    }
    pub fn decide_memory_context(&mut self,session:&str,id:&str,decision:ReviewDecision)->bool{
        if self.retained_skill_receipt_pending(){return false;}
        if self.destination().is_none()||self.active.is_some()||!self.ready.as_ref().is_some_and(|r|
            matches!(r.attachment,Some(Attachment::Memory(_)))&&r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now()){return false;}
        let Some(ready)=self.ready.take()else{return false;};
        if !matches!(self.with_skill_idle(|host|host.decide_memory_context(session,id,decision)),Some(Ok(()))){self.host.cancel(session,id);return false;}
        if decision==ReviewDecision::Approve{self.active=Some(Running{chosen:ready.chosen,visible:true,write_capable:false,skill_create:false,skill_patch:false,selected_files:None});}
        true
    }
    pub fn memory_context_review_current(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        if !self.ready.as_ref().is_some_and(|r|matches!(r.attachment,Some(Attachment::Memory(_)))&&r.chosen.session==session&&r.chosen.id==id){return false;}
        let current=self.host.memory_context_intent_current(session,id,snapshot)&&self.ready.as_ref().is_some_and(|r|r.expires>Instant::now());
        if !current{self.ready=None;self.host.cancel(session,id);}
        current
    }
    pub fn review_history(&mut self,session:&str,id:&str,question:String)->bool{
        if !self.history_enabled(){return false;}
        let Some((resolved,snapshot))=self.ready_id(session,id)else{return false;};let id=resolved.as_str();
        if self.active.is_some()||!self.ready.as_ref().is_some_and(|r|
            r.attachment.is_none()&&r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now()){return false;}
        self.ready=None;self.host.cancel(session,id);
        match self.host.issue_history(session,question){
            Ok(review)=>{
                // Never relabel an old question to the session generation
                // selected during the gap between cancellation and issue.
                if !self.host.history_intent_current(session,&review.id,Some(&snapshot)){self.host.cancel(session,&review.id);return false;}
                let chosen=Chosen{session:session.into(),id:review.id.clone(),destination:format!("{} · {}",review.destination,review.route)};
                self.ready=Some(Ready{chosen,attachment:Some(Attachment::History(Arc::new(review))),expires:Instant::now()+Duration::from_secs(60)});
                true
            }
            Err(_)=>{self.host.leave_view();false}
        }
    }
    pub fn decide_history(&mut self,session:&str,id:&str,decision:ReviewDecision)->bool{
        if self.retained_skill_receipt_pending(){return false;}
        if !self.history_enabled()||self.active.is_some()||!self.ready.as_ref().is_some_and(|r|
            matches!(r.attachment,Some(Attachment::History(_)))&&r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now()){return false;}
        let Some(ready)=self.ready.take()else{return false;};
        if !matches!(self.with_skill_idle(|host|host.decide_history(session,id,decision)),Some(Ok(()))){self.host.cancel(session,id);return false;}
        if decision==ReviewDecision::Approve{self.active=Some(Running{chosen:ready.chosen,visible:true,write_capable:false,skill_create:false,skill_patch:false,selected_files:None});}
        true
    }
    pub fn history_review_current(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        if !self.ready.as_ref().is_some_and(|r|matches!(r.attachment,Some(Attachment::History(_)))&&r.chosen.session==session&&r.chosen.id==id){return false;}
        let current=self.history_enabled()&&self.host.history_intent_current(session,id,snapshot)&&self.ready.as_ref().is_some_and(|r|r.expires>Instant::now());
        if !current{self.ready=None;self.host.cancel(session,id);}
        current
    }
    /// Convert only the exact ordinary Ready scope, using the same snapshot
    /// across replacement. No model call or local file body is read here.
    pub fn review_scoped(&mut self,session:&str,id:&str,project_id:&str,skills:Vec<String>,question:String,include_history:bool,memory_target:Option<nero_config::curated_memory::Target>)->bool{
        self.review_scoped_inner(session,id,project_id,skills,question,include_history,memory_target,None,None,None,None)
    }
    pub fn review_scoped_with_memory_add(&mut self,session:&str,id:&str,project_id:&str,skills:Vec<String>,question:String,include_history:bool,memory_target:Option<nero_config::curated_memory::Target>,write_target:nero_config::curated_memory::Target)->bool{
        if memory_target==Some(write_target)||self.has_pending_write_receipt(){return false;}
        self.review_scoped_inner(session,id,project_id,skills,question,include_history,memory_target,Some(write_target),None,None,None)
    }
    /// Held skill creation starts only from an explicitly selected current
    /// Ready (AgentDefault must be context-only), never a Saved token or
    /// a default ordinary-send ticket. No provider dispatch or write here.
    pub fn review_scoped_with_skill_create(&mut self,session:&str,id:&str,project_id:&str,skills:Vec<String>,question:String,
        include_history:bool,memory_target:Option<nero_config::curated_memory::Target>,name:String)->Option<Arc<ReviewedScopedIntent>>{
        use nero_config::local_model_setup::{conversation_mode_status,ConversationMode};
        if self.skill_inbox.is_none()||self.has_pending_write_receipt()
            ||!self.ready.as_ref().is_some_and(|r|r.chosen.session==session&&r.chosen.id==id&&r.attachment.is_none()){return None;}
        match conversation_mode_status(&self.home){
            Some(ConversationMode::OnDemand)=>{},
            Some(ConversationMode::AgentDefault) if self.default_context_ready_current(session,id)=>{},
            _=>return None,
        }
        if !self.review_scoped_inner(session,id,project_id,skills,question,include_history,memory_target,None,Some(name),None,None){return None;}
        let new_id=self.ready.as_ref()?.chosen.id.clone();
        self.skill_create_scope_review(session,&new_id,None)
    }
    /// Held only: exact selected root existing skill, explicit default
    /// Details entry, separate patch scope and proposal. No active surface.
    pub fn review_scoped_with_skill_patch(&mut self,session:&str,id:&str,project_id:&str,skills:Vec<String>,question:String,
        include_history:bool,memory_target:Option<nero_config::curated_memory::Target>,name:String)->Option<Arc<ReviewedScopedIntent>>{
        use nero_config::local_model_setup::{conversation_mode_status,ConversationMode};
        if self.skill_inbox.is_none()||self.has_pending_write_receipt()
            ||!self.ready.as_ref().is_some_and(|r|r.chosen.session==session&&r.chosen.id==id&&r.attachment.is_none())
            ||conversation_mode_status(&self.home)!=Some(ConversationMode::AgentDefault)
            ||!self.default_context_ready_current(session,id){return None;}
        if !self.review_scoped_inner(session,id,project_id,skills,question,include_history,memory_target,None,None,Some(name),None){return None;}
        let new_id=self.ready.as_ref()?.chosen.id.clone();
        self.skill_patch_scope_review(session,&new_id,None)
    }
    /// Held read-only scope, exact current AgentDefault Details entry.
    /// No generic mode/send or existing mutation attachment can issue this.
    pub fn review_scoped_selected_files(&mut self,session:&str,id:&str,project_id:&str,skills:Vec<String>,question:String,
        include_history:bool,memory_target:Option<nero_config::curated_memory::Target>,paths:Vec<String>)->Option<Arc<ReviewedScopedIntent>>{
        use nero_config::local_model_setup::{conversation_mode_status,ConversationMode};
        if self.skill_inbox.is_none()||self.has_pending_write_receipt()
            ||!self.ready.as_ref().is_some_and(|r|r.chosen.session==session&&r.chosen.id==id&&r.attachment.is_none())
            ||conversation_mode_status(&self.home)!=Some(ConversationMode::AgentDefault)
            ||!self.default_context_ready_current(session,id){return None;}
        if !self.review_scoped_inner(session,id,project_id,skills,question,include_history,memory_target,None,None,None,Some(paths)){return None;}
        let new_id=self.ready.as_ref()?.chosen.id.clone();
        self.selected_files_scope_review(session,&new_id,None)
    }
    fn review_scoped_inner(&mut self,session:&str,id:&str,project_id:&str,skills:Vec<String>,question:String,include_history:bool,memory_target:Option<nero_config::curated_memory::Target>,write_target:Option<nero_config::curated_memory::Target>,create_skill:Option<String>,patch_skill:Option<String>,selected_files:Option<Vec<String>>)->bool{
        if (include_history&&!self.history_enabled())||!self.project_ids().iter().any(|p|p==project_id){return false;}
        let Some((resolved,snapshot))=self.ready_id(session,id)else{return false;};let id=resolved.as_str();
        if self.destination().is_none()||self.active.is_some()||!self.ready.as_ref().is_some_and(|r|
            r.attachment.is_none()&&r.chosen.session==session&&r.chosen.id==id&&r.expires>Instant::now()){return false;}
        self.ready=None;self.host.cancel(session,id);
        match match (write_target,create_skill,patch_skill,selected_files){
            (None,None,None,Some(paths))=>self.host.issue_scoped_selected_files(session,project_id,skills,question,include_history,memory_target,paths),
            (None,None,Some(name),None)=>self.host.issue_scoped_with_skill_patch(session,project_id,skills,question,include_history,memory_target,name),
            (Some(target),None,None,None)=>self.host.issue_scoped_with_memory_add(session,project_id,skills,question,include_history,memory_target,target),
            (None,Some(name),None,None)=>self.host.issue_scoped_with_skill_create(session,project_id,skills,question,include_history,memory_target,name),
            (None,None,None,None)=>self.host.issue_scoped(session,project_id,skills,question,include_history,memory_target),
            _=>return false,
        }{
            Ok(review)=>{
                if !self.host.scoped_intent_current(session,&review.id,Some(&snapshot))
                    ||(include_history&&!self.history_enabled()){
                    self.host.cancel(session,&review.id);return false;
                }
                let chosen=Chosen{session:session.into(),id:review.id.clone(),destination:format!("{} · {}",review.destination,review.route)};
                self.ready=Some(Ready{chosen,attachment:Some(Attachment::Scoped(Arc::new(review))),expires:Instant::now()+Duration::from_secs(60)});
                true
            }
            Err(_)=>{self.host.leave_view();false}
        }
    }
    pub fn scoped_review_current(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        self.scoped_review_current_kind(session,id,snapshot,ScopedScopeKind::Ordinary)
    }
    fn scoped_review_current_kind(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>,kind:ScopedScopeKind)->bool{
        let Some(ready)=self.ready.as_ref().filter(|r|r.chosen.session==session&&r.chosen.id==id)else{return false;};
        let Some(Attachment::Scoped(review))=ready.attachment.as_ref()else{return false;};
        let actual=if review.create_skill.is_some(){ScopedScopeKind::Create}else if review.patch_skill.is_some(){ScopedScopeKind::Patch}else if review.selected_files.is_some(){ScopedScopeKind::SelectedFiles}else{ScopedScopeKind::Ordinary};
        if actual!=kind{return false;}
        let current=!self.retained_skill_receipt_pending()&&(review.history.is_none()||self.history_enabled())&&ready.expires>Instant::now()
            &&self.host.scoped_intent_current(session,id,snapshot);
        if !current{self.ready=None;self.host.cancel(session,id);}
        current
    }
    /// Dedicated literal scope projection for held creation. Generic scoped
    /// view/decision cannot display or grant an undisclosed create scope.
    pub fn skill_create_scope_review(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->Option<Arc<ReviewedScopedIntent>>{
        if self.skill_inbox.is_none()||!self.scoped_review_current_kind(session,id,snapshot,ScopedScopeKind::Create){return None;}
        let Some(Attachment::Scoped(review))=self.ready.as_ref()?.attachment.as_ref()else{return None;};
        Some(review.clone())
    }
    pub fn decide_skill_create_scope(&mut self,session:&str,id:&str,decision:ReviewDecision)->bool{
        if self.active.is_some()||self.has_pending_write_receipt()||self.skill_create_scope_review(session,id,None).is_none(){return false;}
        let Some(inbox)=self.skill_inbox.clone()else{return false;};
        if decision==ReviewDecision::Approve&&!inbox.reserve(id,SkillMutationKind::Create){return false;}
        let Some(ready)=self.ready.take()else{
            if decision==ReviewDecision::Approve{inbox.release_before_start(id,SkillMutationKind::Create);}
            return false;
        };
        if self.host.decide_scoped_skill_create_scope(session,id,decision).is_err(){
            // start_intent has no failure path after the worker is spawned
            // and installed. Only an observed refusal here releases reserve.
            if decision==ReviewDecision::Approve{inbox.release_before_start(id,SkillMutationKind::Create);}
            self.host.cancel(session,id);return false;
        }
        if decision==ReviewDecision::Approve{
            self.active=Some(Running{chosen:ready.chosen,visible:true,write_capable:false,skill_create:true,skill_patch:false,selected_files:None});
        }
        true
    }
    pub fn skill_patch_scope_review(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->Option<Arc<ReviewedScopedIntent>>{
        if self.skill_inbox.is_none()||!self.scoped_review_current_kind(session,id,snapshot,ScopedScopeKind::Patch){return None;}
        let Some(Attachment::Scoped(review))=self.ready.as_ref()?.attachment.as_ref()else{return None;};
        Some(review.clone())
    }
    pub fn decide_skill_patch_scope(&mut self,session:&str,id:&str,decision:ReviewDecision)->bool{
        if self.active.is_some()||self.has_pending_write_receipt()||self.skill_patch_scope_review(session,id,None).is_none(){return false;}
        let Some(inbox)=self.skill_inbox.clone()else{return false;};
        if decision==ReviewDecision::Approve&&!inbox.reserve(id,SkillMutationKind::Patch){return false;}
        let Some(ready)=self.ready.take()else{
            if decision==ReviewDecision::Approve{inbox.release_before_start(id,SkillMutationKind::Patch);}
            return false;
        };
        if self.host.decide_scoped_skill_patch_scope(session,id,decision).is_err(){
            if decision==ReviewDecision::Approve{inbox.release_before_start(id,SkillMutationKind::Patch);}
            self.host.cancel(session,id);return false;
        }
        if decision==ReviewDecision::Approve{self.active=Some(Running{chosen:ready.chosen,visible:true,write_capable:false,skill_create:false,skill_patch:true,selected_files:None});}
        true
    }
    pub fn selected_files_scope_review(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->Option<Arc<ReviewedScopedIntent>>{
        if self.skill_inbox.is_none()||!self.scoped_review_current_kind(session,id,snapshot,ScopedScopeKind::SelectedFiles){return None;}
        let Some(Attachment::Scoped(review))=self.ready.as_ref()?.attachment.as_ref()else{return None;};
        Some(review.clone())
    }
    pub fn decide_selected_files_scope(&mut self,session:&str,id:&str,decision:ReviewDecision)->bool{
        if self.active.is_some()||self.has_pending_write_receipt(){return false;}
        let Some(review)=self.selected_files_scope_review(session,id,None)else{return false;};
        let Some(files)=review.selected_files.clone()else{return false;};
        let selected_files=SelectedFilesTurn{files,skills:review.skills.clone()};
        let Some(ready)=self.ready.take()else{return false;};
        if !matches!(self.with_skill_idle(|host|host.decide_scoped_selected_files(session,id,decision)),Some(Ok(()))){
            self.host.cancel(session,id);return false;
        }
        if decision==ReviewDecision::Approve{
            self.active=Some(Running{chosen:ready.chosen,visible:true,write_capable:false,skill_create:false,skill_patch:false,selected_files:Some(selected_files)});
        }
        true
    }
    pub fn decide_scoped(&mut self,session:&str,id:&str,decision:ReviewDecision)->bool{
        if self.active.is_some()||self.retained_skill_receipt_pending()||!self.scoped_review_current(session,id,None){return false;}
        let Some(ready)=self.ready.take()else{return false;};
        let write_capable=matches!(&ready.attachment,Some(Attachment::Scoped(review)) if review.write_target.is_some());
        if write_capable&&self.memory_receipt.is_some(){self.host.cancel(session,id);return false;}
        if !matches!(self.with_skill_idle(|host|host.decide_scoped(session,id,decision)),Some(Ok(()))){self.host.cancel(session,id);return false;}
        if decision==ReviewDecision::Approve{self.active=Some(Running{chosen:ready.chosen,visible:true,write_capable,skill_create:false,skill_patch:false,selected_files:None});}
        true
    }
    pub fn scoped_tool_review_current(&mut self,session:&str,id:&str,review_id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session==session&&a.chosen.id==id&&a.selected_files.is_none())
            &&(!self.retained_skill_receipt_pending()||self.owns_active_skill_create(session,id)||self.owns_active_skill_patch(session,id))
            &&self.host.scoped_tool_review_current(session,id,review_id,snapshot)
    }
    pub fn decide_scoped_tool(&mut self,session:&str,id:&str,review_id:&str,decision:ReviewDecision)->bool{
        self.scoped_tool_review_current(session,id,review_id,None)&&self.host.decide_scoped_tool(session,id,review_id,decision)
    }
    fn selected_files_active(&self,session:&str,id:&str)->Option<&SelectedFilesTurn>{
        if self.retained_skill_receipt_pending(){return None;}
        self.active.as_ref().filter(|a|a.visible&&a.chosen.session==session&&a.chosen.id==id)?.selected_files.as_ref()
    }
    pub fn selected_files_tool_review(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->Option<ScopedReadReview>{
        self.selected_files_active(session,id)?;
        let review=self.host.scoped_tool_review(session,id)?;
        let scope=self.selected_files_active(session,id)?;
        let selected=match review.tool{
            "read_file"=>scope.files.iter().any(|f|f.path()==review.name),
            "skill_view"=>scope.skills.iter().any(|s|s==&review.name),
            _=>false,
        };
        (selected&&self.host.scoped_tool_review_current(session,id,&review.id,snapshot)).then_some(review)
    }
    pub fn selected_files_tool_review_current(&mut self,session:&str,id:&str,review_id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        self.selected_files_tool_review(session,id,snapshot).is_some_and(|r|r.id==review_id)
    }
    pub fn decide_selected_files_tool(&mut self,session:&str,id:&str,review_id:&str,decision:ReviewDecision)->bool{
        self.selected_files_tool_review_current(session,id,review_id,None)
            &&matches!(self.with_skill_idle(|host|host.decide_scoped_tool(session,id,review_id,decision)),Some(true))
    }
    pub fn selected_files_view(&mut self,session:&str)->Option<HeldSelectedFilesView>{
        // Ordinary view owns navigation/cancellation and never exposes the
        // held selected-files body or scope as a generic approval.
        self.view(session);
        if let Some(id)=self.ready.as_ref().filter(|r|r.chosen.session==session).map(|r|r.chosen.id.clone()){
            let review=self.selected_files_scope_review(session,&id,None)?;
            return Some(HeldSelectedFilesView::Scope{review,session:session.into(),expires:self.ready.as_ref()?.expires});
        }
        let id=self.active.as_ref()?.chosen.id.clone();
        let destination=self.active.as_ref()?.chosen.destination.clone();
        let review=self.selected_files_tool_review(session,&id,None)?;
        let files=self.selected_files_active(session,&id)?.files.clone();
        Some(HeldSelectedFilesView::Read{id,destination,review,files})
    }
    pub fn scoped_memory_write_review_current(&mut self,session:&str,id:&str,review_id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        self.active.as_ref().is_some_and(|a|a.visible&&a.write_capable&&a.chosen.session==session&&a.chosen.id==id)
            &&self.host.scoped_memory_write_review_current(session,id,review_id,snapshot)
    }
    pub fn decide_scoped_memory_write(&mut self,session:&str,id:&str,review_id:&str,decision:ReviewDecision)->bool{
        self.active.as_ref().is_some_and(|a|a.visible&&a.write_capable&&a.chosen.session==session&&a.chosen.id==id)
            &&self.host.decide_scoped_memory_write(session,id,review_id,decision)
    }
    /// Exact literal proposal available only for the selected visible active
    /// skill-create worker; no generic/read/memory approval can use this ID.
    /// Exact currently visible reservation ownership for a held surface's
    /// own continuation admission. This is not a read/write grant; the
    /// actual typed scoped read review still checks host and broker scope.
    pub fn owns_active_skill_create(&self,session:&str,id:&str)->bool{
        self.active.as_ref().is_some_and(|a|a.visible&&a.skill_create&&a.chosen.session==session&&a.chosen.id==id)
            &&self.skill_inbox.as_ref().is_some_and(|inbox|inbox.owns_pending(id,SkillMutationKind::Create))
    }
    pub fn scoped_skill_create_review(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->Option<ScopedSkillCreateReview>{
        if !self.owns_active_skill_create(session,id){return None;}
        let review=self.host.scoped_skill_create_review(session,id)?;
        self.host.scoped_skill_create_review_current(session,id,&review.id,snapshot).then_some(review)
    }
    pub fn scoped_skill_create_review_current(&mut self,session:&str,id:&str,review_id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        self.owns_active_skill_create(session,id)
            &&self.host.scoped_skill_create_review_current(session,id,review_id,snapshot)
    }
    pub fn decide_scoped_skill_create(&mut self,session:&str,id:&str,review_id:&str,decision:ReviewDecision)->bool{
        self.scoped_skill_create_review_current(session,id,review_id,None)&&self.host.decide_scoped_skill_create(session,id,review_id,decision)
    }
    pub fn owns_active_skill_patch(&self,session:&str,id:&str)->bool{
        self.active.as_ref().is_some_and(|a|a.visible&&a.skill_patch&&a.chosen.session==session&&a.chosen.id==id)
            &&self.skill_inbox.as_ref().is_some_and(|inbox|inbox.owns_pending(id,SkillMutationKind::Patch))
    }
    pub fn scoped_skill_patch_review(&mut self,session:&str,id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->Option<ScopedSkillPatchReview>{
        if !self.owns_active_skill_patch(session,id){return None;}
        let review=self.host.scoped_skill_patch_review(session,id)?;
        self.host.scoped_skill_patch_review_current(session,id,&review.id,snapshot).then_some(review)
    }
    pub fn scoped_skill_patch_review_current(&mut self,session:&str,id:&str,review_id:&str,snapshot:Option<&nero_agent::session_scope::HttpSessionSnapshot>)->bool{
        self.owns_active_skill_patch(session,id)&&self.host.scoped_skill_patch_review_current(session,id,review_id,snapshot)
    }
    pub fn decide_scoped_skill_patch(&mut self,session:&str,id:&str,review_id:&str,decision:ReviewDecision)->bool{
        self.scoped_skill_patch_review_current(session,id,review_id,None)&&self.host.decide_scoped_skill_patch(session,id,review_id,decision)
    }
    /// Dedicated held view; call the regular view first to enforce existing
    /// navigation/cancellation checks, then expose only an exact typed patch.
    pub fn skill_patch_view(&mut self,session:&str)->Option<HeldSkillPatchView>{
        self.view(session);
        if let Some(id)=self.ready.as_ref().filter(|r|r.chosen.session==session).map(|r|r.chosen.id.clone()){
            let review=self.skill_patch_scope_review(session,&id,None)?;
            return Some(HeldSkillPatchView::Scope{review,session:session.into(),expires:self.ready.as_ref()?.expires});
        }
        let chosen=self.active.as_ref()?.chosen.id.clone();
        let destination=self.active.as_ref()?.chosen.destination.clone();
        let review=self.scoped_skill_patch_review(session,&chosen,None)?;
        Some(HeldSkillPatchView::Proposal{id:chosen,destination,review})
    }
    pub fn skill_patch_receipt(&mut self)->Option<ScopedSkillReceiptProjection>{
        self.busy();self.skill_inbox.as_ref()?.patch_projection(&self.home)
    }
    pub fn acknowledge_skill_patch_receipt(&mut self,id:&str)->bool{
        self.busy();
        if !self.skill_inbox.as_ref().is_some_and(|inbox|inbox.acknowledge_patch(&self.home,id)){return false;}
        if self.active.as_ref().is_some_and(|active|active.chosen.id==id&&!active.skill_patch){
            self.leave_view();self.active=None;
        }
        true
    }
    pub fn skill_receipt(&mut self)->Option<ScopedSkillReceiptProjection>{
        self.busy();self.skill_inbox.as_ref()?.projection(&self.home)
    }
    pub fn acknowledge_skill_receipt(&mut self,id:&str)->bool{
        self.busy();self.skill_inbox.as_ref().is_some_and(|inbox|inbox.acknowledge(&self.home,id))
    }
    fn retained_skill_receipt_pending(&self)->bool{
        self.skill_inbox.as_ref().is_some_and(SkillCreateReceiptInbox::blocked)
            ||self.active.as_ref().is_some_and(|a|a.skill_create||a.skill_patch)
    }
    pub fn has_pending_skill_receipt(&mut self)->bool{
        self.busy();self.retained_skill_receipt_pending()
    }
    fn retained_write_receipt_pending(&self)->bool{
        self.retained_memory_receipt_pending()||self.retained_skill_receipt_pending()
    }
    pub fn has_pending_write_receipt(&mut self)->bool{
        self.busy();self.retained_write_receipt_pending()
    }
    /// Joined, historical outcome; independent of current chat and provider.
    pub fn memory_receipt(&mut self)->Option<ScopedMemoryReceiptProjection>{
        self.busy();self.memory_receipt.as_ref()?.for_profile(&self.home)
    }
    fn retained_memory_receipt_pending(&self)->bool{
        self.memory_receipt.is_some()||self.active.as_ref().is_some_and(|a|a.write_capable)
    }
    pub fn has_pending_memory_receipt(&mut self)->bool{
        self.busy();self.retained_memory_receipt_pending()
    }
    pub fn acknowledge_memory_receipt(&mut self,id:&str)->bool{
        if self.memory_receipt().is_some_and(|r|r.id==id){self.memory_receipt=None;true}else{false}
    }
    /// Only transfers opaque joined evidence; callers must retain it until
    /// explicit acknowledgement in the same physical profile.
    pub fn take_memory_receipt(&mut self)->Option<ScopedMemoryTerminalReceipt>{
        self.busy();self.memory_receipt.take()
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
        self.clear_local_skills_for(session,id);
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
        #[cfg(unix)] {self.pending_context_preference=None;}
        self.default_context_entry=None;self.default_context_ready=None;self.default_session=None;self.clear_local_skills();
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
        #[cfg(unix)] self.prune_context_preference(None);
        let Some(active)=self.active.as_ref()else{return false;};
        match self.host.poll(&active.chosen.session,&active.chosen.id){
            Ok(status) if Self::terminal(&status)=>{
                if active.write_capable{
                    if self.memory_receipt.is_some(){return true;}
                    let Some(receipt)=self.host.take_scoped_memory_receipt(&active.chosen.session,&active.chosen.id)else{return true;};
                    self.memory_receipt=Some(receipt);
                }
                if active.skill_create{
                    let Some(inbox)=self.skill_inbox.as_ref()else{return true;};
                    let Some(receipt)=self.host.take_scoped_skill_receipt(&active.chosen.session,&active.chosen.id)else{return true;};
                    inbox.complete(SkillMutationReceipt::Create(receipt));
                }
                if active.skill_patch{
                    let Some(inbox)=self.skill_inbox.as_ref()else{return true;};
                    let Some(receipt)=self.host.take_scoped_skill_patch_receipt(&active.chosen.session,&active.chosen.id)else{return true;};
                    inbox.complete(SkillMutationReceipt::Patch(receipt));
                }
                if !active.visible{self.active=None;}else if let Some(a)=self.active.as_mut(){a.write_capable=false;a.skill_create=false;a.skill_patch=false;}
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
        #[cfg(unix)] self.prune_context_preference(Some(session));
        if self.default_session.as_deref().is_some_and(|selected|selected!=session){self.leave_view();}
        if self.destination().is_none()
            ||self.ready.as_ref().is_some_and(|r|r.chosen.session!=session)
            ||self.active.as_ref().is_some_and(|a|a.visible&&a.chosen.session!=session){
            self.leave_view();
        }
        if self.ready.as_ref().is_some_and(|r|r.expires<=Instant::now()){
            self.clear_local_skills();self.ready=None;self.host.leave_view();
        }
        if let Some(id)=self.ready.as_ref().filter(|r|matches!(r.attachment,Some(Attachment::Skill(_)))).map(|r|r.chosen.id.clone()){
            if !self.skill_review_current(session,&id,None){return None;}
        }
        if let Some(id)=self.ready.as_ref().filter(|r|matches!(r.attachment,Some(Attachment::Project(_)))).map(|r|r.chosen.id.clone()){
            if !self.project_context_review_current(session,&id,None){return None;}
        }
        if let Some(id)=self.ready.as_ref().filter(|r|matches!(r.attachment,Some(Attachment::Memory(_)))).map(|r|r.chosen.id.clone()){
            if !self.memory_context_review_current(session,&id,None){return None;}
        }
        if let Some(id)=self.ready.as_ref().filter(|r|matches!(r.attachment,Some(Attachment::History(_)))).map(|r|r.chosen.id.clone()){
            if !self.history_review_current(session,&id,None){return None;}
        }
        #[cfg(unix)]
        if let Some(id)=self.ready.as_ref().filter(|r|matches!(r.attachment,Some(Attachment::ProfileHistory(_)))).map(|r|r.chosen.id.clone()){
            if !self.profile_history_review_current(session,&id,None){return None;}
        }
        if let Some((id,skill_create,skill_patch,selected_files))=self.ready.as_ref().and_then(|r|match r.attachment.as_ref(){
            Some(Attachment::Scoped(review))=>Some((r.chosen.id.clone(),review.create_skill.is_some(),review.patch_skill.is_some(),review.selected_files.is_some())),_=>None,
        }){
            if selected_files{
                self.selected_files_scope_review(session,&id,None)?;
            }else if skill_patch{
                self.skill_patch_scope_review(session,&id,None)?;
            }else if skill_create{
                self.skill_create_scope_review(session,&id,None)?;
            }else if !self.scoped_review_current(session,&id,None){return None;}
        }
        if let Some(r)=self.ready.as_ref(){
            return Some(match r.attachment.as_ref(){
                Some(Attachment::Skill(review))=>AgentView::SkillReview{review:review.clone(),session:r.chosen.session.clone(),expires:r.expires},
                Some(Attachment::Project(review))=>AgentView::ProjectContextReview{review:review.clone(),session:r.chosen.session.clone(),expires:r.expires},
                Some(Attachment::Memory(review))=>AgentView::MemoryContextReview{review:review.clone(),session:r.chosen.session.clone(),expires:r.expires},
                Some(Attachment::History(review))=>AgentView::HistoryReview{review:review.clone(),session:r.chosen.session.clone(),expires:r.expires},
                #[cfg(unix)]
                Some(Attachment::ProfileHistory(review))=>AgentView::ProfileHistoryReview{review:review.clone(),session:r.chosen.session.clone(),expires:r.expires},
                Some(Attachment::Scoped(review)) if review.selected_files.is_some()=>AgentView::SelectedFilesScopeReview{review:review.clone(),session:r.chosen.session.clone(),expires:r.expires},
                Some(Attachment::Scoped(review)) if review.patch_skill.is_some()=>AgentView::ScopedSkillPatchScopeReview{review:review.clone(),session:r.chosen.session.clone(),expires:r.expires},
                Some(Attachment::Scoped(review)) if review.create_skill.is_some()=>AgentView::ScopedSkillCreateScopeReview{review:review.clone(),session:r.chosen.session.clone(),expires:r.expires},
                Some(Attachment::Scoped(review))=>AgentView::ScopedScopeReview{review:review.clone(),session:r.chosen.session.clone(),expires:r.expires},
                None=>AgentView::Ready{id:r.chosen.id.clone(),destination:r.chosen.destination.clone(),project_ids:self.project_ids(),history_enabled:self.history_enabled()},
            });
        }
        let active=self.active.as_ref()?;
        if !active.visible{
            return self.busy().then_some(AgentView::ClosingPrior);
        }
        let id=active.chosen.id.clone();
        let destination=active.chosen.destination.clone();
        match self.host.poll(session,&id){
            Ok(ReviewedAgentStatus::Running)=>{
                if active.selected_files.is_some(){
                    if let Some(review)=self.selected_files_tool_review(session,&id,None){
                        if let Some(scope)=self.selected_files_active(session,&id){
                            return Some(AgentView::SelectedFilesToolReview{id,destination,review,files:scope.files.clone()});
                        }
                    }
                    return Some(AgentView::Running{id,destination});
                }
                if self.owns_active_skill_patch(session,&id){
                    if let Some(review)=self.host.scoped_skill_patch_review(session,&id).filter(|r|self.host.scoped_skill_patch_review_current(session,&id,&r.id,None)){return Some(AgentView::ScopedSkillPatchReview{id,destination,review});}
                }
                if self.owns_active_skill_create(session,&id){
                    if let Some(review)=self.host.scoped_skill_create_review(session,&id).filter(|r|self.host.scoped_skill_create_review_current(session,&id,&r.id,None)){
                        return Some(AgentView::ScopedSkillCreateReview{id,destination,review});
                    }
                }
                if let Some(review)=self.host.scoped_memory_write_review(session,&id).filter(|r|self.host.scoped_memory_write_review_current(session,&id,&r.id,None)){
                    return Some(AgentView::ScopedMemoryWriteReview{id,destination,review});
                }
                match self.host.scoped_tool_review(session,&id){
                    Some(review) if self.host.scoped_tool_review_current(session,&id,&review.id,None)=>Some(AgentView::ScopedToolReview{id,destination,review}),
                    _=>Some(AgentView::Running{id,destination}),
                }
            },
            Ok(ReviewedAgentStatus::Review(review))=>Some(AgentView::Review{id,destination,review}),
            Ok(ReviewedAgentStatus::Cancelling)=>Some(AgentView::Cancelling{id}),
            Ok(ReviewedAgentStatus::Saved{message_count})=>Some(AgentView::Saved{id,message_count,destination,project_ids:self.project_ids(),history_enabled:self.history_enabled()}),
            Ok(ReviewedAgentStatus::Failed(_))=>Some(AgentView::Failed{id}),
            Err(_)=>Some(AgentView::ClosingPrior),
        }
    }
}

impl Drop for ReviewedAgentUi{
    fn drop(&mut self){
        if let Some(active)=self.active.as_ref().filter(|a|a.skill_create||a.skill_patch){
            if let Some(inbox)=self.skill_inbox.as_ref(){
                if active.skill_patch{
                    if let Some(receipt)=self.host.close_and_take_skill_patch_receipt(&active.chosen.session,&active.chosen.id){
                        inbox.complete(SkillMutationReceipt::Patch(receipt));
                    }
                }else if let Some(receipt)=self.host.close_and_take_skill_receipt(&active.chosen.session,&active.chosen.id){
                    inbox.complete(SkillMutationReceipt::Create(receipt));
                }
                // If exact join/transfer cannot be observed, reservation
                // remains blocked. Never silently discard/auto-ack it.
            }
        }
    }
}

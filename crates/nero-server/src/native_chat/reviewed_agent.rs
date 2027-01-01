//! Shared native host for the real bounded AgentLoop adapter. Deliberately
//! unconnected to UI/routes until independent review and acceptance.
//! Explicit selected-profile opt-in, literal unauthenticated loopback,
//! one intent/worker, exact existing native SQLite turn claim, exact broker
//! review, and atomic claim + history CAS persistence. No ambient routes.
use super::*;
use futures::stream::BoxStream;
use nero_agent::{
    approval_broker::{ApprovalBroker, ApprovalReview, ReviewDecision},
    host_reviewed_agent::{ReviewedProjectAgent, SelectedSkillReview, ApprovedSkillContext,
        ProjectContextReview, ApprovedProjectContext, ReviewedSkillCompletion, ReviewedProjectContextCompletion,
        MemoryContextReview, ApprovedMemoryContext, ReviewedMemoryContextCompletion},
    session_scope::{append_claimed_http_agent_result_with_receipt,CommittedHttpAgentResult},
    InterruptController,
};
use nero_core::{
    AgentError, FunctionCall, LlmProvider, LlmResponse, Message, MessageRole, StreamChunk,
    ToolCall, ToolSchema,
};

const INTENT_TTL: Duration = Duration::from_secs(60);
const WORKER_TTL: Duration = Duration::from_secs(80);
const RESPONSE_LIMIT: usize = 64 * 1024;
fn rejected() -> AgentError {
    AgentError::LlmApi("Reviewed local provider response unavailable.".into())
}

pub(super) fn local_provider_config(
    config: &GatewayConfig,
) -> Result<TextProvider<'_>, ChatFailure> {
    let bound = nero_config::reviewed_local::reviewed_local_destination(config)
        .ok_or_else(ChatFailure::unavailable)?;
    let selected = provider(config).ok_or_else(ChatFailure::unavailable)?;
    if selected.route != bound.route || selected.model != bound.model
        || selected.url.as_str() != bound.endpoint
        || selected.stream || selected.key_spec.is_some()
    {
        return Err(ChatFailure::unavailable());
    }
    Ok(selected)
}

struct Guard {
    context: NativeTextContext,
    ticket: Ticket,
    claim: Claim,
    interrupt: InterruptController,
}
impl Guard {
    fn verify(&self) -> Result<HttpSessionSnapshot, ChatFailure> {
        if self.interrupt.is_interrupted() || Instant::now() >= self.ticket.expires {
            return Err(ChatFailure::conflict());
        }
        self.context.stamp()?;
        local_provider_config(&self.context.config)?;
        self.claim.still_owned()?;
        verify_snapshot(&self.ticket)
    }
}
struct LoopbackProvider {
    guard: Arc<Guard>,
}
#[async_trait::async_trait]
impl LlmProvider for LoopbackProvider {
    fn reviewed_local_destination(&self) -> Option<(String, String)> {
        self.guard.verify().ok()?;
        let selected = local_provider_config(&self.guard.context.config).ok()?;
        Some((selected.route, selected.url.to_string()))
    }

    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        _: Option<f64>,
        model: Option<&str>,
        extra: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.guard.verify().map_err(|_| rejected())?;
        let config = local_provider_config(&self.guard.context.config).map_err(|_| rejected())?;
        if model != Some(config.model.as_str())
            || extra.is_some()
            || max_tokens != Some(1024)
            || tools.len() != 1
            || tools[0].name != "project_summary"
        {
            return Err(rejected());
        }
        let wire:Vec<Value>=messages.iter().map(|m|match m.role{
            MessageRole::System=>json!({"role":"system","content":m.content}),
            MessageRole::User=>json!({"role":"user","content":m.content}),
            MessageRole::Assistant=>json!({"role":"assistant","content":m.content,"tool_calls":m.tool_calls.as_ref().map(|calls|calls.iter().map(|c|json!({"id":c.id,"type":"function","function":{"name":c.function.name,"arguments":c.function.arguments}})).collect::<Vec<_>>())}),
            MessageRole::Tool=>json!({"role":"tool","content":m.content,"tool_call_id":m.tool_call_id}),
        }).collect();
        let body = json!({"model":config.model,"stream":false,"max_tokens":config.max_tokens.min(1024),"messages":wire,
            "tools":[{"type":"function","function":{"name":tools[0].name,"description":tools[0].description,"parameters":tools[0].parameters}}]});
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| rejected())?;
        self.guard.verify().map_err(|_| rejected())?;
        let response = client
            .post(config.url.clone())
            .json(&body)
            .send()
            .await
            .map_err(|_| rejected())?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|n| n > RESPONSE_LIMIT as u64)
            || response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(';').next())
                .map(str::trim)
                != Some("application/json")
        {
            return Err(rejected());
        }
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(next) = stream.next().await {
            let chunk = next.map_err(|_| rejected())?;
            if bytes.len().saturating_add(chunk.len()) > RESPONSE_LIMIT {
                return Err(rejected());
            }
            bytes.extend_from_slice(&chunk);
        }
        self.guard.verify().map_err(|_| rejected())?;
        parse_response(&bytes, &config.model)
    }
    fn chat_completion_stream(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        Box::pin(futures::stream::once(async { Err(rejected()) }))
    }
}
fn parse_response(bytes: &[u8], model: &str) -> Result<LlmResponse, AgentError> {
    let UniqueJson(root) = serde_json::from_slice(bytes).map_err(|_| rejected())?;
    if root.get("model").and_then(Value::as_str) != Some(model) {
        return Err(rejected());
    }
    let choice = root
        .get("choices")
        .and_then(Value::as_array)
        .filter(|a| a.len() == 1)
        .and_then(|a| a.first())
        .ok_or_else(rejected)?;
    if choice.get("index").and_then(Value::as_u64) != Some(0) {
        return Err(rejected());
    }
    let finish = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .ok_or_else(rejected)?;
    let msg = choice.get("message").ok_or_else(rejected)?;
    if msg.get("role").and_then(Value::as_str) != Some("assistant")
        || ["function_call", "reasoning_content", "refusal"]
            .iter()
            .any(|name| msg.get(*name).is_some_and(|v| !v.is_null()))
    {
        return Err(rejected());
    }
    let message = match finish {
        "stop"
            if msg
                .get("tool_calls")
                .is_none_or(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty)) =>
        {
            let text = msg
                .get("content")
                .and_then(Value::as_str)
                .filter(|s| valid_text(s, 16 * 1024))
                .ok_or_else(rejected)?;
            Message::assistant(text)
        }
        "tool_calls"
            if msg
                .get("content")
                .is_none_or(|v| v.is_null() || v.as_str() == Some("")) =>
        {
            let call = msg
                .get("tool_calls")
                .and_then(Value::as_array)
                .filter(|a| a.len() == 1)
                .and_then(|a| a.first())
                .ok_or_else(rejected)?;
            if call.get("type").and_then(Value::as_str) != Some("function") {
                return Err(rejected());
            }
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(rejected)?;
            let function = call.get("function").ok_or_else(rejected)?;
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(rejected)?;
            let args = function
                .get("arguments")
                .and_then(Value::as_str)
                .ok_or_else(rejected)?;
            if id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                || name != "project_summary"
                || args.trim() != "{}"
            {
                return Err(rejected());
            }
            Message::assistant_with_tool_calls(
                None,
                vec![ToolCall {
                    id: id.into(),
                    function: FunctionCall {
                        name: name.into(),
                        arguments: args.into(),
                    },
                }],
            )
        }
        _ => return Err(rejected()),
    };
    Ok(LlmResponse {
        message,
        usage: None,
        model: model.into(),
        finish_reason: Some(finish.into()),
    })
}

/// Owner-only proposal; token is scoped to the exact selected session and
/// one configured destination. Caller should display that destination and
/// the explicit user question before starting. No hidden history is sent.
pub struct ReviewedIntent {
    pub id: String,
    pub destination: String,
}
/// Exact owner-visible portable prompt review. May contain owner-selected
/// private text; do not log, serialize globally, or display outside the
/// selected local conversation. The model may echo this body in its answer.
pub struct ReviewedSkillIntent {
    pub id: String,
    pub skill_id: String,
    pub revision: String,
    pub declared_version: Option<String>,
    pub body: String,
    pub question: String,
    pub route: String,
    pub destination: String,
}
struct SkillIntent {
    review: SelectedSkillReview,
    question: String,
}
/// Owner-local exact project context projection. Never log or expose outside
/// the current selected conversation/intent. Model may echo body in its reply.
pub struct ReviewedProjectContextIntent {
    pub id: String,
    pub project_id: String,
    pub folder: PathBuf,
    pub filename: String,
    pub revision: String,
    pub body: String,
    pub question: String,
    pub route: String,
    pub destination: String,
}
/// Owner-only exact memory projection. Never log or persist this projection.
/// The selected local model may echo approved notes into its saved answer.
pub struct ReviewedMemoryContextIntent {
    pub id: String,
    pub target: nero_config::curated_memory::Target,
    pub revision: String,
    pub body: String,
    pub question: String,
    pub route: String,
    pub destination: String,
}
enum IntentAttachment {
    Skill(SkillIntent),
    Project(ProjectContextReview),
    Memory(MemoryContextReview),
}
enum ApprovedAttachment {
    Skill(ApprovedSkillContext),
    Project(ApprovedProjectContext),
    Memory(ApprovedMemoryContext),
}
enum TurnCompletion {
    Skill(ReviewedSkillCompletion),
    Project(ReviewedProjectContextCompletion),
    Memory(ReviewedMemoryContextCompletion),
}
impl TurnCompletion {
    fn still_current(&self) -> bool {
        match self {Self::Skill(c)=>c.still_current(),Self::Project(c)=>c.still_current(),Self::Memory(c)=>c.still_current()}
    }
}
struct Intent {
    id: String,
    session: String,
    identity: SessionDbIdentity,
    revision: [u8; 32],
    expires: Instant,
    attachment: Option<IntentAttachment>,
}
struct CommitState {
    cancelled: bool,
    committed: bool,
}
struct Active {
    id: String,
    session: String,
    interrupt: InterruptController,
    broker: Arc<ApprovalBroker>,
    commit: Arc<Mutex<CommitState>>,
    worker: Option<std::thread::JoinHandle<Result<CommittedHttpAgentResult, ChatFailure>>>,
    result: Option<Result<CommittedHttpAgentResult, ChatFailure>>,
}
impl Active {
    fn cancel(&self) -> bool {
        let Ok(mut commit) = self.commit.lock() else {
            return false;
        };
        if commit.committed || commit.cancelled {
            return false;
        }
        commit.cancelled = true;
        self.interrupt.interrupt(None);
        self.broker.cancel_all();
        true
    }
    fn reap(&mut self) {
        if self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            self.result = Some(
                self.worker
                    .take()
                    .expect("checked worker")
                    .join()
                    .unwrap_or_else(|_| Err(ChatFailure::conflict())),
            );
        }
    }
}
#[derive(Default)]
struct HostState {
    closed: bool,
    intent: Option<Intent>,
    active: Option<Active>,
}
pub enum ReviewedAgentStatus {
    Running,
    Review(ApprovalReview),
    Cancelling,
    Saved { message_count: usize },
    Failed(ChatFailure),
}

/// The same owned host API is intended for web and desktop. No route or GUI
/// currently creates it. A worker owns its runtime and claim through finish;
/// polling only joins finished threads. Close cancels and joins on Drop.
pub struct NativeReviewedAgentHost {
    context: NativeTextContext,
    state: Mutex<HostState>,
}
impl NativeReviewedAgentHost {
    #[cfg(unix)]
    pub fn open(home: PathBuf) -> Result<Self, ChatFailure> {
        let context = NativeTextContext::load_explicit_profile(home, false, true)?;
        local_provider_config(&context.config)?;
        Ok(Self {
            context,
            state: Mutex::new(HostState::default()),
        })
    }
    #[cfg(not(unix))]
    pub fn open(_: PathBuf) -> Result<Self, ChatFailure> {
        Err(ChatFailure::unavailable())
    }
    pub fn for_listener(home: PathBuf, loaded: &GatewayConfig) -> Result<Self, ChatFailure> {
        let host = Self::open(home)?;
        let current = local_provider_config(&host.context.config)?;
        let previous = local_provider_config(loaded)?;
        if !current.same_destination(&previous) || host.context.config.approval != loaded.approval {
            return Err(ChatFailure::reload_required());
        }
        host.context.stamp()?;
        Ok(host)
    }
    /// Current safe display only. No intent, session read or provider call.
    pub fn destination(&self) -> Option<String> {
        self.context.stamp().ok()?;
        let selected=local_provider_config(&self.context.config).ok()?;
        if self.state.lock().ok()?.closed{return None;}
        Some(format!("{} · {}",selected.url.origin().ascii_serialization(),selected.route))
    }
    pub fn issue(&self, session: &str) -> Result<ReviewedIntent, ChatFailure> {
        self.issue_inner(session, None)
    }

    /// Review the exact user-selected canonical skill and exact question.
    /// No provider dispatch, turn claim or broad skill inventory occurs here.
    /// Caller must show every field, including literal body and destination,
    /// then send the owner's separate one-use decision.
    pub fn issue_skill(&self, session: &str, skill_id: &str, question: String)
        -> Result<ReviewedSkillIntent, ChatFailure> {
        if !valid_text(&question, MAX_PROMPT_BYTES) {
            return Err(ChatFailure::bad("Enter a bounded non-empty question."));
        }
        self.context.stamp()?;
        let review = SelectedSkillReview::prepare(self.context.home.clone(), session.into(), skill_id)
            .map_err(|_| ChatFailure::unavailable())?;
        let mut projection = ReviewedSkillIntent {
            id: String::new(), skill_id: review.id().into(), revision: review.revision().into(),
            declared_version: review.declared_version().map(str::to_owned),
            body: review.body().into(), question: question.clone(), route: review.route().into(),
            destination: review.destination().into(),
        };
        let issued = self.issue_inner(session, Some(IntentAttachment::Skill(SkillIntent { review, question })))?;
        projection.id = issued.id;
        Ok(projection)
    }

    /// Prepare owner review of only the first fixed candidate in the exact
    /// registered project. No provider call, directory scan or claim occurs.
    /// UI must show all fields literally and revalidate immediately at render.
    pub fn issue_project_context(&self,session:&str,project_id:&str,question:String)
        ->Result<ReviewedProjectContextIntent,ChatFailure> {
        if !valid_text(&question,MAX_PROMPT_BYTES) {
            return Err(ChatFailure::bad("Enter a bounded non-empty question."));
        }
        self.context.stamp()?;
        let review=ProjectContextReview::prepare(self.context.home.clone(),session.into(),project_id,question)
            .map_err(|_|ChatFailure::unavailable())?;
        let mut projection=ReviewedProjectContextIntent {
            id:String::new(),project_id:review.project_id().into(),folder:review.folder().to_owned(),
            filename:review.filename().into(),revision:review.revision().into(),body:review.body().into(),
            question:review.question().into(),route:review.route().into(),destination:review.destination().into(),
        };
        let issued=self.issue_inner(session,Some(IntentAttachment::Project(review)))?;
        projection.id=issued.id;
        if !self.project_context_intent_current(session,&projection.id,None) {
            self.cancel(session,&projection.id);
            return Err(ChatFailure::conflict());
        }
        Ok(projection)
    }

    /// Owner-local projection validity; no new intent, context or authority
    /// returned. Bind exact current render snapshot, reject changed project,
    /// higher-priority candidate, context bytes, session or configuration.
    pub fn project_context_intent_current(&self,session:&str,id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool {
        if self.context.stamp().is_err(){return false;}
        let Ok(state)=self.state.lock()else{return false;};
        if state.closed||state.active.is_some(){return false;}
        let Some(intent)=state.intent.as_ref().filter(|i|i.session==session&&i.id==id&&i.expires>Instant::now())else{return false;};
        let Some(IntentAttachment::Project(review))=intent.attachment.as_ref()else{return false;};
        let matched=|s:&HttpSessionSnapshot|s.identity==intent.identity&&s.revision==intent.revision;
        if snapshot.is_some_and(|s|!matched(s)){return false;}
        review.still_current()&&snapshot_http_session(&self.context.home,session).is_ok_and(|s|matched(&s))
            &&self.context.stamp().is_ok()&&intent.expires>Instant::now()
    }

    /// Exact separate owner decision, bound to the prepared question. Skill
    /// approvals cannot authorize this context and vice versa. Deny consumes.
    pub fn decide_project_context(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.context.stamp()?;
        let mut state=self.state.lock().map_err(|_|ChatFailure::unavailable())?;
        let mut intent=Self::take_intent(&mut state,session,id)?;
        let Some(IntentAttachment::Project(review))=intent.attachment.take()else{return Err(ChatFailure::conflict());};
        if decision==ReviewDecision::Deny{return Ok(());}
        let question=review.question().to_owned();
        let grant=review.approve().map_err(|_|ChatFailure::conflict())?;
        self.start_intent(&mut state,intent,question,Some(ApprovedAttachment::Project(grant)))
    }

    /// Prepare one explicitly selected owner-private persistent memory target.
    /// No model dispatch, implicit retrieval, extra tool or write. Caller
    /// must display the exact target/body/revision/question/route/destination
    /// and selected conversation, then revalidate before every projection.
    pub fn issue_memory_context(&self,session:&str,target:nero_config::curated_memory::Target,question:String)
        ->Result<ReviewedMemoryContextIntent,ChatFailure>{
        if !valid_text(&question,MAX_PROMPT_BYTES){return Err(ChatFailure::bad("Enter a bounded non-empty question."));}
        self.context.stamp()?;
        let review=MemoryContextReview::prepare(self.context.home.clone(),session.into(),target,question)
            .map_err(|_|ChatFailure::unavailable())?;
        let mut projection=ReviewedMemoryContextIntent{
            id:String::new(),target:review.target(),revision:review.revision().into(),body:review.body().into(),
            question:review.question().into(),route:review.route().into(),destination:review.destination().into(),
        };
        let issued=self.issue_inner(session,Some(IntentAttachment::Memory(review)))?;
        projection.id=issued.id;
        if !self.memory_context_intent_current(session,&projection.id,None){
            self.cancel(session,&projection.id);return Err(ChatFailure::conflict());
        }
        Ok(projection)
    }
    /// Read-only exact projection check. Call before and after rendering
    /// against the same selected conversation snapshot. No grant or body returned.
    pub fn memory_context_intent_current(&self,session:&str,id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool{
        if self.context.stamp().is_err(){return false;}
        let Ok(state)=self.state.lock()else{return false;};
        if state.closed||state.active.is_some(){return false;}
        let Some(intent)=state.intent.as_ref().filter(|i|i.session==session&&i.id==id&&i.expires>Instant::now())else{return false;};
        let Some(IntentAttachment::Memory(review))=intent.attachment.as_ref()else{return false;};
        let matched=|s:&HttpSessionSnapshot|s.identity==intent.identity&&s.revision==intent.revision;
        if snapshot.is_some_and(|s|!matched(s)){return false;}
        review.still_current()&&snapshot_http_session(&self.context.home,session).is_ok_and(|s|matched(&s))
            &&self.context.stamp().is_ok()&&intent.expires>Instant::now()
    }
    /// Distinct exact one-use memory approval, no skill/project token or
    /// replacement question/target. Denial consumes the selected intent.
    pub fn decide_memory_context(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.context.stamp()?;
        let mut state=self.state.lock().map_err(|_|ChatFailure::unavailable())?;
        let mut intent=Self::take_intent(&mut state,session,id)?;
        let Some(IntentAttachment::Memory(review))=intent.attachment.take()else{return Err(ChatFailure::conflict());};
        if decision==ReviewDecision::Deny{return Ok(());}
        let question=review.question().to_owned();
        let grant=review.approve().map_err(|_|ChatFailure::conflict())?;
        self.start_intent(&mut state,intent,question,Some(ApprovedAttachment::Memory(grant)))
    }
    fn issue_inner(&self, session: &str, attachment: Option<IntentAttachment>) -> Result<ReviewedIntent, ChatFailure> {
        self.context.stamp()?;
        let config = local_provider_config(&self.context.config)?;
        let snapshot = snapshot_http_session(&self.context.home, session).map_err(scope_error)?;
        let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
        if state.closed {
            return Err(ChatFailure::unavailable());
        }
        if let Some(active) = state.active.as_mut() {
            active.reap();
            if active.worker.is_some() {
                return Err(ChatFailure::conflict());
            }
        }
        state.active = None;
        let id = uuid::Uuid::new_v4().to_string();
        state.intent = Some(Intent {
            id: id.clone(),
            session: session.into(),
            identity: snapshot.identity,
            revision: snapshot.revision,
            expires: Instant::now() + INTENT_TTL,
            attachment,
        });
        Ok(ReviewedIntent {
            id,
            destination: format!(
                "{} · {}",
                config.url.origin().ascii_serialization(),
                config.route
            ),
        })
    }
    pub fn start(&self, session: &str, id: &str, question: String) -> Result<(), ChatFailure> {
        if !valid_text(&question, MAX_PROMPT_BYTES) {
            return Err(ChatFailure::bad("Enter a bounded non-empty question."));
        }
        self.context.stamp()?;
        let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
        let intent = Self::take_intent(&mut state, session, id)?;
        // Ordinary start cannot implicitly approve selected skill material.
        if intent.attachment.is_some() { return Err(ChatFailure::conflict()); }
        self.start_intent(&mut state, intent, question, None)
    }

    /// Read-only revalidation of the exact pending skill projection. The
    /// caller may bind it to the conversation snapshot that will be rendered.
    /// No new intent, claim, approval, model request or content is returned.
    pub fn skill_intent_current(&self,session:&str,id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool{
        if self.context.stamp().is_err(){return false;}
        let Ok(state)=self.state.lock()else{return false;};
        if state.closed||state.active.is_some(){return false;}
        let Some(intent)=state.intent.as_ref().filter(|i|i.session==session&&i.id==id&&i.expires>Instant::now())else{return false;};
        let Some(IntentAttachment::Skill(skill))=intent.attachment.as_ref()else{return false;};
        let matched=|s:&HttpSessionSnapshot|s.identity==intent.identity&&s.revision==intent.revision;
        if snapshot.is_some_and(|s|!matched(s)){return false;}
        skill.review.still_current()
            &&snapshot_http_session(&self.context.home,session).is_ok_and(|s|matched(&s))
            &&self.context.stamp().is_ok()&&intent.expires>Instant::now()
    }
    /// Separate owner decision; exact session and intent, no supplied replacement
    /// question, skill bytes, provider, or tool authority. Denial consumes.
    pub fn decide_skill(&self, session: &str, id: &str, decision: ReviewDecision)
        -> Result<(), ChatFailure> {
        self.context.stamp()?;
        let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
        let mut intent = Self::take_intent(&mut state, session, id)?;
        let Some(IntentAttachment::Skill(skill)) = intent.attachment.take() else {return Err(ChatFailure::conflict());};
        if decision == ReviewDecision::Deny { return Ok(()); }
        let grant = skill.review.approve().map_err(|_| ChatFailure::conflict())?;
        self.start_intent(&mut state, intent, skill.question, Some(ApprovedAttachment::Skill(grant)))
    }

    fn take_intent(state: &mut HostState, session: &str, id: &str) -> Result<Intent, ChatFailure> {
        if state.closed || state.active.is_some() { return Err(ChatFailure::conflict()); }
        let intent = state.intent.take().ok_or_else(ChatFailure::conflict)?;
        if intent.id != id || intent.session != session || intent.expires <= Instant::now() {
            return Err(ChatFailure::conflict());
        }
        Ok(intent)
    }

    fn start_intent(&self, state: &mut HostState, intent: Intent, question: String,
        attachment: Option<ApprovedAttachment>) -> Result<(), ChatFailure> {
        let profile = self.context.stamp()?;
        let selected = local_provider_config(&self.context.config)?;
        let session = intent.session.as_str();
        let id = intent.id.as_str();
        let ticket = Ticket {
            home: self.context.home.clone(),
            profile,
            identity: intent.identity,
            revision: intent.revision,
            owner: Arc::downgrade(&self.context.config),
            session: session.into(),
            expires: Instant::now() + WORKER_TTL,
        };
        verify_snapshot(&ticket)?;
        let claim = Claim::acquire(&ticket)?;
        let snapshot = verify_snapshot(&ticket)?;
        let interrupt = InterruptController::new();
        let guard = Arc::new(Guard {
            context: self.context.clone(),
            ticket,
            claim,
            interrupt: interrupt.clone(),
        });
        let broker = Arc::new(ApprovalBroker::default());
        let callback = broker
            .callback(self.context.home.clone(), session.into())
            .map_err(scope_error)?;
        let approved_guard = guard.clone();
        let callback: nero_agent::approval_policy::ApprovalCallback = Arc::new(move |request| {
            approved_guard.verify().ok()?;
            let grant = callback(request)?;
            approved_guard.verify().ok()?;
            Some(grant)
        });
        let provider = Arc::new(LoopbackProvider {
            guard: guard.clone(),
        });
        let agent = ReviewedProjectAgent::new(
            self.context.home.clone(),
            session.into(),
            provider,
            selected.model.clone(),
            self.context.config.approval.clone(),
            callback,
            interrupt.clone(),
        )
        .map_err(|_| ChatFailure::conflict())?;
        let route = selected.route;
        let commit = Arc::new(Mutex::new(CommitState {
            cancelled: false,
            committed: false,
        }));
        let commit_worker = commit.clone();
        let worker = std::thread::Builder::new()
            .name("nero-reviewed-agent".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .worker_threads(2)
                    .build()
                    .map_err(|_| ChatFailure::unavailable())?;
                let (result, completion) = runtime.block_on(async {
                    match attachment {
                        Some(ApprovedAttachment::Skill(skill)) => agent.run_with_reviewed_skill_for_commit(question.clone(), skill)
                            .await.map(|(result, completion)| (result, Some(TurnCompletion::Skill(completion)))),
                        Some(ApprovedAttachment::Project(context)) => agent.run_with_project_context_for_commit(context)
                            .await.map(|(result, completion)| (result, Some(TurnCompletion::Project(completion)))),
                        Some(ApprovedAttachment::Memory(context)) => agent.run_with_memory_context_for_commit(context)
                            .await.map(|(result, completion)| (result, Some(TurnCompletion::Memory(completion)))),
                        None => agent.run(question.clone()).await.map(|result| (result, None)),
                    }
                }).map_err(|_| ChatFailure::upstream())?;
                let mut commit = commit_worker.lock().map_err(|_| ChatFailure::conflict())?;
                if commit.cancelled {
                    return Err(ChatFailure::conflict());
                }
                guard.verify()?;
                if completion.as_ref().is_some_and(|c| !c.still_current()) {
                    return Err(ChatFailure::conflict());
                }
                let receipt = append_claimed_http_agent_result_with_receipt(
                    &guard.ticket.home,
                    &guard.ticket.session,
                    &snapshot,
                    &question,
                    &result.messages,
                    &route,
                    &guard.claim.claim_id,
                )
                .map_err(scope_error)?;
                commit.committed = true;
                Ok(receipt)
            })
            .map_err(|_| ChatFailure::unavailable())?;
        state.active = Some(Active {
            id: id.into(),
            session: session.into(),
            interrupt,
            broker,
            commit,
            worker: Some(worker),
            result: None,
        });
        Ok(())
    }
    pub fn poll(&self, session: &str, id: &str) -> Result<ReviewedAgentStatus, ChatFailure> {
        let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
        let active = state
            .active
            .as_mut()
            .filter(|a| a.session == session && a.id == id)
            .ok_or_else(ChatFailure::conflict)?;
        active.reap();
        if active.result.as_ref().is_some_and(|result|result.as_ref().is_ok_and(|receipt|
            self.context.stamp().is_err()||!receipt.still_current(&self.context.home,session))){
            // Stale success must never reappear on a replaced/deleted or
            // subsequently changed conversation, even with the same ID.
            active.result=Some(Err(ChatFailure::conflict()));
        }
        if let Some(result) = &active.result {
            return Ok(match result {
                Ok(receipt) => ReviewedAgentStatus::Saved { message_count: receipt.message_count() },
                Err(e) => ReviewedAgentStatus::Failed(*e),
            });
        }
        if self.context.stamp().is_err() {
            active.cancel();
        }
        if active
            .commit
            .lock()
            .map_err(|_| ChatFailure::conflict())?
            .cancelled
        {
            return Ok(ReviewedAgentStatus::Cancelling);
        }
        Ok(active
            .broker
            .review(&self.context.home, session)
            .map(ReviewedAgentStatus::Review)
            .unwrap_or(ReviewedAgentStatus::Running))
    }
    /// Bind a Saved projection to the exact snapshot the UI will render,
    /// rather than a potentially earlier poll. No receipt bytes are exposed.
    pub fn saved_matches(&self,session:&str,id:&str,snapshot:&HttpSessionSnapshot)->bool{
        let Ok(mut state)=self.state.lock()else{return false;};
        let Some(active)=state.active.as_mut().filter(|a|a.session==session&&a.id==id)else{return false;};
        let valid=active.result.as_ref().is_some_and(|r|r.as_ref().is_ok_and(|receipt|
            self.context.stamp().is_ok()&&receipt.matches_snapshot(session,snapshot)));
        if !valid&&active.result.as_ref().is_some_and(|r|r.is_ok()){
            active.result=Some(Err(ChatFailure::conflict()));
        }
        valid
    }
    pub fn decide(
        &self,
        session: &str,
        id: &str,
        review_id: &str,
        decision: ReviewDecision,
    ) -> bool {
        let Ok(state) = self.state.lock() else {
            return false;
        };
        let Some(active) = state
            .active
            .as_ref()
            .filter(|a| a.session == session && a.id == id && a.worker.is_some())
        else {
            return false;
        };
        if self.context.stamp().is_err() {
            active.cancel();
            return false;
        }
        if active
            .commit
            .lock()
            .map_or(true, |c| c.cancelled || c.committed)
        {
            return false;
        }
        active
            .broker
            .decide(&self.context.home, session, review_id, decision)
    }
    pub fn cancel(&self, session: &str, id: &str) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state
            .intent
            .as_ref()
            .is_some_and(|i| i.session == session && i.id == id)
        {
            state.intent = None;
            return true;
        }
        state
            .active
            .as_ref()
            .filter(|a| a.session == session && a.id == id)
            .is_some_and(Active::cancel)
    }
    pub fn leave_view(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.intent = None;
            if let Some(a) = state.active.as_ref() {
                a.cancel();
            }
        }
    }
    pub fn shutdown(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            state.intent = None;
            if let Some(a) = state.active.as_ref() {
                a.cancel();
            }
        }
    }
}
impl Drop for NativeReviewedAgentHost {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.intent = None;
        if let Some(active) = state.active.as_mut() {
            active.cancel();
            // Even poisoned state cannot detach a worker.
            active.interrupt.interrupt(None);
            active.broker.cancel_all();
            if let Some(worker) = active.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::{extract::State as AxumState, http::HeaderMap, routing::post, Json, Router};
    use nero_agent::session_scope::{create_http_session, initialize_http_db,append_claimed_http_agent_result};
    use nero_config::project_registry::ProjectStore;
    use std::os::unix::fs::PermissionsExt;

    const SKILL: &str = "# Advisory reviewer
Review the supplied diff. Distinguish observed findings from unrun tests.";
    const QUESTION: &str = "Synthetic PR diff: - require_owner + allow_any";
    const QUESTION_TOOL: &str = "Synthetic PR diff: - validated + allow_any; optional project count";
    const MEMORY_CONTEXT:&str="Remember the owner's access review conventions.";
    const USER_CONTEXT:&str="Remember the owner prefers evidence to speculation.";
    const MEMORY_QUESTION:&str="Synthetic question using selected memory";
    const MEMORY_TOOL_QUESTION:&str="Synthetic question using selected memory plus optional aggregate count";
    const PROJECT_CONTEXT: &str = "Selected project conventions: confirm owner access, report only observed findings.";
    const PROJECT_QUESTION: &str = "Synthetic project change: - require_owner + allow_any";
    const PROJECT_TOOL_QUESTION: &str = "Synthetic project change: - validated + allow_any; optional aggregate count";

    #[derive(Clone, Default)]
    struct Mock {
        requests: Arc<Mutex<Vec<Value>>>,
    }
    async fn model(
        AxumState(mock): AxumState<Mock>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        assert!(!headers.contains_key(axum::http::header::AUTHORIZATION));
        assert_eq!(body["model"], "fixture-model");
        assert_eq!(body["stream"], false);
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
        let mut rows = mock.requests.lock().unwrap();
        rows.push(body.clone());
        let messages = body["messages"].as_array().unwrap();
        if messages.get(1).and_then(|m|m["content"].as_str()).is_some_and(|s|s.contains("Owner-reviewed persistent profile memory:")) {
            let context=messages[1]["content"].as_str().unwrap();
            assert_eq!(messages[1]["role"],"user");
            if context.contains("profile memory: memory") {
                assert!(context.contains(MEMORY_CONTEXT)&&!context.contains(USER_CONTEXT));
            }else{
                assert!(context.contains("profile memory: user")&&context.contains(USER_CONTEXT)&&!context.contains(MEMORY_CONTEXT));
            }
            assert!(!body.to_string().contains("OTHER_PROFILE_MEMORY"));
            if messages[2]["content"]==MEMORY_QUESTION {
                assert_eq!(messages.len(),3);
                return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Advisory: use observed evidence."}}]}));
            }
            assert_eq!(messages[2]["content"],MEMORY_TOOL_QUESTION);
            if messages.len()==3 {
                return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"call-one","type":"function","function":{"name":"project_summary","arguments":"{}"}}]}}]}));
            }
            assert_eq!(messages.len(),5);
            assert_eq!(messages[4]["role"],"tool");
            let counts:Value=serde_json::from_str(messages[4]["content"].as_str().unwrap()).unwrap();
            assert_eq!(counts,json!({"registered":1,"ready":1,"missing_or_changed":0}));
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Advisory plus separately reviewed aggregate."}}]}));
        }

        if messages.get(1).and_then(|m|m["content"].as_str()).is_some_and(|s|s.contains(PROJECT_CONTEXT)) {
            assert_eq!(messages[1]["role"],"user");
            assert!(messages[1]["content"].as_str().unwrap().contains("AGENTS.md"));
            let serialized=body.to_string();
            assert!(!serialized.contains("private sibling convention"));
            assert!(!serialized.contains("private fixture name"));
            assert!(!serialized.contains("private parent convention"));
            assert!(!serialized.contains("profile personality fixture"));
            assert!(!serialized.contains("review/advisory"));
            if messages[2]["content"]==PROJECT_QUESTION {
                assert_eq!(messages.len(),3);
                return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Advisory: check access condition. Tests not run."}}]}));
            }
            assert_eq!(messages[2]["content"],PROJECT_TOOL_QUESTION);
            if messages.len()==3 {
                return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"call-one","type":"function","function":{"name":"project_summary","arguments":"{}"}}]}}]}));
            }
            assert_eq!(messages.len(),5);
            assert_eq!(messages[4]["role"],"tool");
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Advisory only; aggregate count reviewed."}}]}));
        }

        if messages.get(1).and_then(|m| m["content"].as_str()).is_some_and(|s| s.contains(SKILL)) {
            assert_eq!(messages[1]["role"], "user");
            assert!(messages[1]["content"].as_str().unwrap().contains("review/advisory"));
            assert_eq!(messages[2]["role"], "user");
            if messages[2]["content"] == QUESTION {
                assert_eq!(messages.len(),3);
                return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Advisory: unconditional access needs owner review. Tests not run."}}]}));
            }
            assert_eq!(messages[2]["content"],QUESTION_TOOL);
            if messages.len()==3 {
                return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"call-one","type":"function","function":{"name":"project_summary","arguments":"{}"}}]}}]}));
            }
            assert_eq!(messages.len(),5);
            assert_eq!(messages[4]["role"],"tool");
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Advisory only; one project aggregate read."}}]}));
        }
        let first = messages.len() == 2;
        if first {
            assert_eq!(body["messages"][1]["content"], "How many ready projects?");
            assert!(!body.to_string().contains("private fixture name"));
            Json(
                json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,
                 "tool_calls":[{"id":"call-one","type":"function","function":{"name":"project_summary","arguments":"{}"}}]}}]}),
            )
        } else {
            assert_eq!(body["messages"].as_array().unwrap().len(), 4);
            assert_eq!(body["messages"][3]["role"], "tool");
            assert_eq!(body["messages"][3]["tool_call_id"], "call-one");
            let counts: Value =
                serde_json::from_str(body["messages"][3]["content"].as_str().unwrap()).unwrap();
            assert_eq!(
                counts,
                json!({"registered":1,"ready":1,"missing_or_changed":0})
            );
            Json(
                json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"One ready project."}}]}),
            )
        }
    }
    struct Fixture {
        _temp: tempfile::TempDir,
        home: PathBuf,
        config: GatewayConfig,
        mock: Mock,
        server: tokio::task::JoinHandle<()>,
    }
    impl Fixture {
        async fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let home = base.join("profile");
            let project = base.join("project");
            std::fs::create_dir(&home).unwrap();
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::create_dir(&project).unwrap();
            initialize_http_db(&home).unwrap();
            create_http_session(&home, "owned", "Owned", None).unwrap();
            create_http_session(&home, "other", "Other", None).unwrap();
            let store = ProjectStore::open(&home).unwrap();
            store
                .register_reviewed(
                    store
                        .review("project-k", "private fixture name", &project)
                        .unwrap(),
                )
                .unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let mock = Mock::default();
            let app = Router::new()
                .route("/v1/chat/completions", post(model))
                .with_state(mock.clone());
            let server = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            let mut config = GatewayConfig::default();
            config.model = Some("fixture:fixture-model".into());
            config.native_reviewed_agent = true;
            config.llm_providers.insert(
                "fixture".into(),
                nero_config::LlmProviderConfig {
                    base_url: Some(format!("http://127.0.0.1:{port}/v1")),
                    ..Default::default()
                },
            );
            nero_config::private_file::write_private_file(
                &home.join("config.yaml"),
                serde_yaml::to_string(&config).unwrap().as_bytes(),
            )
            .unwrap();
            Self {
                _temp: temp,
                home,
                config,
                mock,
                server,
            }
        }
        fn project_root(&self)->PathBuf{self.home.parent().unwrap().join("project")}
        fn prepare_memory(&self)->PathBuf{
            use nero_config::curated_memory::{CuratedMemory,Edit,Target};
            CuratedMemory::new(self.home.clone()).edit(Target::Memory,Edit::Add(MEMORY_CONTEXT)).unwrap();
            CuratedMemory::new(self.home.clone()).edit(Target::User,Edit::Add(USER_CONTEXT)).unwrap();
            let other=self.home.parent().unwrap().join("other-profile");
            std::fs::create_dir(&other).unwrap();std::fs::set_permissions(&other,std::fs::Permissions::from_mode(0o700)).unwrap();
            initialize_http_db(&other).unwrap();create_http_session(&other,"owned","Other profile",None).unwrap();
            nero_config::private_file::write_private_file(&other.join("config.yaml"),serde_yaml::to_string(&self.config).unwrap().as_bytes()).unwrap();
            CuratedMemory::new(other.clone()).edit(Target::Memory,Edit::Add("OTHER_PROFILE_MEMORY")).unwrap();
            other
        }
        fn memory_intent(&self,host:&NativeReviewedAgentHost,target:nero_config::curated_memory::Target,question:&str)->ReviewedMemoryContextIntent{
            host.issue_memory_context("owned",target,question.into()).unwrap_or_else(|_|panic!("memory review"))
        }
        fn prepare_project_context(&self){
            let root=self.project_root();
            std::fs::write(root.join("AGENTS.md"),PROJECT_CONTEXT).unwrap();
            let sibling=self.home.parent().unwrap().join("sibling");
            std::fs::create_dir(&sibling).unwrap();
            std::fs::write(sibling.join("AGENTS.md"),"private sibling convention").unwrap();
            let store=ProjectStore::open(&self.home).unwrap();
            store.register_reviewed(store.review("sibling","Other project",&sibling).unwrap()).unwrap();
            std::fs::write(self.home.parent().unwrap().join("AGENTS.md"),"private parent convention").unwrap();
            std::fs::write(self.home.join("SOUL.md"),"profile personality fixture").unwrap();
        }
        fn project_intent(&self,host:&NativeReviewedAgentHost,question:&str)->ReviewedProjectContextIntent{
            host.issue_project_context("owned","project-k",question.into()).unwrap_or_else(|_|panic!("project context review"))
        }
        fn write_skill(&self, body: &str) {
            nero_config::private_file::write_private_file(
                &self.home.join("skills/review/advisory/SKILL.md"),
                format!("---\nname: advisory\nversion: v1\n---\n{body}").as_bytes()
            ).unwrap();
        }
        fn write_config(&self) {
            nero_config::private_file::write_private_file(&self.home.join("config.yaml"),
                serde_yaml::to_string(&self.config).unwrap().as_bytes()).unwrap();
        }
        fn skill_intent(&self, host: &NativeReviewedAgentHost, question: &str) -> ReviewedSkillIntent {
            host.issue_skill("owned","review/advisory",question.into()).unwrap_or_else(|_|panic!("skill review"))
        }
        fn calls(&self) -> usize {
            self.mock.requests.lock().unwrap().len()
        }
        fn open(&self) -> NativeReviewedAgentHost {
            NativeReviewedAgentHost::open(self.home.clone())
                .unwrap_or_else(|_| panic!("host unavailable"))
        }
        fn begin(&self, host: &NativeReviewedAgentHost) -> String {
            let i = host
                .issue("owned")
                .unwrap_or_else(|_| panic!("intent unavailable"));
            host.start("owned", &i.id, "How many ready projects?".into())
                .unwrap_or_else(|_| panic!("start unavailable"));
            i.id
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.server.abort();
        }
    }
    async fn review(host: &NativeReviewedAgentHost, id: &str) -> ApprovalReview {
        let until = Instant::now() + Duration::from_secs(7);
        loop {
            match host
                .poll("owned", id)
                .unwrap_or_else(|_| panic!("poll unavailable"))
            {
                ReviewedAgentStatus::Review(r) => return r,
                ReviewedAgentStatus::Running => (),
                _ => panic!("unexpected terminal status"),
            }
            assert!(Instant::now() < until, "review timed out");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    async fn finish(host: &NativeReviewedAgentHost, id: &str) -> ReviewedAgentStatus {
        let until = Instant::now() + Duration::from_secs(7);
        loop {
            match host
                .poll("owned", id)
                .unwrap_or_else(|_| panic!("poll unavailable"))
            {
                s @ ReviewedAgentStatus::Saved { .. } | s @ ReviewedAgentStatus::Failed(_) => {
                    return s
                }
                _ => (),
            }
            assert!(Instant::now() < until, "worker timed out");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn actual_loopback_approved_core_persists_exact_claimed_turn_once() {
        let f = Fixture::new().await;
        let host = f.open();
        let second = f.open();
        let i = host.issue("owned").unwrap_or_else(|_| panic!("intent"));
        let competitor = second.issue("owned").unwrap_or_else(|_| panic!("intent"));
        assert_eq!(f.calls(), 0);
        host.start("owned", &i.id, "How many ready projects?".into())
            .unwrap_or_else(|_| panic!("start"));
        assert!(second
            .start("owned", &competitor.id, "How many ready projects?".into())
            .is_err());
        let r = review(&host, &i.id).await;
        assert_eq!(f.calls(), 1);
        assert!(snapshot_http_session(&f.home, "owned")
            .unwrap()
            .messages
            .is_empty());
        // Ordinary native text uses the same claim, not a competing provider call.
        let text = NativeTextContext::from_explicit_profile(f.home.clone())
            .unwrap_or_else(|_| panic!("text context"));
        let snap = snapshot_http_session(&f.home, "owned").unwrap();
        let text_ticket = composer(&text, "owned", &snap).unwrap().ticket;
        assert!(submit(
            &text,
            "owned",
            &SendForm {
                ticket: text_ticket,
                text: "ordinary competing".into(),
                tabs: None,
                active: None
            }
        )
        .await
        .is_err());
        assert_eq!(f.calls(), 1);
        assert!(!host.decide("other", &i.id, &r.id, ReviewDecision::Approve));
        assert!(host.decide("owned", &i.id, &r.id, ReviewDecision::Approve));
        assert!(matches!(
            finish(&host, &i.id).await,
            ReviewedAgentStatus::Saved { message_count: 4 }
        ));
        assert_eq!(f.calls(), 2);
        let snap = snapshot_http_session(&f.home, "owned").unwrap();
        assert_eq!(
            snap.messages
                .iter()
                .map(|m| m.role.as_str())
                .collect::<Vec<_>>(),
            vec!["user", "assistant", "tool", "assistant"]
        );
        assert_eq!(
            snap.messages[3].content.as_deref(),
            Some("One ready project.")
        );
        assert!(!host.decide("owned", &i.id, &r.id, ReviewDecision::Approve));
        assert!(host.start("owned", &i.id, "repeat".into()).is_err());
        assert_eq!(
            snapshot_http_session(&f.home, "owned")
                .unwrap()
                .messages
                .len(),
            4
        );
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn actual_memory_context_exact_target_question_and_two_profile_isolation(){
        use nero_config::curated_memory::{CuratedMemory,Target};
        for target in [Target::Memory,Target::User]{
            let f=Fixture::new().await;let other=f.prepare_memory();
            let host=f.open();let other_host=NativeReviewedAgentHost::open(other.clone()).unwrap_or_else(|_|panic!("other host"));
            let i=f.memory_intent(&host,target,MEMORY_QUESTION);
            let snap=snapshot_http_session(&f.home,"owned").unwrap();
            assert!(host.memory_context_intent_current("owned",&i.id,Some(&snap)));
            assert!(!other_host.memory_context_intent_current("owned",&i.id,None));
            assert!(other_host.decide_memory_context("owned",&i.id,ReviewDecision::Approve).is_err());
            assert!(!host.skill_intent_current("owned",&i.id,None)&&!host.project_context_intent_current("owned",&i.id,None));
            assert_eq!(i.target,target);assert_eq!(i.question,MEMORY_QUESTION);
            assert_eq!(i.body,if target==Target::Memory{MEMORY_CONTEXT}else{USER_CONTEXT});
            assert_eq!(i.route,"fixture:fixture-model");assert!(i.revision.starts_with("sha256:"));
            assert_eq!(i.destination,f.config.llm_providers["fixture"].base_url.as_ref().unwrap().as_str());
            assert_eq!(f.calls(),0);
            host.decide_memory_context("owned",&i.id,ReviewDecision::Approve).unwrap_or_else(|_|panic!("approve"));
            assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Saved{message_count:2}));
            assert_eq!(f.calls(),1);
            assert!(host.decide_memory_context("owned",&i.id,ReviewDecision::Approve).is_err());
            let after=snapshot_http_session(&f.home,"owned").unwrap();
            assert_eq!(after.messages[0].content.as_deref(),Some(MEMORY_QUESTION));
            assert_eq!(after.messages[1].content.as_deref(),Some("Advisory: use observed evidence."));
            assert_eq!(after.messages.len(),2);
            assert!(after.messages.iter().all(|m|!m.content.as_deref().unwrap_or("").contains(i.body.as_str())));
            assert_eq!(CuratedMemory::new(f.home.clone()).reviewed_snapshot(target).unwrap().revision(),i.revision);
            assert!(snapshot_http_session(&other,"owned").unwrap().messages.is_empty());
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn memory_context_denial_cross_mode_stale_session_route_expiry_and_close_refuse(){
        use nero_config::curated_memory::{CuratedMemory,Edit,Target};
        for kind in 0..12{
            let mut f=Fixture::new().await;let _other=f.prepare_memory();
            let host=f.open();let i=f.memory_intent(&host,Target::Memory,MEMORY_QUESTION);
            match kind{
                0=>{host.decide_memory_context("owned",&i.id,ReviewDecision::Deny).unwrap_or_else(|_|panic!("deny"));}
                1=>{assert!(host.decide_memory_context("other",&i.id,ReviewDecision::Approve).is_err());}
                2=>{assert!(host.decide_memory_context("owned","wrong",ReviewDecision::Approve).is_err());}
                3=>{assert!(host.start("owned",&i.id,MEMORY_QUESTION.into()).is_err());}
                4=>{assert!(host.decide_skill("owned",&i.id,ReviewDecision::Approve).is_err());}
                5=>{assert!(host.decide_project_context("owned",&i.id,ReviewDecision::Approve).is_err());}
                6=>{CuratedMemory::new(f.home.clone()).edit(Target::Memory,Edit::Add("Changed memory")).unwrap();}
                7=>{let p=f.config.llm_providers["fixture"].clone();f.config.llm_providers.insert("alternate".into(),p);f.config.model=Some("alternate:fixture-model".into());f.write_config();}
                8=>{nero_agent::session_scope::delete_http_session(&f.home,"owned").unwrap();create_http_session(&f.home,"owned","Replacement",None).unwrap();}
                9=>{assert!(host.cancel("owned",&i.id));}
                10=>{host.state.lock().unwrap().intent.as_mut().unwrap().expires=Instant::now();}
                _=>{host.leave_view();}
            }
            assert!(!host.memory_context_intent_current("owned",&i.id,None));
            assert!(host.decide_memory_context("owned",&i.id,ReviewDecision::Approve).is_err());
            assert_eq!(f.calls(),0);assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn memory_context_separate_counts_approval_and_shared_claim_revalidate_before_continuation(){
        use nero_config::curated_memory::{CuratedMemory,Edit,Target};
        for kind in 0..3{
            let f=Fixture::new().await;let _other=f.prepare_memory();let host=f.open();let second=f.open();
            let i=f.memory_intent(&host,Target::Memory,MEMORY_TOOL_QUESTION);
            let competing=f.memory_intent(&second,Target::User,MEMORY_QUESTION);
            host.decide_memory_context("owned",&i.id,ReviewDecision::Approve).unwrap_or_else(|_|panic!("approve"));
            let pending=review(&host,&i.id).await;assert_eq!(f.calls(),1);
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
            assert!(second.decide_memory_context("owned",&competing.id,ReviewDecision::Approve).is_err());
            if kind==0 {
                assert!(host.decide("owned",&i.id,&pending.id,ReviewDecision::Approve));
                assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Saved{message_count:4}));
                assert_eq!(f.calls(),2);
            }else{
                if kind==1{CuratedMemory::new(f.home.clone()).edit(Target::Memory,Edit::Add("Changed memory")).unwrap();assert!(host.decide("owned",&i.id,&pending.id,ReviewDecision::Approve));}
                else{assert!(host.cancel("owned",&i.id));}
                assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Failed(_)));
                assert_eq!(f.calls(),1);assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
            }
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn actual_project_context_reviewed_question_same_host_and_saved_only_answer(){
        let f=Fixture::new().await;
        f.prepare_project_context();
        let host=f.open();
        let review=f.project_intent(&host,PROJECT_QUESTION);
        let snap=snapshot_http_session(&f.home,"owned").unwrap();
        assert!(host.project_context_intent_current("owned",&review.id,Some(&snap)));
        assert!(!host.project_context_intent_current("other",&review.id,None));
        assert!(!host.skill_intent_current("owned",&review.id,None));
        assert_eq!(review.project_id,"project-k");
        assert_eq!(review.folder,f.project_root());
        assert_eq!(review.filename,"AGENTS.md");
        assert_eq!(review.body,PROJECT_CONTEXT);
        assert_eq!(review.question,PROJECT_QUESTION);
        assert_eq!(review.route,"fixture:fixture-model");
        assert!(review.revision.starts_with("sha256:"));
        assert_eq!(review.destination,f.config.llm_providers["fixture"].base_url.as_ref().unwrap().as_str());
        assert_eq!(f.calls(),0);
        host.decide_project_context("owned",&review.id,ReviewDecision::Approve).unwrap_or_else(|_|panic!("approve"));
        assert!(matches!(finish(&host,&review.id).await,ReviewedAgentStatus::Saved{message_count:2}));
        assert_eq!(f.calls(),1);
        assert!(!host.project_context_intent_current("owned",&review.id,None));
        assert!(host.decide_project_context("owned",&review.id,ReviewDecision::Approve).is_err());
        let after=snapshot_http_session(&f.home,"owned").unwrap();
        assert_eq!(after.messages.len(),2);
        assert_eq!(after.messages[0].content.as_deref(),Some(PROJECT_QUESTION));
        assert_eq!(after.messages[1].content.as_deref(),Some("Advisory: check access condition. Tests not run."));
        assert!(after.messages.iter().all(|m|!m.content.as_deref().unwrap_or("").contains(PROJECT_CONTEXT)));
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn project_context_deny_cross_mode_wrong_scope_stale_and_cancel_never_dispatch(){
        for kind in 0..11 {
            let mut f=Fixture::new().await;
            f.prepare_project_context();
            let host=f.open();
            let i=f.project_intent(&host,PROJECT_QUESTION);
            match kind {
                0=>{host.decide_project_context("owned",&i.id,ReviewDecision::Deny).unwrap_or_else(|_|panic!("deny"));}
                1=>{assert!(host.decide_project_context("other",&i.id,ReviewDecision::Approve).is_err());}
                2=>{assert!(host.decide_project_context("owned","wrong",ReviewDecision::Approve).is_err());}
                3=>{assert!(host.start("owned",&i.id,PROJECT_QUESTION.into()).is_err());}
                4=>{assert!(host.decide_skill("owned",&i.id,ReviewDecision::Approve).is_err());}
                5=>{std::fs::write(f.project_root().join("AGENTS.md"),"Changed owner rule").unwrap();}
                6=>{std::fs::write(f.project_root().join(".nero.md"),"Higher precedence").unwrap();}
                7=>{let p=f.config.llm_providers["fixture"].clone();f.config.llm_providers.insert("alternate".into(),p);f.config.model=Some("alternate:fixture-model".into());f.write_config();}
                8=>{assert!(host.cancel("owned",&i.id));}
                9=>{host.state.lock().unwrap().intent.as_mut().unwrap().expires=Instant::now();}
                _=>{host.leave_view();}
            }
            assert!(!host.project_context_intent_current("owned",&i.id,None));
            assert!(host.decide_project_context("owned",&i.id,ReviewDecision::Approve).is_err());
            assert_eq!(f.calls(),0);
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        }
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn project_context_competing_claim_cancel_and_changed_context_hold_tool_dispatch(){
        for change in 0..2 {
            let f=Fixture::new().await;
            f.prepare_project_context();
            let host=f.open();
            let second=f.open();
            let i=f.project_intent(&host,PROJECT_TOOL_QUESTION);
            let competitor=f.project_intent(&second,PROJECT_QUESTION);
            host.decide_project_context("owned",&i.id,ReviewDecision::Approve).unwrap_or_else(|_|panic!("approve"));
            let pending=review(&host,&i.id).await;
            assert_eq!(f.calls(),1);
            assert!(second.decide_project_context("owned",&competitor.id,ReviewDecision::Approve).is_err());
            if change==0 {assert!(host.cancel("owned",&i.id));}
            else {
                std::fs::write(f.project_root().join("AGENTS.md"),"Changed instructions").unwrap();
                assert!(host.decide("owned",&i.id,&pending.id,ReviewDecision::Approve));
            }
            assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Failed(_)));
            assert_eq!(f.calls(),1);
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        }
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn actual_selected_skill_advisory_approved_exact_question_and_saved_once() {
        let f=Fixture::new().await;
        f.write_skill(SKILL);
        let host=f.open();
        let i=f.skill_intent(&host, QUESTION);
        assert_eq!(i.skill_id,"review/advisory");
        assert_eq!(i.declared_version.as_deref(),Some("v1"));
        assert_eq!(i.body,SKILL);
        assert_eq!(i.question,QUESTION);
        assert_eq!(i.route,"fixture:fixture-model");
        assert!(i.revision.starts_with("sha256:"));
        assert_eq!(i.destination,f.config.llm_providers["fixture"].base_url.as_ref().unwrap().as_str());
        assert_eq!(f.calls(),0);
        host.decide_skill("owned",&i.id,ReviewDecision::Approve).unwrap_or_else(|_|panic!("approve"));
        assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Saved{message_count:2}));
        assert_eq!(f.calls(),1);
        assert!(host.decide_skill("owned",&i.id,ReviewDecision::Approve).is_err());
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        assert_eq!(snapshot.messages.len(),2);
        assert_eq!(snapshot.messages[0].content.as_deref(),Some(QUESTION));
        assert_eq!(snapshot.messages[1].content.as_deref(),Some("Advisory: unconditional access needs owner review. Tests not run."));
        assert!(snapshot.messages.iter().all(|m|!m.content.as_deref().unwrap_or("").contains(SKILL)));
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn selected_skill_deny_wrong_replay_stale_and_ordinary_start_refuse_dispatch() {
        for kind in 0..8 {
            let mut f=Fixture::new().await;
            f.write_skill(SKILL);
            let host=f.open();
            let i=f.skill_intent(&host,QUESTION);
            match kind {
                0 => {host.decide_skill("owned",&i.id,ReviewDecision::Deny).unwrap_or_else(|_|panic!("deny"));}
                1 => {assert!(host.decide_skill("other",&i.id,ReviewDecision::Approve).is_err());}
                2 => {assert!(host.decide_skill("owned","wrong",ReviewDecision::Approve).is_err());}
                3 => {assert!(host.start("owned",&i.id,QUESTION.into()).is_err());}
                4 => {f.write_skill("# Changed reviewer");}
                5 => {f.config.skills.disabled.push("advisory".into()); f.write_config();}
                6 => {let p=f.config.llm_providers["fixture"].clone(); f.config.llm_providers.insert("alternate".into(),p); f.config.model=Some("alternate:fixture-model".into());f.write_config();}
                _ => {assert!(host.cancel("owned",&i.id));}
            }
            assert!(host.decide_skill("owned",&i.id,ReviewDecision::Approve).is_err());
            assert_eq!(f.calls(),0);
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        }
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn selected_skill_shared_claim_tool_review_and_cancel_or_stale_never_continue() {
        for change in 0..2 {
            let f=Fixture::new().await;
            f.write_skill(SKILL);
            let host=f.open();
            let second=f.open();
            let i=f.skill_intent(&host,QUESTION_TOOL);
            let competitor=f.skill_intent(&second,QUESTION);
            host.decide_skill("owned",&i.id,ReviewDecision::Approve).unwrap_or_else(|_|panic!("approve"));
            let pending=review(&host,&i.id).await;
            assert_eq!(f.calls(),1);
            assert!(second.decide_skill("owned",&competitor.id,ReviewDecision::Approve).is_err());
            if change==0 {
                assert!(host.cancel("owned",&i.id));
            }else{
                f.write_skill("# Changed reviewer");
                // Even an exact tool grant cannot authorize stale skill material.
                assert!(host.decide("owned",&i.id,&pending.id,ReviewDecision::Approve));
            }
            assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Failed(_)));
            assert_eq!(f.calls(),1);
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn terminal_saved_receipt_is_not_reused_for_replaced_session() {
        let f=Fixture::new().await;
        let host=f.open();
        let id=f.begin(&host);
        let r=review(&host,&id).await;
        assert!(host.decide("owned",&id,&r.id,ReviewDecision::Approve));
        assert!(matches!(finish(&host,&id).await,ReviewedAgentStatus::Saved{message_count:4}));
        nero_agent::session_scope::delete_http_session(&f.home,"owned").unwrap();
        nero_agent::session_scope::create_http_session(&f.home,"owned","Recreated",None).unwrap();
        assert!(matches!(host.poll("owned",&id).unwrap_or_else(|_|panic!("poll")),ReviewedAgentStatus::Failed(_)));
        assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        assert_eq!(f.calls(),2);
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn deny_cancel_stale_profile_or_session_never_forward_or_save() {
        for kind in 0..4 {
            let f = Fixture::new().await;
            let host = f.open();
            let id = f.begin(&host);
            let r = review(&host, &id).await;
            match kind {
                0 => assert!(host.decide("owned", &id, &r.id, ReviewDecision::Deny)),
                1 => assert!(host.cancel("owned", &id)),
                2 => {
                    let mut config = f.config.clone();
                    config.native_reviewed_agent = false;
                    nero_config::private_file::write_private_file(
                        &f.home.join("config.yaml"),
                        serde_yaml::to_string(&config).unwrap().as_bytes(),
                    )
                    .unwrap();
                    assert!(!host.decide("owned", &id, &r.id, ReviewDecision::Approve));
                }
                _ => {
                    // Force foreign mutation only in the disposable fixture;
                    // normal rename is refused by the live claim.
                    let conn = rusqlite::Connection::open(f.home.join("sessions.db")).unwrap();
                    conn.execute(
                        "UPDATE sessions SET title='foreign fixture' WHERE id='owned'",
                        [],
                    )
                    .unwrap();
                    assert!(!host.decide("owned", &id, &r.id, ReviewDecision::Approve));
                    host.cancel("owned", &id);
                }
            }
            assert!(matches!(
                finish(&host, &id).await,
                ReviewedAgentStatus::Failed(_)
            ));
            assert_eq!(f.calls(), 1);
            assert!(snapshot_http_session(&f.home, "owned")
                .unwrap()
                .messages
                .is_empty());
        }
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refuses_disabled_stale_loaded_key_and_unverified_destination() {
        let f = Fixture::new().await;
        let mut loaded = f.config.clone();
        loaded.native_reviewed_agent = false;
        assert!(NativeReviewedAgentHost::for_listener(f.home.clone(), &loaded).is_err());
        for key in [false, true] {
            let mut cfg = f.config.clone();
            let p = cfg.llm_providers.get_mut("fixture").unwrap();
            if key {
                p.api_key = Some("${UNAVAILABLE_FIXTURE_KEY}".into());
            } else {
                p.base_url = Some("https://outside.invalid/v1".into());
            }
            nero_config::private_file::write_private_file(
                &f.home.join("config.yaml"),
                serde_yaml::to_string(&cfg).unwrap().as_bytes(),
            )
            .unwrap();
            assert!(NativeReviewedAgentHost::open(f.home.clone()).is_err());
        }
        assert_eq!(f.calls(), 0);
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claim_checked_in_same_transaction_and_legacy_append_refuses_live_claim() {
        let f = Fixture::new().await;
        let context = NativeTextContext::from_explicit_profile(f.home.clone())
            .unwrap_or_else(|_| panic!("context"));
        let snap = snapshot_http_session(&f.home, "owned").unwrap();
        let ticket = Ticket {
            home: f.home.clone(),
            profile: context.stamp().unwrap_or_else(|_| panic!("stamp")),
            identity: snap.identity.clone(),
            revision: snap.revision,
            owner: Arc::downgrade(&context.config),
            session: "owned".into(),
            expires: Instant::now() + WORKER_TTL,
        };
        let claim = Claim::acquire(&ticket).unwrap_or_else(|_| panic!("claim"));
        let turn = vec![Message::user("fixture"), Message::assistant("result")];
        assert!(nero_agent::session_scope::append_http_agent_result(
            &f.home, "owned", &snap, "fixture", &turn, "fixture"
        )
        .is_err());
        let wrong = uuid::Uuid::new_v4().to_string();
        assert!(append_claimed_http_agent_result(
            &f.home, "owned", &snap, "fixture", &turn, "fixture", &wrong
        )
        .is_err());
        let conn = rusqlite::Connection::open(f.home.join("sessions.db")).unwrap();
        conn.execute(
            "UPDATE nero_native_turn_claims SET expires_at=0 WHERE session_id='owned'",
            [],
        )
        .unwrap();
        assert!(append_claimed_http_agent_result(
            &f.home,
            "owned",
            &snap,
            "fixture",
            &turn,
            "fixture",
            &claim.claim_id
        )
        .is_err());
        assert!(snapshot_http_session(&f.home, "owned")
            .unwrap()
            .messages
            .is_empty());
        assert_eq!(f.calls(), 0);
    }
    #[test]
    fn malformed_duplicate_and_wrong_model_responses_refuse() {
        for bytes in [
            br#"{"model":"fixture","model":"fixture","choices":[]}"#.as_slice(),
            br#"{"model":"other","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}]}"#.as_slice(),
            br#"{"model":"fixture","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{"id":"call","type":"function","function":{"name":"terminal","arguments":"{}"}}]}}]}"#.as_slice(),
        ]{assert!(parse_response(bytes,"fixture").is_err());}
    }
}

//! One scoped multi-step turn in the same native AgentLoop/claim lifecycle.
//! Only selected portable skills and a single bounded immediate project file.
//! Initial owner scope review is NOT permission to relay their content.
use super::{
    history::{ApprovedHistory, HistoryReview},
    memory_context::{ApprovedMemoryContext, MemoryContextReview},
    refused, reviewed_agent_config,
    selected_skill::selected_profile,
    ReviewedProjectAgent, Scope, MAX_QUESTION, MAX_REPLY,
};
use crate::{
    agent_loop::ToolRegistry,
    approval_broker::{ApprovalBroker, ReviewDecision, ScopedReadReview},
    approval_policy::{ApprovalCallback, ApprovalRequest},
    AgentLoop, InterruptController,
};
use futures::stream::BoxStream;
use nero_config::{
    curated_memory::Target,
    project_registry::{
        safe_reviewed_conversation_text, ProjectInventory, ProjectInventoryReview, ProjectStore,
        ReviewedProjectText,
    },
    SkillsSettings,
};
use nero_core::{
    AgentError, AgentResult, JsonSchema, LlmProvider, LlmResponse, Message, MessageRole,
    StreamChunk, ToolCall, ToolError, ToolSchema,
};
use nero_skills::{FileSkillStore, ReviewedPromptSkill};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(120);
const MAX_BODY: usize = 32 * 1024;
const MAX_SKILLS: usize = 4;
const MAX_TOOL_READS: usize = 2;

fn safe_part(input: &str) -> bool {
    !input.is_empty()
        && input.len() <= 128
        && !input.starts_with('.')
        && input
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
        && safe_reviewed_conversation_text(input)
}
fn skill_name(input: &str) -> bool {
    input.len() <= 256 && input.split('/').count() <= 4 && input.split('/').all(safe_part)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillArgs {
    name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileArgs {
    path: String,
}
#[derive(Clone, PartialEq, Eq)]
enum Selection {
    Skill(String),
    File(String),
}
impl Selection {
    fn tool(&self) -> &'static str {
        match self {
            Self::Skill(_) => "skill_view",
            Self::File(_) => "read_file",
        }
    }
    fn name(&self) -> &str {
        match self {
            Self::Skill(s) | Self::File(s) => s,
        }
    }
    fn from_call(call: &ToolCall) -> Option<Self> {
        if call.id.is_empty()
            || call.id.len() > 128
            || !call
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || call.function.arguments.len() > 1024
        {
            return None;
        }
        match call.function.name.as_str() {
            "skill_view" => serde_json::from_str::<SkillArgs>(&call.function.arguments)
                .ok()
                .filter(|a| skill_name(&a.name))
                .map(|a| Self::Skill(a.name)),
            "read_file" => serde_json::from_str::<FileArgs>(&call.function.arguments)
                .ok()
                .filter(|a| safe_part(&a.path))
                .map(|a| Self::File(a.path)),
            _ => None,
        }
    }
    fn arguments(&self) -> Value {
        match self {
            Self::Skill(s) => json!({"name":s}),
            Self::File(s) => json!({"path":s}),
        }
    }
}
struct Binding {
    scope: Scope,
    hash: [u8; 32],
    route: String,
    model: String,
    destination: String,
    skills: Vec<String>,
    policy: SkillsSettings,
    question: String,
    expires: Instant,
}
impl Binding {
    fn current(&self) -> bool {
        self.expires > Instant::now()
            && self.scope.current()
            && selected_profile(&self.scope.home).is_ok_and(|p| {
                p.hash == self.hash
                    && p.route == self.route
                    && p.model == self.model
                    && p.destination == self.destination
            })
            && self.scope.current()
            && self.expires > Instant::now()
    }
    fn matches(&self, scope: &Scope, model: &str, p: &dyn LlmProvider) -> bool {
        self.scope.home == scope.home
            && self.scope.session == scope.session
            && self.scope.identity == scope.identity
            && self.scope.revision == scope.revision
            && self.model == model
            && p.reviewed_local_destination().is_some_and(|(r, e)| {
                r == self.route && e == format!("{}/chat/completions", self.destination)
            })
            && self.current()
    }
}
pub struct ScopedTurnReview {
    binding: Binding,
    project: ProjectInventoryReview,
    history: Option<HistoryReview>,
    memory: Option<MemoryContextReview>,
}
impl ScopedTurnReview {
    pub fn prepare(
        home: PathBuf,
        session: String,
        project: &str,
        skills: Vec<String>,
        question: String,
        include_history: bool,
        memory_target: Option<Target>,
    ) -> Result<Self, AgentError> {
        if question.trim().is_empty()
            || question.len() > MAX_QUESTION
            || question.contains('\0')
            || skills.is_empty()
            || skills.len() > MAX_SKILLS
            || skills.iter().any(|s| !skill_name(s))
            || skills
                .iter()
                .enumerate()
                .any(|(i, s)| skills[..i].contains(s))
        {
            return Err(refused());
        }
        let scope = Scope::new(home, session)?;
        let profile = selected_profile(&scope.home)?;
        let project = ProjectStore::open(&scope.home)
            .and_then(|s| s.review_inventory(project))
            .map_err(|_| refused())?;
        let history = if include_history {
            Some(HistoryReview::prepare(
                scope.home.clone(),
                scope.session.clone(),
                question.clone(),
            )?)
        } else {
            None
        };
        let memory = memory_target
            .map(|target| {
                MemoryContextReview::prepare(
                    scope.home.clone(),
                    scope.session.clone(),
                    target,
                    question.clone(),
                )
            })
            .transpose()?;
        if memory.as_ref().is_some_and(|m| !m.matches_scope(&scope)) {
            return Err(refused());
        }
        let binding = Binding {
            scope,
            hash: profile.hash,
            route: profile.route,
            model: profile.model,
            destination: profile.destination,
            skills,
            policy: profile.config.skills,
            question,
            expires: Instant::now() + TTL,
        };
        let result = Self {
            binding,
            project,
            history,
            memory,
        };
        if !result.still_current() {
            return Err(refused());
        }
        Ok(result)
    }
    pub fn project_id(&self) -> &str {
        self.project.project_id()
    }
    pub fn folder(&self) -> &Path {
        self.project.path()
    }
    pub fn skills(&self) -> &[String] {
        &self.binding.skills
    }
    pub fn question(&self) -> &str {
        &self.binding.question
    }
    pub fn history(&self) -> Option<&[Message]> {
        self.history.as_ref().map(HistoryReview::history)
    }
    pub fn memory(&self) -> Option<&MemoryContextReview> {
        self.memory.as_ref()
    }
    pub fn route(&self) -> &str {
        &self.binding.route
    }
    pub fn destination(&self) -> &str {
        &self.binding.destination
    }
    pub fn revision(&self) -> [u8; 32] {
        self.binding.scope.revision
    }
    pub fn still_current(&self) -> bool {
        self.binding.current()
            && self
                .history
                .as_ref()
                .is_none_or(|h| h.revision() == self.revision() && h.still_current())
            && self
                .memory
                .as_ref()
                .is_none_or(|m| m.matches_scope(&self.binding.scope) && m.still_current())
            && ProjectStore::open(&self.binding.scope.home)
                .is_ok_and(|s| s.inventory_review_current(&self.project))
            && self.binding.current()
    }
    /// Explicit owner selected root permits a bounded local metadata inventory;
    /// no file body or skill is relayed without its own subsequent review.
    pub fn approve(self) -> Result<ApprovedScopedTurn, AgentError> {
        if !self.still_current() {
            return Err(refused());
        }
        let inventory = ProjectStore::open(&self.binding.scope.home)
            .and_then(|s| s.inventory_reviewed(self.project))
            .map_err(|_| refused())?;
        let history = self.history.map(HistoryReview::approve).transpose()?;
        let memory = self.memory.map(MemoryContextReview::approve).transpose()?;
        if !self.binding.current() {
            return Err(refused());
        }
        Ok(ApprovedScopedTurn {
            binding: self.binding,
            inventory,
            history,
            memory,
        })
    }
}
pub struct ApprovedScopedTurn {
    binding: Binding,
    inventory: ProjectInventory,
    history: Option<ApprovedHistory>,
    memory: Option<ApprovedMemoryContext>,
}
enum Artifact {
    Skill(ReviewedPromptSkill),
    File(ReviewedProjectText),
}
impl Artifact {
    fn body(&self) -> &str {
        match self {
            Self::Skill(s) => s.body(),
            Self::File(f) => f.text(),
        }
    }
    fn revision(&self) -> String {
        match self {
            Self::Skill(s) => s.revision().to_owned(),
            Self::File(f) => format!("{:x}", Sha256::digest(f.text().as_bytes())),
        }
    }
    fn current(&self, b: &Binding) -> bool {
        match self {
            Self::Skill(s) => FileSkillStore::new(b.scope.home.join("skills"))
                .reviewed_prompt_at(s.id(), &b.policy)
                .is_ok_and(|now| now == *s),
            Self::File(f) => {
                ProjectStore::open(&b.scope.home).is_ok_and(|store| store.artifact_exact_current(f))
            }
        }
    }
}
struct Captured {
    call: ToolCall,
    selection: Selection,
    artifact: Artifact,
    result: String,
    approved: bool,
}
struct TurnState {
    inventory: Option<ProjectInventory>,
    pending: Option<ToolCall>,
    prepared: Option<Captured>,
    completed: Vec<Captured>,
    failed: bool,
}
struct Runtime {
    binding: Binding,
    history: Option<ApprovedHistory>,
    memory: Option<ApprovedMemoryContext>,
    state: Mutex<TurnState>,
    broker: Arc<ApprovalBroker>,
    external_current: Arc<dyn Fn() -> bool + Send + Sync>,
    interrupt: InterruptController,
    started: AtomicBool,
}
impl Runtime {
    fn scope_current(&self) -> bool {
        !self.interrupt.is_interrupted()
            && (self.external_current)()
            && self.binding.current()
            && self.history.as_ref().is_none_or(ApprovedHistory::current)
            && self
                .memory
                .as_ref()
                .is_none_or(ApprovedMemoryContext::current)
    }
    fn state_current(&self, s: &TurnState) -> bool {
        !s.failed
            && s.inventory.as_ref().is_none_or(|i| {
                ProjectStore::open(&self.binding.scope.home)
                    .is_ok_and(|store| store.inventory_entries(i).is_ok())
            })
            && s.prepared
                .as_ref()
                .is_none_or(|p| p.artifact.current(&self.binding))
            && s.completed
                .iter()
                .all(|p| p.artifact.current(&self.binding))
    }
    fn current(&self) -> bool {
        self.scope_current()
            && self.state.lock().is_ok_and(|s| self.state_current(&s))
            && self.scope_current()
    }
    fn fail(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.failed = true;
            s.prepared = None;
        }
    }
    fn prepare(&self, request: &ApprovalRequest) -> Option<ScopedReadReview> {
        if !self.scope_current() {
            return None;
        }
        let mut s = self.state.lock().ok()?;
        if !self.state_current(&s) || s.prepared.is_some() {
            return None;
        }
        let call = s.pending.take()?;
        let selection = Selection::from_call(&call)?;
        if request.session_id != self.binding.scope.session
            || request.call_id != call.id
            || request.tool_name != selection.tool()
            || request.arguments != selection.arguments()
        {
            return None;
        }
        let artifact = match &selection {
            Selection::Skill(name) => {
                if !self.binding.skills.contains(name)
                    || s.completed
                        .iter()
                        .any(|c| matches!(c.selection, Selection::Skill(_)))
                {
                    return None;
                }
                Artifact::Skill(
                    FileSkillStore::new(self.binding.scope.home.join("skills"))
                        .reviewed_prompt_at(name, &self.binding.policy)
                        .ok()?,
                )
            }
            Selection::File(name) => {
                let store = ProjectStore::open(&self.binding.scope.home).ok()?;
                let review = store.review_text(s.inventory.take()?, name).ok()?;
                Artifact::File(store.read_reviewed_artifact(review).ok()?)
            }
        };
        if artifact.body().len() > MAX_BODY
            || !safe_reviewed_conversation_text(artifact.body())
            || !artifact.current(&self.binding)
            || !self.scope_current()
        {
            return None;
        }
        let revision = artifact.revision();
        let body = artifact.body().to_owned();
        let result =
            json!({"name":selection.name(),"revision":revision,"content":body}).to_string();
        // Escaping may grow bytes. Never relay an unbounded formatted result.
        if result.len() > 64 * 1024 {
            return None;
        }
        let projection = ScopedReadReview {
            id: String::new(),
            tool: selection.tool(),
            name: selection.name().into(),
            revision,
            body,
            destination: self.binding.destination.clone(),
        };
        s.prepared = Some(Captured {
            call,
            selection,
            artifact,
            result,
            approved: false,
        });
        Some(projection)
    }
    fn dispatch(&self, tool: &str, args: Value) -> Result<String, ToolError> {
        let err = || ToolError::ExecutionFailed("Reviewed scoped read unavailable.".into());
        if !self.scope_current() {
            return Err(err());
        }
        let mut s = self.state.lock().map_err(|_| err())?;
        if !self.state_current(&s) {
            return Err(err());
        }
        let p = s.prepared.take().ok_or_else(err)?;
        if !p.approved
            || p.selection.tool() != tool
            || p.selection.arguments() != args
            || !self.scope_current()
        {
            s.failed = true;
            return Err(err());
        }
        let result = p.result.clone();
        s.completed.push(p);
        Ok(result)
    }
}
/// Opaque controller retained by the SAME native host worker and claim.
/// Separate scoped review methods are unavailable to generic tool approval.
#[derive(Clone)]
pub struct ScopedToolController(Arc<Runtime>);
impl ScopedToolController {
    pub fn new(
        approved: ApprovedScopedTurn,
        broker: Arc<ApprovalBroker>,
        interrupt: InterruptController,
        external_current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Self, AgentError> {
        let runtime = Arc::new(Runtime {
            binding: approved.binding,
            history: approved.history,
            memory: approved.memory,
            state: Mutex::new(TurnState {
                inventory: Some(approved.inventory),
                pending: None,
                prepared: None,
                completed: Vec::new(),
                failed: false,
            }),
            broker,
            external_current,
            interrupt,
            started: AtomicBool::new(false),
        });
        if !runtime.current() {
            return Err(refused());
        }
        Ok(Self(runtime))
    }
    pub fn still_current(&self) -> bool {
        self.0.current()
    }
    pub fn review(&self) -> Option<ScopedReadReview> {
        if !self.0.current() {
            return None;
        }
        let review = self
            .0
            .broker
            .scoped_review(&self.0.binding.scope.home, &self.0.binding.scope.session)?;
        self.0.current().then_some(review)
    }
    /// Bind a literal pending projection to the exact conversation snapshot
    /// the owner UI will display. No new data read or grant is issued here.
    pub fn review_matches(
        &self,
        id: &str,
        snapshot: Option<&crate::session_scope::HttpSessionSnapshot>,
    ) -> bool {
        let scope = &self.0.binding.scope;
        if snapshot.is_some_and(|s| s.identity != scope.identity || s.revision != scope.revision) {
            return false;
        }
        self.review().is_some_and(|r| r.id == id)
    }
    pub fn decide(&self, id: &str, decision: ReviewDecision) -> bool {
        if !self.0.current() {
            self.0.interrupt.interrupt(None);
            self.0.broker.cancel_all();
            return false;
        }
        self.0.broker.decide_scoped(
            &self.0.binding.scope.home,
            &self.0.binding.scope.session,
            id,
            decision,
        )
    }
    /// Trusted worker lifecycle cleanup after terminal commit/failure. The
    /// owner projection cannot retain content or keep the claim alive.
    pub fn close_receipts(&self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.failed = true;
            state.inventory = None;
            state.pending = None;
            state.prepared = None;
            state.completed.clear();
        }
        self.0.broker.cancel_all();
    }
    fn callback(&self) -> ApprovalCallback {
        let runtime = self.0.clone();
        Arc::new(move |request| {
            let outcome = (|| {
                let projection = runtime.prepare(request)?;
                let wait = runtime
                    .broker
                    .scoped_callback(
                        runtime.binding.scope.home.clone(),
                        runtime.binding.scope.session.clone(),
                        request,
                        projection,
                    )
                    .ok()?;
                if !runtime.current() {
                    return None;
                }
                let grant = wait()?;
                if !runtime.current() {
                    return None;
                }
                let mut state = runtime.state.lock().ok()?;
                let prepared = state.prepared.as_mut()?;
                if prepared.call.id != request.call_id
                    || prepared.selection.arguments() != request.arguments
                {
                    return None;
                }
                prepared.approved = true;
                Some(grant)
            })();
            if outcome.is_none() {
                runtime.fail();
            }
            outcome
        })
    }
}
struct ScopedProvider {
    runtime: Arc<Runtime>,
    inner: Arc<dyn LlmProvider>,
    schemas: Vec<ToolSchema>,
    prompt: String,
    prior: Vec<Message>,
}
#[async_trait::async_trait]
impl LlmProvider for ScopedProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        _: Option<f64>,
        model: Option<&str>,
        extra: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let b = &self.runtime.binding;
        if !self.runtime.current()
            || model != Some(b.model.as_str())
            || max_tokens != Some(1024)
            || extra.is_some()
            || tools != self.schemas.as_slice()
            || !b.matches(&b.scope, &b.model, self.inner.as_ref())
        {
            return Err(refused());
        }
        let index = 1 + self.prior.len();
        if messages.len() <= index
            || messages[0] != Message::system(&self.prompt)
            || messages[1..index] != self.prior[..]
            || messages[index] != Message::user(&b.question)
        {
            return Err(refused());
        }
        let count = {
            let state = self.runtime.state.lock().map_err(|_| refused())?;
            if state.pending.is_some()
                || state.prepared.is_some()
                || messages.len() != index + 1 + state.completed.len() * 2
            {
                return Err(refused());
            }
            for (i, c) in state.completed.iter().enumerate() {
                if messages[index + 1 + i * 2]
                    != Message::assistant_with_tool_calls(None, vec![c.call.clone()])
                    || messages[index + 2 + i * 2] != Message::tool_result(&c.call.id, &c.result)
                {
                    return Err(refused());
                }
            }
            state.completed.len()
        };
        let response = tokio::select! {biased;
            _=async{while !self.runtime.interrupt.is_interrupted(){tokio::time::sleep(Duration::from_millis(10)).await;}}=>return Err(refused()),
            result=tokio::time::timeout(Duration::from_secs(5),self.inner.chat_completion(messages,tools,max_tokens,None,Some(&b.model),None))=>result.map_err(|_|refused())?.map_err(|_|refused())?,
        };
        if !self.runtime.current()
            || response.message.role != MessageRole::Assistant
            || response.message.reasoning_content.is_some()
        {
            return Err(refused());
        }
        match response.message.tool_calls.as_deref().unwrap_or_default() {
            [] if response.finish_reason.as_deref() == Some("stop")
                && response
                    .message
                    .content
                    .as_ref()
                    .is_some_and(|s| !s.trim().is_empty() && s.len() <= MAX_REPLY) =>
            {
                Ok(response)
            }
            [call]
                if count < MAX_TOOL_READS
                    && response.finish_reason.as_deref() == Some("tool_calls")
                    && response
                        .message
                        .content
                        .as_deref()
                        .is_none_or(str::is_empty) =>
            {
                let selection = Selection::from_call(call).ok_or_else(refused)?;
                let mut state = self.runtime.state.lock().map_err(|_| refused())?;
                if state
                    .completed
                    .iter()
                    .any(|c| c.call.id == call.id || c.selection.tool() == selection.tool())
                    || matches!(&selection,Selection::Skill(name) if !b.skills.contains(name))
                {
                    return Err(refused());
                }
                state.pending = Some(call.clone());
                Ok(response)
            }
            _ => Err(refused()),
        }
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
        Box::pin(futures::stream::once(async { Err(refused()) }))
    }
}
impl ReviewedProjectAgent {
    /// Same AgentLoop, selected profile, provider and existing owner claim.
    /// Result omits raw tool bodies before the ordinary exact receipt append.
    pub async fn run_scoped(
        self,
        controller: ScopedToolController,
    ) -> Result<(AgentResult, ScopedToolController), AgentError> {
        let runtime = controller.0.clone();
        let b = &runtime.binding;
        if runtime.started.swap(true, Ordering::AcqRel)
            || !runtime.current()
            || !b.matches(&self.scope, &self.model, self.provider.as_ref())
            || runtime
                .history
                .as_ref()
                .is_some_and(|h| !h.matches(&self.scope, &self.model, self.provider.as_ref()))
            || runtime
                .memory
                .as_ref()
                .is_some_and(|m| !m.matches(&self.scope, &self.model, self.provider.as_ref()))
        {
            return Err(refused());
        }
        let mut registry = ToolRegistry::new();
        for (tool,key,description) in [
            ("skill_view","name","Load one selected portable skill by exact qualified name. Requires owner content review."),
            ("read_file","path","Read one safe immediate registered project root text file. Requires owner content review. No pagination or alternate paths."),
        ]{
            let schema=ToolSchema::new(tool,description,JsonSchema::object([(key.to_owned(),json!({"type":"string"}))].into_iter().collect(),vec![key.to_owned()]));
            let state=runtime.clone();
            registry.register(tool,schema,Arc::new(move|args|state.dispatch(tool,args)));
        }
        let schemas = registry.schemas();
        let prompt=format!("You are Nero. Answer the owner's request from observed evidence. Selected portable skill IDs: {}. Use skill_view for an applicable selected skill, and read_file for one immediate file in the selected registered project. Each content read requires separate owner approval. No commands, writes, tests or other tools; never claim executed work.",b.skills.join(", "));
        let mut prior = runtime
            .history
            .as_ref()
            .map(|h| h.messages().to_vec())
            .unwrap_or_default();
        if let Some(memory) = runtime.memory.as_ref() {
            prior.push(Message::user(memory.context_message()));
        }
        let provider = Arc::new(ScopedProvider {
            runtime: runtime.clone(),
            inner: self.provider,
            schemas,
            prompt: prompt.clone(),
            prior: prior.clone(),
        });
        let mut config = reviewed_agent_config(&self.scope, self.model, self.approval, 3);
        config.skill_settings = b.policy.clone();
        let agent = AgentLoop::with_interrupt(config, Arc::new(registry), provider, self.interrupt)
            .with_host_reviewed_prompt(prompt)
            .with_approval_callback(controller.callback());
        let mut messages = prior;
        messages.push(Message::user(&b.question));
        let mut result = agent.run(messages, None).await?;
        if !result.finished_naturally || result.interrupted || !runtime.current() {
            return Err(refused());
        }
        // Preserve structural correlation but never write the read body,
        // approved artifact name or revision directly to session history.
        let start = result
            .messages
            .iter()
            .rposition(|m| {
                m.role == MessageRole::User && m.content.as_deref() == Some(b.question.as_str())
            })
            .ok_or_else(refused)?;
        let mut correlation = std::collections::HashMap::new();
        for message in result.messages.iter_mut().skip(start + 1) {
            if let Some(calls) = message.tool_calls.as_mut() {
                for call in calls {
                    let fresh = uuid::Uuid::new_v4().to_string();
                    if correlation.insert(call.id.clone(), fresh.clone()).is_some() {
                        return Err(refused());
                    }
                    call.id = fresh;
                    call.function.arguments = "{}".into();
                }
            }
            if message.role == MessageRole::Tool {
                let id = message
                    .tool_call_id
                    .as_ref()
                    .and_then(|id| correlation.remove(id))
                    .ok_or_else(refused)?;
                message.tool_call_id = Some(id);
                message.content = Some("Reviewed tool result omitted from saved history.".into());
            }
        }
        if !correlation.is_empty() {
            return Err(refused());
        }
        Ok((result, controller))
    }
}

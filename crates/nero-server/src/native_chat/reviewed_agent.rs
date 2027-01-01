//! Shared native host for the real bounded AgentLoop adapter. Deliberately
//! unconnected to UI/routes until independent review and acceptance.
//! Explicit selected-profile opt-in, literal unauthenticated loopback,
//! one intent/worker, exact existing native SQLite turn claim, exact broker
//! review, and atomic claim + history CAS persistence. No ambient routes.
use super::*;
use futures::{stream::BoxStream,FutureExt};
use nero_skills::{ReviewedPortableSkillCreate,PortableSkillCreateOutcome,ReviewedPortableSkillPatch,PortableSkillPatchOutcome};
use nero_agent::{
    approval_broker::{ApprovalBroker, ApprovalReview, ReviewDecision, ScopedReadReview,ScopedMemoryWriteReview,ScopedSkillCreateReview,ScopedSkillPatchReview},
    host_reviewed_agent::{ReviewedProjectAgent, ReviewedRequestBudget, SelectedSkillReview, ApprovedSkillContext,
        ProjectContextReview, ApprovedProjectContext, ReviewedSkillCompletion, ReviewedProjectContextCompletion,
        MemoryContextReview, ApprovedMemoryContext, ReviewedMemoryContextCompletion,
        HistoryReview, ApprovedHistory, ReviewedHistoryCompletion,
        ScopedTurnReview,ApprovedScopedTurn,ScopedToolController},
    session_scope::{append_claimed_http_agent_result_with_receipt,CommittedHttpAgentResult},
    InterruptController,
};
use nero_config::local_model_setup::{AgentTimingMode,AgentTimingScope,capture_agent_timing_scope};
#[cfg(unix)]
use nero_agent::{
    host_reviewed_agent::{ProfileContextReview,ApprovedProfileContext,ReviewedProfileContextCompletion,ProfilePolicyCurrentProof,ProfileSkillTurn},
    session_scope::{context_preference::AbsentContextPreference,append_claimed_profile_agent_result_with_guarded_receipt},
};

#[cfg(unix)]
use nero_config::profile_context_policy::ProfileContextMode;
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
    timing:Arc<AgentTimingScope>,
    #[cfg(unix)]
    profile_absence:Option<Arc<AbsentContextPreference>>,
    #[cfg(unix)]
    profile_proof:Option<ProfilePolicyCurrentProof>,
}
impl Guard {
    fn verify_non_db(&self)->Result<ProfileStamp,ChatFailure>{
        if self.interrupt.is_interrupted()||Instant::now()>=self.ticket.expires{return Err(ChatFailure::conflict());}
        let stamp=self.context.stamp()?;
        if !self.timing.still_current(&self.context.home)||self.context.stamp()?!=stamp{return Err(ChatFailure::reload_required());}
        local_provider_config(&self.context.config)?;
        #[cfg(unix)]
        if self.profile_proof.as_ref().is_some_and(|p|!p.sources_current()){return Err(ChatFailure::conflict());}
        if self.interrupt.is_interrupted()||Instant::now()>=self.ticket.expires{return Err(ChatFailure::conflict());}
        Ok(stamp)
    }
    fn verify(&self) -> Result<HttpSessionSnapshot, ChatFailure> {
        let stamp=self.verify_non_db()?;
        #[cfg(unix)]
        if self.profile_absence.as_ref().is_some_and(|p|!p.still_current())||self.profile_proof.as_ref().is_some_and(|p|!p.current()){return Err(ChatFailure::conflict());}
        self.claim.still_owned()?;
        let snapshot=verify_snapshot(&self.ticket)?;
        #[cfg(unix)]
        if self.profile_absence.as_ref().is_some_and(|p|!p.still_current())||self.profile_proof.as_ref().is_some_and(|p|!p.current()){return Err(ChatFailure::conflict());}
        if self.verify_non_db()?!=stamp{return Err(ChatFailure::conflict());}
        Ok(snapshot)
    }
}
struct LoopbackProvider {
    guard: Arc<Guard>,
    allowed_create_skill:Option<String>,
    allowed_patch_skill:Option<String>,
    allowed_selected_paths:Option<Vec<String>>,
    allowed_profile_skill_names:Option<Vec<String>>,
    request_budget:ReviewedRequestBudget,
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
        let memory_enabled=self.allowed_selected_paths.is_none()&&self.allowed_create_skill.is_none()&&self.allowed_patch_skill.is_none()&&tools.len()==3&&tools.iter().any(|t|t.name=="memory");
        let skill_enabled=self.allowed_selected_paths.is_none()&&(self.allowed_create_skill.is_some()||self.allowed_patch_skill.is_some())&&tools.len()==3&&tools.iter().any(|t|t.name=="skill_manage");
        let scoped=self.allowed_profile_skill_names.is_none()&&matches!(tools.len(),2|3)&&tools.iter().any(|t|t.name=="skill_view")&&tools.iter().any(|t|t.name=="read_file")
            &&(tools.len()==2&&self.allowed_create_skill.is_none()&&self.allowed_patch_skill.is_none()||memory_enabled||skill_enabled);
        let aggregate=self.allowed_profile_skill_names.is_none()&&self.allowed_selected_paths.is_none()&&self.allowed_create_skill.is_none()&&self.allowed_patch_skill.is_none()&&tools.len()==1&&tools[0].name=="project_summary";
        let profile_skill=if let Some(names)=self.allowed_profile_skill_names.as_ref(){
            let aggregate_parameters=json!({"type":"object","properties":{},"required":[],"additionalProperties":false});
            let skill_parameters=json!({"type":"object","properties":{"name":{"type":"string","enum":names}},"required":["name"],"additionalProperties":false});
            if names.is_empty()||self.allowed_selected_paths.is_some()||self.allowed_create_skill.is_some()||self.allowed_patch_skill.is_some()
                ||tools.len()!=2||!tools.iter().any(|t|t.name=="project_summary"&&serde_json::to_value(&t.parameters).ok()==Some(aggregate_parameters.clone()))
                ||!tools.iter().any(|t|t.name=="skill_view"&&serde_json::to_value(&t.parameters).ok()==Some(skill_parameters.clone())){
                return Err(rejected());
            }
            true
        }else{false};
        if let Some(paths)=self.allowed_selected_paths.as_ref(){
            if tools.len()!=2||!tools.iter().any(|t|t.name=="skill_view")||!tools.iter().any(|t|t.name=="read_file"&&
                serde_json::to_value(&t.parameters).ok().and_then(|v|v.pointer("/properties/path/enum").cloned())==Some(json!(paths))){
                return Err(rejected());
            }
        }
        if model != Some(config.model.as_str())
            || extra.is_some()
            || max_tokens != Some(1024)
            || !(scoped||aggregate||profile_skill)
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
            "tools":tools.iter().map(|t|json!({"type":"function","function":{"name":t.name,"description":t.description,"parameters":t.parameters}})).collect::<Vec<_>>()});
        if (self.allowed_selected_paths.is_some()||profile_skill)&&serde_json::to_vec(&body).map_err(|_|rejected())?.len()>256*1024{return Err(rejected());}
        // Only read-only schema families may use the held timing allowance.
        // The transport also independently bounds the same original turn;
        // outer AgentLoop wrapper owns cancellation and complete-response wait.
        let deadline=self.request_budget.for_read_only(!memory_enabled&&!skill_enabled)
            .deadline().ok_or_else(rejected)?;
        let remaining=deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero(){return Err(rejected());}
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(remaining)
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
        parse_response_held_modes(&bytes,&config.model,scoped,memory_enabled,self.allowed_create_skill.as_deref().filter(|_|skill_enabled),self.allowed_patch_skill.as_deref().filter(|_|skill_enabled),self.allowed_selected_paths.as_deref(),self.allowed_profile_skill_names.as_deref())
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
#[cfg(test)]
fn parse_response(bytes: &[u8], model: &str) -> Result<LlmResponse, AgentError> {parse_response_mode(bytes,model,false,false,None)}
fn parse_response_mode(bytes: &[u8], model: &str,scoped:bool,memory_enabled:bool,create_skill:Option<&str>) -> Result<LlmResponse, AgentError> {
    parse_response_scoped_mode(bytes,model,scoped,memory_enabled,create_skill,None,None)
}
fn parse_response_scoped_mode(bytes: &[u8], model: &str,scoped:bool,memory_enabled:bool,create_skill:Option<&str>,patch_skill:Option<&str>,selected_paths:Option<&[String]>) -> Result<LlmResponse, AgentError> {
    parse_response_held_modes(bytes,model,scoped,memory_enabled,create_skill,patch_skill,selected_paths,None)
}
fn parse_response_held_modes(bytes:&[u8],model:&str,scoped:bool,memory_enabled:bool,create_skill:Option<&str>,patch_skill:Option<&str>,selected_paths:Option<&[String]>,profile_skill_names:Option<&[String]>)->Result<LlmResponse,AgentError>{
    if profile_skill_names.is_some_and(|names|names.is_empty()||scoped||memory_enabled||create_skill.is_some()||patch_skill.is_some()||selected_paths.is_some()){return Err(rejected());}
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
    if profile_skill_names.is_some()&&!msg.as_object().is_some_and(|m|m.keys().all(|k|
        matches!(k.as_str(),"role"|"content"|"tool_calls"|"function_call"|"reasoning_content"|"refusal"))){return Err(rejected());}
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
            if profile_skill_names.is_some()&&(!call.as_object().is_some_and(|c|c.len()==3&&c.keys().all(|k|matches!(k.as_str(),"id"|"type"|"function")))
                ||!function.as_object().is_some_and(|f|f.len()==2&&f.keys().all(|k|matches!(k.as_str(),"name"|"arguments")))){return Err(rejected());}
            if id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                || if let Some(names)=profile_skill_names{
                    match name{
                        "project_summary"=>args.trim()!="{}",
                        "skill_view"=>args.len()>1024||serde_json::from_str::<UniqueJson>(args).ok().is_none_or(|UniqueJson(v)|
                            !v.as_object().is_some_and(|p|p.len()==1&&p.get("name").and_then(Value::as_str).is_some_and(|n|names.iter().any(|id|id==n)))),
                        _=>true,
                    }
                }else if scoped {
                    if name=="memory"&&memory_enabled{
                        args.len()>8192||serde_json::from_str::<UniqueJson>(args).ok().is_none_or(|UniqueJson(value)|
                            !value.as_object().is_some_and(|p|p.len()==3&&p.get("action").and_then(Value::as_str)==Some("add")
                                &&p.get("target").and_then(Value::as_str).is_some()&&p.get("content").and_then(Value::as_str).is_some()))
                    }else if name=="skill_manage"&&patch_skill.is_some(){
                        args.len()>64*1024||serde_json::from_str::<UniqueJson>(args).ok().is_none_or(|UniqueJson(value)|
                            !value.as_object().is_some_and(|p|p.len()==5&&p.get("action").and_then(Value::as_str)==Some("patch")
                                &&p.get("name").and_then(Value::as_str)==patch_skill
                                &&p.get("expected_revision").and_then(Value::as_str).is_some_and(|r|r.len()==71&&r.starts_with("sha256:"))
                                &&["old_string","new_string"].iter().all(|k|p.get(*k).and_then(Value::as_str).is_some_and(|v|v.len()<=nero_skills::MAX_REVIEWED_PROMPT_SKILL_BYTES))))
                    }else if name=="skill_manage"&&create_skill.is_some(){
                        args.len()>64*1024||serde_json::from_str::<UniqueJson>(args).ok().is_none_or(|UniqueJson(value)|
                            !value.as_object().is_some_and(|p|p.len()==3&&p.get("action").and_then(Value::as_str)==Some("create")
                                &&p.get("name").and_then(Value::as_str)==create_skill
                                &&p.get("content").and_then(Value::as_str).is_some_and(|doc|doc.len()<=2*nero_skills::MAX_REVIEWED_PROMPT_SKILL_BYTES)))
                    }else{
                        let key=match name{"skill_view"=>"name","read_file"=>"path",_=>return Err(rejected())};
                        args.len()>1024||serde_json::from_str::<UniqueJson>(args).ok().is_none_or(|UniqueJson(value)|
                            !value.as_object().is_some_and(|p|p.len()==1&&p.get(key).and_then(Value::as_str).is_some_and(|v|name!="read_file"||selected_paths.is_none_or(|paths|paths.iter().any(|p|p==v)))))
                    }
                }else{name!="project_summary"||args.trim()!="{}"}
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
/// Literal owner-reviewed prior visible conversation. May contain echoes
/// of previously approved private content. Never log or expose cross-session.
pub struct ReviewedHistoryIntent {
    pub id:String,
    pub revision:[u8;32],
    pub history:Vec<Message>,
    pub question:String,
    pub route:String,
    pub destination:String,
}
/// Held default profile context with separately reviewed exact visible
/// history. Render literally only in the current selected owner view.
#[cfg(unix)]
pub struct ReviewedProfileHistoryIntent{
    pub id:String,pub revision:[u8;32],pub prompt:String,pub history:Vec<Message>,
    pub question:String,pub route:String,pub destination:String,
}
#[cfg(unix)]
pub enum HeldProfileDefaultSubmission{
    Started(ReviewedIntent),
    HistoryReview(ReviewedProfileHistoryIntent),
}
/// Exact selected local scope; content reads require separate owner decisions.
pub struct ReviewedScopedMemory{
    pub target:nero_config::curated_memory::Target,
    pub revision:String,
    pub body:String,
}
pub struct ReviewedScopedIntent{
    pub id:String,pub project_id:String,pub folder:PathBuf,pub skills:Vec<String>,
    pub history:Option<Vec<Message>>,pub memory:Option<ReviewedScopedMemory>,pub revision:[u8;32],pub question:String,
    pub route:String,pub destination:String,
    pub write_target:Option<nero_config::curated_memory::Target>,pub write_revision:Option<String>,
    pub create_skill:Option<String>,pub create_revision:Option<String>,
    pub patch_skill:Option<String>,pub patch_revision:Option<String>,
    pub selected_files:Option<Vec<nero_config::project_registry::SelectedProjectFileMetadata>>,
}
enum IntentAttachment {
    Skill(SkillIntent),
    Project(ProjectContextReview),
    Memory(MemoryContextReview),
    History(HistoryReview),
    #[cfg(unix)]
    Profile{review:ProfileContextReview,absence:Arc<AbsentContextPreference>},
    Scoped(ScopedTurnReview),
}
enum ApprovedAttachment {
    Skill(ApprovedSkillContext),
    Project(ApprovedProjectContext),
    Memory(ApprovedMemoryContext),
    History(ApprovedHistory),
    #[cfg(unix)]
    Profile{context:ApprovedProfileContext,absence:Arc<AbsentContextPreference>},
    Scoped(ApprovedScopedTurn),
}
enum TurnCompletion {
    Skill(ReviewedSkillCompletion),
    Project(ReviewedProjectContextCompletion),
    Memory(ReviewedMemoryContextCompletion),
    History(ReviewedHistoryCompletion),
    #[cfg(unix)]
    Profile(ReviewedProfileContextCompletion),
    #[cfg(unix)]
    ProfileSkill(ProfileSkillTurn),
    Scoped(ScopedToolController),
}
impl TurnCompletion {
    fn still_current(&self) -> bool {
        match self {Self::Skill(c)=>c.still_current(),Self::Project(c)=>c.still_current(),Self::Memory(c)=>c.still_current(),Self::History(c)=>c.still_current(),#[cfg(unix)] Self::Profile(c)=>c.still_current(),#[cfg(unix)] Self::ProfileSkill(c)=>c.completion_current(),Self::Scoped(c)=>c.still_current()}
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
struct ScopedCleanup(Option<ScopedToolController>);
impl Drop for ScopedCleanup{
    fn drop(&mut self){if let Some(controller)=self.0.take(){controller.close_receipts();}}
}
#[derive(Clone,Copy,PartialEq,Eq)]
pub enum MemoryWritePublication{Saved,PublishedUncertain}
#[derive(Clone,Copy,PartialEq,Eq)]
pub struct ScopedMemoryOutcome{
    pub target:nero_config::curated_memory::Target,
    pub publication:MemoryWritePublication,
    pub chat_saved:bool,
}
/// A terminal receipt reports only the historical selected-profile operation;
/// never a current memory entry, session title or raw source. Process-lifetime
/// evidence, not a crash-recovery ledger or transaction with the chat database.
#[derive(Clone,Copy,PartialEq,Eq)]
pub enum MemoryTerminalPublication{NotPublished,Saved,Uncertain}
#[derive(Clone,PartialEq,Eq)]
pub struct ScopedMemoryReceiptProjection{
    pub id:String,
    pub target:nero_config::curated_memory::Target,
    pub publication:MemoryTerminalPublication,
    /// True only when the worker reported the exact chat commit. False
    /// means completion was not confirmed, not a claim of DB rollback.
    pub chat_saved:bool,
}
pub struct ScopedMemoryTerminalReceipt{
    id:String,
    target:nero_config::curated_memory::Target,
    publication:MemoryTerminalPublication,
    chat_saved:bool,
    origin_home:PathBuf,
    origin_profile:ProfileStamp,
}
fn matches_historical_profile(home:&Path,origin_home:&Path,origin:&ProfileStamp)->bool{
    if home!=origin_home{return false;}
    #[cfg(unix)]
    {profile_stamp(home).is_ok_and(|current|current.root_dev==origin.root_dev&&current.root_ino==origin.root_ino)}
    #[cfg(not(unix))]
    {let _=origin;false}
}
impl ScopedMemoryTerminalReceipt{
    /// Receipt details may only be projected for the original physical
    /// private profile. A new profile at the same path is not that origin.
    /// Config-only changes do not erase a historical receipt.
    pub fn for_profile(&self,home:&Path)->Option<ScopedMemoryReceiptProjection>{
        matches_historical_profile(home,&self.origin_home,&self.origin_profile).then(||ScopedMemoryReceiptProjection{
            id:self.id.clone(),target:self.target,publication:self.publication,chat_saved:self.chat_saved,
        })
    }
}
/// Historical skill write outcome. Separate from memory and chat, never
/// an approval or an instruction to retry, and no raw proposed document.
#[derive(Clone,Copy,PartialEq,Eq)]
pub enum SkillTerminalPublication{NotPublished,Saved,Uncertain}
#[derive(Clone,PartialEq,Eq)]
pub struct ScopedSkillReceiptProjection{
    pub id:String,pub name:String,pub publication:SkillTerminalPublication,pub chat_saved:bool,
}
pub struct ScopedSkillTerminalReceipt{
    id:String,name:String,publication:SkillTerminalPublication,chat_saved:bool,
    origin_home:PathBuf,origin_profile:ProfileStamp,
}
impl ScopedSkillTerminalReceipt{
    pub(crate) fn operation_id(&self)->&str{&self.id}
    pub fn for_profile(&self,home:&Path)->Option<ScopedSkillReceiptProjection>{
        matches_historical_profile(home,&self.origin_home,&self.origin_profile).then(||ScopedSkillReceiptProjection{
            id:self.id.clone(),name:self.name.clone(),publication:self.publication,chat_saved:self.chat_saved,
        })
    }
}
/// Separate held patch outcome. No raw proposal; cannot be consumed by
/// the current create receipt controller.
pub struct ScopedSkillPatchTerminalReceipt(ScopedSkillTerminalReceipt);
impl ScopedSkillPatchTerminalReceipt{
    pub(crate) fn operation_id(&self)->&str{self.0.operation_id()}
    pub fn for_profile(&self,home:&Path)->Option<ScopedSkillReceiptProjection>{self.0.for_profile(home)}
}
#[derive(Clone,Copy,PartialEq,Eq)]
enum WriteAttempt{NotAttempted,Entered,DefinitiveRefusal}
struct CommitState {
    cancelled: bool,
    committed: bool,
    memory:Option<(nero_config::curated_memory::Target,MemoryWritePublication)>,
    memory_attempt:WriteAttempt,
    skill:Option<SkillTerminalPublication>,
    skill_attempt:WriteAttempt,
}
struct Active {
    id: String,
    session: String,
    interrupt: InterruptController,
    broker: Arc<ApprovalBroker>,
    scoped: Option<ScopedToolController>,
    commit: Arc<Mutex<CommitState>>,
    write_target:Option<nero_config::curated_memory::Target>,
    create_skill:Option<String>,
    patch_skill:Option<String>,
    origin_profile:ProfileStamp,
    receipt_taken:bool,
    #[cfg(unix)]
    profile_pending:Option<(ProfilePolicyCurrentProof,Arc<AbsentContextPreference>)>,
    #[cfg(unix)]
    profile_skill:Option<ProfileSkillTurn>,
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
        #[cfg(unix)] if let Some(turn)=self.profile_skill.as_ref(){turn.cancel();}
        true
    }
    fn terminal_memory_receipt(&mut self,home:&Path)->Option<ScopedMemoryTerminalReceipt>{
        self.reap();
        // Never infer no publication from a running worker or an unobserved
        // join. Even explicit cancellation can race the atomic boundary.
        if self.worker.is_some()||self.result.is_none()||self.receipt_taken{return None;}
        let target=self.write_target?;
        let poisoned=self.commit.is_poisoned();
        // Only terminal read-only recovery. A poisoned mutation state is
        // never reused for approval; unexpected interruption is uncertain.
        let state=self.commit.lock().unwrap_or_else(|e|e.into_inner());
        let publication=match state.memory{
            Some((actual,MemoryWritePublication::Saved)) if actual==target=>MemoryTerminalPublication::Saved,
            Some((_,_))=>MemoryTerminalPublication::Uncertain,
            None if !poisoned&&matches!(state.memory_attempt,WriteAttempt::NotAttempted|WriteAttempt::DefinitiveRefusal)=>MemoryTerminalPublication::NotPublished,
            None=>MemoryTerminalPublication::Uncertain,
        };
        let receipt=ScopedMemoryTerminalReceipt{id:self.id.clone(),target,publication,chat_saved:state.committed,
            origin_home:home.to_path_buf(),origin_profile:self.origin_profile.clone()};
        self.receipt_taken=true;
        Some(receipt)
    }
    fn terminal_skill_receipt(&mut self,home:&Path)->Option<ScopedSkillTerminalReceipt>{
        self.reap();
        if self.worker.is_some()||self.result.is_none()||self.receipt_taken{return None;}
        let name=self.create_skill.as_ref().or(self.patch_skill.as_ref())?.clone();
        let poisoned=self.commit.is_poisoned();
        let state=self.commit.lock().unwrap_or_else(|e|e.into_inner());
        let publication=match state.skill{
            Some(SkillTerminalPublication::Saved)=>SkillTerminalPublication::Saved,
            Some(_)=>SkillTerminalPublication::Uncertain,
            None if !poisoned&&matches!(state.skill_attempt,WriteAttempt::NotAttempted|WriteAttempt::DefinitiveRefusal)=>SkillTerminalPublication::NotPublished,
            None=>SkillTerminalPublication::Uncertain,
        };
        let receipt=ScopedSkillTerminalReceipt{id:self.id.clone(),name,publication,chat_saved:state.committed,
            origin_home:home.to_owned(),origin_profile:self.origin_profile.clone()};
        self.receipt_taken=true;Some(receipt)
    }
    fn has_undrained_write(&self)->bool{
        (self.write_target.is_some()||self.create_skill.is_some()||self.patch_skill.is_some())&&!self.receipt_taken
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
            // Drop the scoped controller's retained claim and private body
            // receipts as soon as the worker has finished.
            self.scoped=None;
            #[cfg(unix)] {self.profile_pending=None;self.profile_skill=None;}
        }
    }
}
/// A display-only, bounded one-use default composer ticket. Distinct
/// from an ordinary text ticket or an existing Agent Ready review.
struct DefaultComposerTicket{
    id:String,
    session:String,
    profile:ProfileStamp,
    identity:SessionDbIdentity,
    revision:[u8;32],
    review_history:bool,
    #[cfg(unix)]
    profile_absence:Option<Arc<AbsentContextPreference>>,
    #[cfg(unix)]
    profile_mode:Option<ProfileContextMode>,
    expires:Instant,
}
#[derive(Clone,PartialEq,Eq)]
pub struct DefaultAgentComposer{
    pub ticket:String,
    pub model:String,
    pub destination:String,
    pub review_history:bool,
    pub profile_context:bool,
}
#[derive(Default)]
struct HostState {
    closed: bool,
    default_composer:Option<DefaultComposerTicket>,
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
    timing:Arc<AgentTimingScope>,
}
impl NativeReviewedAgentHost {
    #[cfg(unix)]
    pub fn open(home: PathBuf) -> Result<Self, ChatFailure> {
        let context = NativeTextContext::load_explicit_profile(home, false, true)?;
        local_provider_config(&context.config)?;
        if context.config.home_dir.as_deref().is_some_and(|path|std::path::Path::new(path)!=context.home.as_path()){
            return Err(ChatFailure::reload_required());
        }
        let stamp=context.stamp()?;
        let timing=capture_agent_timing_scope(&context.home,&context.config).ok_or_else(ChatFailure::reload_required)?;
        if context.stamp()?!=stamp||!timing.still_current(&context.home){return Err(ChatFailure::reload_required());}
        Ok(Self {
            context,
            state: Mutex::new(HostState::default()),
            timing:Arc::new(timing),
        })
    }
    #[cfg(not(unix))]
    pub fn open(_: PathBuf) -> Result<Self, ChatFailure> {
        Err(ChatFailure::unavailable())
    }
    pub fn for_listener(home: PathBuf, loaded: &GatewayConfig) -> Result<Self, ChatFailure> {
        let host = Self::open(home)?;
        // The actual listener builder assigns its trusted selected home_dir.
        // Only that explicit normalization is permitted; no unrelated
        // provider, policy, history, timing or ambient config discrepancy.
        let same_home=|path:Option<&str>|path.is_none_or(|path|std::path::Path::new(path)==host.context.home.as_path());
        if !same_home(loaded.home_dir.as_deref())||!same_home(host.context.config.home_dir.as_deref()){
            return Err(ChatFailure::reload_required());
        }
        let mut normalized=loaded.clone();
        normalized.home_dir=host.context.config.home_dir.clone();
        if &normalized!=host.context.config.as_ref(){return Err(ChatFailure::reload_required());}
        let current=local_provider_config(&host.context.config)?;
        let previous=local_provider_config(loaded)?;
        if !current.same_destination(&previous){return Err(ChatFailure::reload_required());}
        host.checked_timing_stamp()?;
        Ok(host)
    }
    /// Exact loaded physical timing proof. No refresh, renewal or fallback.
    fn checked_timing_stamp(&self)->Result<ProfileStamp,ChatFailure>{
        let stamp=self.context.stamp()?;
        if !self.timing.still_current(&self.context.home)||self.context.stamp()?!=stamp{return Err(ChatFailure::reload_required());}
        Ok(stamp)
    }
    /// Safe metadata only; mutation scopes always retain Standard timing.
    pub fn request_timing_mode(&self)->Option<AgentTimingMode>{
        self.checked_timing_stamp().ok()?;
        self.destination()?;
        Some(self.timing.mode())
    }
    /// Current safe display only. No intent, session read or provider call.
    pub fn destination(&self) -> Option<String> {
        self.checked_timing_stamp().ok()?;
        let selected=local_provider_config(&self.context.config).ok()?;
        if self.state.lock().ok()?.closed{return None;}
        Some(format!("{} · {}",selected.url.origin().ascii_serialization(),selected.route))
    }
    /// Owner-local roster can use only the immutable explicit profile's
    /// skill policy while the original host stamp is still current.
    pub(crate) fn roster_skill_policy(&self) -> Option<nero_config::SkillsSettings> {
        self.destination()?;
        let policy = self.context.config.skills.clone();
        (policy.policy_available && self.checked_timing_stamp().is_ok()).then_some(policy)
    }
    /// This held first slice is question-only. An explicit history review
    /// preference is not silently ignored; its default-submit path must be
    /// implemented separately before making it available.
    fn question_default_profile(&self)->Result<ProfileStamp,ChatFailure>{
        // Held profile policy is not yet wired to main Send. Present or
        // invalid metadata must never silently downgrade to old defaults.
        if self.context.config.native_reviewed_profile_context.is_some()
            ||nero_config::profile_context_policy::profile_context_policy_status(&self.context.home)
                !=Some(nero_config::profile_context_policy::ProfileContextPolicyStatus::Absent){return Err(ChatFailure::conflict());}
        use nero_config::local_model_setup::{conversation_mode_status,history_mode_status,ConversationMode};
        let stamp=self.checked_timing_stamp()?;
        if self.context.config.native_conversation_default.as_ref().is_none_or(|c|c.choice!=nero_config::config::ConversationChoice::AgentDefault)
            ||conversation_mode_status(&self.context.home)!=Some(ConversationMode::AgentDefault)
            // Some(false) alone conflates explicitly absent history with a
            // stale/mismatched reviewed preference. Never silently omit.
            ||self.context.config.native_reviewed_history.is_some()
            ||history_mode_status(&self.context.home)!=Some(false)
            ||self.checked_timing_stamp()?!=stamp{return Err(ChatFailure::conflict());}
        local_provider_config(&self.context.config)?;
        Ok(stamp)
    }
    fn history_default_profile(&self)->Result<ProfileStamp,ChatFailure>{
        // Held profile policy is not yet wired to main Send. Present or
        // invalid metadata must never silently downgrade to old defaults.
        if self.context.config.native_reviewed_profile_context.is_some()
            ||nero_config::profile_context_policy::profile_context_policy_status(&self.context.home)
                !=Some(nero_config::profile_context_policy::ProfileContextPolicyStatus::Absent){return Err(ChatFailure::conflict());}
        use nero_config::local_model_setup::{conversation_mode_status,history_mode_status,ConversationMode};
        let stamp=self.checked_timing_stamp()?;
        if self.context.config.native_conversation_default.as_ref().is_none_or(|c|c.choice!=nero_config::config::ConversationChoice::AgentDefault)
            ||conversation_mode_status(&self.context.home)!=Some(ConversationMode::AgentDefault)
            ||self.context.config.native_reviewed_history.is_none()
            ||history_mode_status(&self.context.home)!=Some(true)
            ||self.checked_timing_stamp()?!=stamp{return Err(ChatFailure::conflict());}
        local_provider_config(&self.context.config)?;
        Ok(stamp)
    }
    fn selected_default_profile(&self,review_history:bool)->Result<ProfileStamp,ChatFailure>{
        if review_history{self.history_default_profile()}else{self.question_default_profile()}
    }
    /// Held unified default selector. Stale present metadata never falls
    /// back to question-only even when effective history status is false.
    pub fn default_requires_history_review(&self)->Option<bool>{
        let review=self.context.config.native_reviewed_history.is_some();
        self.selected_default_profile(review).ok()?;
        Some(review)
    }
    fn default_idle(state:&HostState)->bool{
        !state.closed&&state.intent.is_none()&&state.active.as_ref().is_none_or(|a|a.worker.is_none()&&!a.has_undrained_write())
    }
    fn snapshot_default_matches(ticket:&DefaultComposerTicket,session:&str,snapshot:&HttpSessionSnapshot)->bool{
        ticket.session==session&&ticket.identity==snapshot.identity&&ticket.revision==snapshot.revision&&ticket.expires>Instant::now()
    }
    /// GET/paint may obtain this owner-local metadata ticket only. It does
    /// not issue an Agent intent, consume another review, acquire a claim,
    /// load context, send a provider request, or start a worker. The one
    /// slot is reused for the same exact view until expiry.
    pub fn default_composer(&self,session:&str,snapshot:&HttpSessionSnapshot)->Option<DefaultAgentComposer>{
        self.default_composer_for(session,snapshot,false)
    }
    /// Held future single composer supporting *valid* reviewed history
    /// preference. Existing question-only surface remains unchanged until
    /// it can present the exact per-turn history decision.
    pub fn conversation_default_composer(&self,session:&str,snapshot:&HttpSessionSnapshot)->Option<DefaultAgentComposer>{
        self.default_composer_for(session,snapshot,self.default_requires_history_review()?)
    }
    fn default_composer_for(&self,session:&str,snapshot:&HttpSessionSnapshot,review_history:bool)->Option<DefaultAgentComposer>{
        let profile=self.selected_default_profile(review_history).ok()?;
        let selected=local_provider_config(&self.context.config).ok()?;
        let mut state=self.state.lock().ok()?;
        if !Self::default_idle(&state){return None;}
        let current=snapshot_http_session(&self.context.home,session).ok()?;
        if current.identity!=snapshot.identity||current.revision!=snapshot.revision||self.selected_default_profile(review_history).ok()!=Some(profile.clone()){return None;}
        if !state.default_composer.as_ref().is_some_and(|t|t.review_history==review_history&&t.profile==profile&&Self::snapshot_default_matches(t,session,snapshot)){
            state.default_composer=Some(DefaultComposerTicket{id:uuid::Uuid::new_v4().to_string(),session:session.into(),profile,identity:snapshot.identity.clone(),revision:snapshot.revision,review_history,#[cfg(unix)] profile_absence:None,#[cfg(unix)] profile_mode:None,expires:Instant::now()+INTENT_TTL});
        }
        let ticket=state.default_composer.as_ref()?;
        Some(DefaultAgentComposer{ticket:ticket.id.clone(),model:selected.model.clone(),destination:format!("{} · {}",selected.url.origin().ascii_serialization(),selected.route),review_history,profile_context:false})
    }
    /// Literal pre/post-render recheck. No renewal or grant on a stale view.
    pub fn default_composer_current(&self,session:&str,id:&str,snapshot:&HttpSessionSnapshot)->bool{
        self.default_composer_current_for(session,id,snapshot,false)
    }
    pub fn conversation_default_composer_current(&self,session:&str,id:&str,snapshot:&HttpSessionSnapshot)->bool{
        self.default_requires_history_review().is_some_and(|review|self.default_composer_current_for(session,id,snapshot,review))
    }
    fn default_composer_current_for(&self,session:&str,id:&str,snapshot:&HttpSessionSnapshot,review_history:bool)->bool{
        let Ok(profile)=self.selected_default_profile(review_history)else{return false;};
        let Ok(state)=self.state.lock()else{return false;};
        Self::default_idle(&state)&&state.default_composer.as_ref().is_some_and(|t|
            t.id==id&&t.review_history==review_history&&t.profile==profile&&Self::snapshot_default_matches(t,session,snapshot)
            &&snapshot_http_session(&self.context.home,session).is_ok_and(|s|Self::snapshot_default_matches(t,session,&s))
            &&self.selected_default_profile(review_history).is_ok_and(|stamp|stamp==profile)&&t.expires>Instant::now())
    }
    /// Held explicit question-only owner Send. A trusted surface must first
    /// hold its existing mode admission gate and confirm same selected view;
    /// this host independently owns the exact ticket/session/profile and
    /// final native durable claim. Never call from render/paint.
    pub fn start_default_question(&self,session:&str,id:&str,question:String)->Result<ReviewedIntent,ChatFailure>{
        if !valid_text(&question,MAX_PROMPT_BYTES){return Err(ChatFailure::bad("Enter a bounded non-empty question."));}
        let profile=self.question_default_profile()?;
        let mut state=self.state.lock().map_err(|_|ChatFailure::unavailable())?;
        // Wrong/older/cross-session token cannot consume the current valid
        // one. An exact matching submission is one-use even if later stale.
        if !state.default_composer.as_ref().is_some_and(|t|t.id==id&&t.session==session&&!t.review_history){return Err(ChatFailure::conflict());}
        let ticket=state.default_composer.take().ok_or_else(ChatFailure::conflict)?;
        if !Self::default_idle(&state)||ticket.profile!=profile{return Err(ChatFailure::conflict());}
        let snapshot=snapshot_http_session(&self.context.home,session).map_err(scope_error)?;
        if !Self::snapshot_default_matches(&ticket,session,&snapshot)||self.question_default_profile()?!=profile{return Err(ChatFailure::conflict());}
        let selected=local_provider_config(&self.context.config)?;
        let issued=ReviewedIntent{id:uuid::Uuid::new_v4().to_string(),destination:format!("{} · {}",selected.url.origin().ascii_serialization(),selected.route)};
        // Issue the ordinary Ready on explicit Send only. Use the *original*
        // ticket identity/revision rather than loading/relabeling a newer
        // snapshot on the gap between issue and start. Same lock and
        // existing take_intent/start_intent claim+CAS path.
        state.active=None;
        state.intent=Some(Intent{id:issued.id.clone(),session:session.into(),identity:ticket.identity,revision:ticket.revision,
            expires:ticket.expires,attachment:None});
        let intent=Self::take_intent(&mut state,session,&issued.id)?;
        if intent.identity!=snapshot.identity||intent.revision!=snapshot.revision||self.question_default_profile()?!=profile||intent.expires<=Instant::now(){return Err(ChatFailure::conflict());}
        self.start_intent(&mut state,intent,question,None)?;
        Ok(issued)
    }
    /// HELD actual main AgentDefault profile-aware path. Existing public
    /// controller does not use this until independent integration. Read only
    /// persisted policy metadata and selected session preference absence.
    #[cfg(unix)]
    fn held_profile_default_stamp_for(&self,review_history:bool,mode:ProfileContextMode)->Result<ProfileStamp,ChatFailure>{
        use nero_config::{local_model_setup::{conversation_mode_status,history_mode_status,ConversationMode},
            profile_context_policy::profile_context_policy_mode};
        let stamp=self.checked_timing_stamp()?;
        if self.context.config.native_reviewed_profile_context.is_none()
            ||profile_context_policy_mode(&self.context.home)!=Some(mode)
            ||conversation_mode_status(&self.context.home)!=Some(ConversationMode::AgentDefault)
            ||self.context.config.native_conversation_default.as_ref().is_none_or(|p|p.choice!=nero_config::config::ConversationChoice::AgentDefault)
            ||self.context.config.native_reviewed_history.is_some()!=review_history
            ||history_mode_status(&self.context.home)!=Some(review_history)
            ||self.checked_timing_stamp()?!=stamp{return Err(ChatFailure::conflict());}
        local_provider_config(&self.context.config)?;
        Ok(stamp)
    }
    #[cfg(unix)]
    pub fn held_profile_default_composer(&self,session:&str,snapshot:&HttpSessionSnapshot)->Option<DefaultAgentComposer>{
        self.held_profile_default_composer_for(session,snapshot,ProfileContextMode::AggregateOnly)
    }
    #[cfg(unix)]
    pub fn held_profile_skill_default_composer(&self,session:&str,snapshot:&HttpSessionSnapshot)->Option<DefaultAgentComposer>{
        self.held_profile_default_composer_for(session,snapshot,ProfileContextMode::CandidateSkillView)
    }
    #[cfg(unix)]
    fn held_profile_default_composer_for(&self,session:&str,snapshot:&HttpSessionSnapshot,mode:ProfileContextMode)->Option<DefaultAgentComposer>{
        let review_history=self.context.config.native_reviewed_history.is_some();
        let profile=self.held_profile_default_stamp_for(review_history,mode).ok()?;
        let selected=local_provider_config(&self.context.config).ok()?;
        let mut state=self.state.lock().ok()?;
        if !Self::default_idle(&state){return None;}
        if !snapshot_http_session(&self.context.home,session).is_ok_and(|s|s.identity==snapshot.identity&&s.revision==snapshot.revision){return None;}
        if !state.default_composer.as_ref().is_some_and(|t|t.review_history==review_history&&t.profile_mode==Some(mode)&&t.profile==profile
            &&Self::snapshot_default_matches(t,session,snapshot)&&t.profile_absence.as_ref().is_some_and(|a|a.pending_current())){
            let absence=Arc::new(AbsentContextPreference::capture(&self.context.home,session).ok()?);
            if !snapshot_http_session(&self.context.home,session).is_ok_and(|s|s.identity==snapshot.identity&&s.revision==snapshot.revision)
                ||!absence.pending_current()||self.held_profile_default_stamp_for(review_history,mode).ok()!=Some(profile.clone()){return None;}
            state.default_composer=Some(DefaultComposerTicket{id:uuid::Uuid::new_v4().to_string(),session:session.into(),
                profile,identity:snapshot.identity.clone(),revision:snapshot.revision,review_history,profile_absence:Some(absence),profile_mode:Some(mode),expires:Instant::now()+INTENT_TTL});
        }
        let t=state.default_composer.as_ref()?;
        if t.profile_mode!=Some(mode)||!t.profile_absence.as_ref().is_some_and(|a|a.pending_current())
            ||self.held_profile_default_stamp_for(review_history,mode).ok()!=Some(t.profile.clone()){return None;}
        Some(DefaultAgentComposer{ticket:t.id.clone(),model:selected.model.clone(),destination:format!("{} · {}",selected.url.origin().ascii_serialization(),selected.route),review_history,profile_context:true})
    }
    #[cfg(unix)]
    pub fn held_profile_default_composer_current(&self,session:&str,id:&str,snapshot:&HttpSessionSnapshot)->bool{
        self.held_profile_default_composer_current_for(session,id,snapshot,ProfileContextMode::AggregateOnly)
    }
    #[cfg(unix)]
    pub fn held_profile_skill_default_composer_current(&self,session:&str,id:&str,snapshot:&HttpSessionSnapshot)->bool{
        self.held_profile_default_composer_current_for(session,id,snapshot,ProfileContextMode::CandidateSkillView)
    }
    #[cfg(unix)]
    fn held_profile_default_composer_current_for(&self,session:&str,id:&str,snapshot:&HttpSessionSnapshot,mode:ProfileContextMode)->bool{
        let review_history=self.context.config.native_reviewed_history.is_some();
        let Ok(profile)=self.held_profile_default_stamp_for(review_history,mode)else{return false;};
        let Ok(state)=self.state.lock()else{return false;};
        Self::default_idle(&state)&&state.default_composer.as_ref().is_some_and(|t|t.id==id&&t.profile==profile
            &&t.review_history==review_history&&t.profile_mode==Some(mode)&&Self::snapshot_default_matches(t,session,snapshot)
            &&t.profile_absence.as_ref().is_some_and(|a|a.pending_current())
            &&snapshot_http_session(&self.context.home,session).is_ok_and(|s|Self::snapshot_default_matches(t,session,&s))
            &&self.held_profile_default_stamp_for(review_history,mode).is_ok_and(|p|p==profile))
    }
    /// Actual explicit owner Send on held native profile policy. No automatic
    /// source preview from GET, no policy digest supplied by outside caller.
    #[cfg(unix)]
    pub fn submit_held_profile_default(&self,session:&str,id:&str,question:String)->Result<HeldProfileDefaultSubmission,ChatFailure>{
        self.submit_held_profile_default_for(session,id,question,ProfileContextMode::AggregateOnly)
    }
    #[cfg(unix)]
    pub fn submit_held_profile_skill_default(&self,session:&str,id:&str,question:String)->Result<HeldProfileDefaultSubmission,ChatFailure>{
        self.submit_held_profile_default_for(session,id,question,ProfileContextMode::CandidateSkillView)
    }
    #[cfg(unix)]
    fn submit_held_profile_default_for(&self,session:&str,id:&str,question:String,mode:ProfileContextMode)->Result<HeldProfileDefaultSubmission,ChatFailure>{
        if !valid_text(&question,MAX_PROMPT_BYTES){return Err(ChatFailure::bad("Enter a bounded non-empty question."));}
        let history=self.context.config.native_reviewed_history.is_some();
        let profile=self.held_profile_default_stamp_for(history,mode)?;
        let mut state=self.state.lock().map_err(|_|ChatFailure::unavailable())?;
        if !state.default_composer.as_ref().is_some_and(|t|t.id==id&&t.session==session&&t.review_history==history&&t.profile_mode==Some(mode)&&t.profile_absence.is_some()){
            return Err(ChatFailure::conflict());
        }
        let ticket=state.default_composer.take().ok_or_else(ChatFailure::conflict)?;
        if !Self::default_idle(&state)||ticket.profile!=profile{return Err(ChatFailure::conflict());}
        let absence=ticket.profile_absence.as_ref().ok_or_else(ChatFailure::conflict)?.clone();
        let snapshot=snapshot_http_session(&self.context.home,session).map_err(scope_error)?;
        if !Self::snapshot_default_matches(&ticket,session,&snapshot)||!absence.pending_current(){return Err(ChatFailure::conflict());}
        let review=match mode{
            ProfileContextMode::AggregateOnly=>ProfileContextReview::prepare(self.context.home.clone(),session.into(),question,history),
            ProfileContextMode::CandidateSkillView=>ProfileContextReview::prepare_candidate_skill_view(self.context.home.clone(),session.into(),question,history),
        }.map_err(|_|ChatFailure::conflict())?;
        if !review.matches_snapshot(&snapshot)||!review.matches_persisted_policy()
            ||!absence.pending_current()||!snapshot_http_session(&self.context.home,session).is_ok_and(|s|Self::snapshot_default_matches(&ticket,session,&s))
            ||self.held_profile_default_stamp_for(history,mode)?!=profile||ticket.expires<=Instant::now(){return Err(ChatFailure::conflict());}
        let id=uuid::Uuid::new_v4().to_string();
        let issued=ReviewedIntent{id:id.clone(),destination:format!("{} · {}",review.destination(),review.route())};
        let mut intent=Intent{id:id.clone(),session:session.into(),identity:ticket.identity,revision:ticket.revision,
            expires:Instant::now()+INTENT_TTL,attachment:None};
        state.active=None;
        if history{
            let projection=ReviewedProfileHistoryIntent{id,revision:intent.revision,prompt:review.prompt().into(),
                history:review.history().to_vec(),question:review.question().into(),route:review.route().into(),destination:review.destination().into()};
            intent.attachment=Some(IntentAttachment::Profile{review,absence});state.intent=Some(intent);
            return Ok(HeldProfileDefaultSubmission::HistoryReview(projection));
        }
        let question=review.question().to_owned();
        let context=review.approve_for_persisted_policy().map_err(|_|ChatFailure::conflict())?;
        self.start_intent(&mut state,intent,question,Some(ApprovedAttachment::Profile{context,absence}))?;
        Ok(HeldProfileDefaultSubmission::Started(issued))
    }
    #[cfg(unix)]
    pub fn held_profile_history_current(&self,session:&str,id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool{
        self.held_profile_history_current_for(session,id,snapshot,ProfileContextMode::AggregateOnly)
    }
    #[cfg(unix)]
    pub fn held_profile_skill_history_current(&self,session:&str,id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool{
        self.held_profile_history_current_for(session,id,snapshot,ProfileContextMode::CandidateSkillView)
    }
    #[cfg(unix)]
    fn held_profile_history_current_for(&self,session:&str,id:&str,snapshot:Option<&HttpSessionSnapshot>,mode:ProfileContextMode)->bool{
        if self.held_profile_default_stamp_for(true,mode).is_err(){return false;}
        let Ok(state)=self.state.lock()else{return false;};
        if state.closed||state.active.is_some(){return false;}
        let Some(i)=state.intent.as_ref().filter(|i|i.session==session&&i.id==id&&i.expires>Instant::now())else{return false;};
        let Some(IntentAttachment::Profile{review,absence})=i.attachment.as_ref()else{return false;};
        let matched=|s:&HttpSessionSnapshot|s.identity==i.identity&&s.revision==i.revision&&review.matches_snapshot(s);
        review.mode()==mode&&snapshot.is_none_or(matched)&&absence.pending_current()&&review.matches_persisted_policy()
            &&snapshot_http_session(&self.context.home,session).is_ok_and(|s|matched(&s))
            &&self.held_profile_default_stamp_for(true,mode).is_ok()&&i.expires>Instant::now()
    }
    #[cfg(unix)]
    pub fn decide_held_profile_history(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.decide_held_profile_history_for(session,id,decision,ProfileContextMode::AggregateOnly)
    }
    #[cfg(unix)]
    pub fn decide_held_profile_skill_history(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.decide_held_profile_history_for(session,id,decision,ProfileContextMode::CandidateSkillView)
    }
    #[cfg(unix)]
    fn decide_held_profile_history_for(&self,session:&str,id:&str,decision:ReviewDecision,mode:ProfileContextMode)->Result<(),ChatFailure>{
        self.held_profile_default_stamp_for(true,mode)?;
        let mut state=self.state.lock().map_err(|_|ChatFailure::unavailable())?;
        if state.closed||state.active.is_some()||!state.intent.as_ref().is_some_and(|i|
            i.session==session&&i.id==id&&i.expires>Instant::now()&&matches!(i.attachment.as_ref(),Some(IntentAttachment::Profile{review,..}) if review.mode()==mode)){
            return Err(ChatFailure::conflict());
        }
        let mut intent=state.intent.take().ok_or_else(ChatFailure::conflict)?;
        let Some(IntentAttachment::Profile{review,absence})=intent.attachment.take()else{return Err(ChatFailure::conflict());};
        if decision==ReviewDecision::Deny{return Ok(());}
        if !snapshot_http_session(&self.context.home,session).is_ok_and(|s|s.identity==intent.identity&&s.revision==intent.revision&&review.matches_snapshot(&s))
            ||!absence.pending_current()||!review.matches_persisted_policy(){return Err(ChatFailure::conflict());}
        let question=review.question().to_owned();
        let context=review.approve_for_persisted_policy().map_err(|_|ChatFailure::conflict())?;
        self.start_intent(&mut state,intent,question,Some(ApprovedAttachment::Profile{context,absence}))
    }
    /// Explicit default Send with valid history preference creates the
    /// existing typed, literal history review only. The original visible
    /// ticket's physical session is never rebound during prepare. No claim,
    /// tool or provider call until the separate existing decide_history.
    pub fn review_default_history(&self,session:&str,id:&str,question:String)->Result<ReviewedHistoryIntent,ChatFailure>{
        if !valid_text(&question,MAX_PROMPT_BYTES){return Err(ChatFailure::bad("Enter a bounded non-empty question."));}
        let profile=self.history_default_profile()?;
        let mut state=self.state.lock().map_err(|_|ChatFailure::unavailable())?;
        if !state.default_composer.as_ref().is_some_and(|t|t.id==id&&t.session==session&&t.review_history){return Err(ChatFailure::conflict());}
        let ticket=state.default_composer.take().ok_or_else(ChatFailure::conflict)?;
        if !Self::default_idle(&state)||ticket.profile!=profile{return Err(ChatFailure::conflict());}
        let snapshot=snapshot_http_session(&self.context.home,session).map_err(scope_error)?;
        if !Self::snapshot_default_matches(&ticket,session,&snapshot)||self.history_default_profile()?!=profile{return Err(ChatFailure::conflict());}
        let review=HistoryReview::prepare(self.context.home.clone(),session.into(),question).map_err(|_|ChatFailure::unavailable())?;
        // Check the actual review's identity as well as revision, then the
        // current original scope. Never compose prior history from a
        // different same-ID replacement even if content hash agrees.
        if !review.matches_snapshot(&snapshot)||!review.still_current()
            ||!snapshot_http_session(&self.context.home,session).is_ok_and(|s|Self::snapshot_default_matches(&ticket,session,&s))
            ||self.history_default_profile()?!=profile||ticket.expires<=Instant::now(){return Err(ChatFailure::conflict());}
        let projection=ReviewedHistoryIntent{
            id:uuid::Uuid::new_v4().to_string(),revision:review.revision(),history:review.history().to_vec(),
            question:review.question().into(),route:review.route().into(),destination:review.destination().into(),
        };
        state.active=None;
        state.intent=Some(Intent{id:projection.id.clone(),session:session.into(),identity:ticket.identity,revision:ticket.revision,
            expires:Instant::now()+INTENT_TTL,attachment:Some(IntentAttachment::History(review))});
        Ok(projection)
    }
    pub fn issue(&self, session: &str) -> Result<ReviewedIntent, ChatFailure> {
        self.issue_inner(session, None)
    }

    /// Read-only check for an unconsumed question-only intent. The
    /// owner controller must carry this exact snapshot across any conversion
    /// to another typed review; checking only the public session ID is unsafe.
    pub fn ready_intent_current(&self,session:&str,id:&str,snapshot:&HttpSessionSnapshot)->bool{
        if self.checked_timing_stamp().is_err(){return false;}
        let Ok(state)=self.state.lock()else{return false;};
        if state.closed||state.active.is_some(){return false;}
        let Some(intent)=state.intent.as_ref().filter(|i|
            i.session==session&&i.id==id&&i.expires>Instant::now()&&i.attachment.is_none())else{return false;};
        let matched=|s:&HttpSessionSnapshot|s.identity==intent.identity&&s.revision==intent.revision;
        matched(snapshot)&&snapshot_http_session(&self.context.home,session).is_ok_and(|s|matched(&s))
            &&self.checked_timing_stamp().is_ok()&&intent.expires>Instant::now()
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
        self.checked_timing_stamp()?;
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
        self.checked_timing_stamp()?;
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
        if self.checked_timing_stamp().is_err(){return false;}
        let Ok(state)=self.state.lock()else{return false;};
        if state.closed||state.active.is_some(){return false;}
        let Some(intent)=state.intent.as_ref().filter(|i|i.session==session&&i.id==id&&i.expires>Instant::now())else{return false;};
        let Some(IntentAttachment::Project(review))=intent.attachment.as_ref()else{return false;};
        let matched=|s:&HttpSessionSnapshot|s.identity==intent.identity&&s.revision==intent.revision;
        if snapshot.is_some_and(|s|!matched(s)){return false;}
        review.still_current()&&snapshot_http_session(&self.context.home,session).is_ok_and(|s|matched(&s))
            &&self.checked_timing_stamp().is_ok()&&intent.expires>Instant::now()
    }

    /// Exact separate owner decision, bound to the prepared question. Skill
    /// approvals cannot authorize this context and vice versa. Deny consumes.
    pub fn decide_project_context(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.checked_timing_stamp()?;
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
        self.checked_timing_stamp()?;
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
        if self.checked_timing_stamp().is_err(){return false;}
        let Ok(state)=self.state.lock()else{return false;};
        if state.closed||state.active.is_some(){return false;}
        let Some(intent)=state.intent.as_ref().filter(|i|i.session==session&&i.id==id&&i.expires>Instant::now())else{return false;};
        let Some(IntentAttachment::Memory(review))=intent.attachment.as_ref()else{return false;};
        let matched=|s:&HttpSessionSnapshot|s.identity==intent.identity&&s.revision==intent.revision;
        if snapshot.is_some_and(|s|!matched(s)){return false;}
        review.still_current()&&snapshot_http_session(&self.context.home,session).is_ok_and(|s|matched(&s))
            &&self.checked_timing_stamp().is_ok()&&intent.expires>Instant::now()
    }
    /// Distinct exact one-use memory approval, no skill/project token or
    /// replacement question/target. Denial consumes the selected intent.
    pub fn decide_memory_context(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.checked_timing_stamp()?;
        let mut state=self.state.lock().map_err(|_|ChatFailure::unavailable())?;
        let mut intent=Self::take_intent(&mut state,session,id)?;
        let Some(IntentAttachment::Memory(review))=intent.attachment.take()else{return Err(ChatFailure::conflict());};
        if decision==ReviewDecision::Deny{return Ok(());}
        let question=review.question().to_owned();
        let grant=review.approve().map_err(|_|ChatFailure::conflict())?;
        self.start_intent(&mut state,intent,question,Some(ApprovedAttachment::Memory(grant)))
    }
    /// Prepare exact prior visible pair replay. Nothing sent until a separate
    /// owner decision. Existing historyless starts do not enable replay.
    pub fn issue_history(&self,session:&str,question:String)->Result<ReviewedHistoryIntent,ChatFailure>{
        if !valid_text(&question,MAX_PROMPT_BYTES){return Err(ChatFailure::bad("Enter a bounded non-empty question."));}
        self.checked_timing_stamp()?;
        let review=HistoryReview::prepare(self.context.home.clone(),session.into(),question)
            .map_err(|_|ChatFailure::unavailable())?;
        let mut projection=ReviewedHistoryIntent{
            id:String::new(),revision:review.revision(),history:review.history().to_vec(),
            question:review.question().into(),route:review.route().into(),destination:review.destination().into(),
        };
        let issued=self.issue_inner(session,Some(IntentAttachment::History(review)))?;
        projection.id=issued.id;
        if !self.history_intent_current(session,&projection.id,None){
            self.cancel(session,&projection.id);return Err(ChatFailure::conflict());
        }
        Ok(projection)
    }
    pub fn history_intent_current(&self,session:&str,id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool{
        if self.checked_timing_stamp().is_err(){return false;}
        let Ok(state)=self.state.lock()else{return false;};
        if state.closed||state.active.is_some(){return false;}
        let Some(intent)=state.intent.as_ref().filter(|i|i.session==session&&i.id==id&&i.expires>Instant::now())else{return false;};
        let Some(IntentAttachment::History(review))=intent.attachment.as_ref()else{return false;};
        let matched=|s:&HttpSessionSnapshot|s.identity==intent.identity&&s.revision==intent.revision;
        if review.revision()!=intent.revision||snapshot.is_some_and(|s|!matched(s)||!review.matches_snapshot(s)){return false;}
        review.still_current()&&snapshot_http_session(&self.context.home,session).is_ok_and(|s|matched(&s)&&review.matches_snapshot(&s))
            &&self.checked_timing_stamp().is_ok()&&intent.expires>Instant::now()
    }
    pub fn decide_history(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.checked_timing_stamp()?;
        let mut state=self.state.lock().map_err(|_|ChatFailure::unavailable())?;
        let mut intent=Self::take_intent(&mut state,session,id)?;
        let Some(IntentAttachment::History(review))=intent.attachment.take()else{return Err(ChatFailure::conflict());};
        if decision==ReviewDecision::Deny{return Ok(());}
        if review.revision()!=intent.revision||!snapshot_http_session(&self.context.home,session)
            .is_ok_and(|s|s.identity==intent.identity&&s.revision==intent.revision&&review.matches_snapshot(&s)){return Err(ChatFailure::conflict());}
        let question=review.question().to_owned();
        let grant=review.approve().map_err(|_|ChatFailure::conflict())?;
        self.start_intent(&mut state,intent,question,Some(ApprovedAttachment::History(grant)))
    }
    /// Held scoped runtime entry point: no UI route currently issues this.
    /// Owner must see exact registered root, selected skill IDs, optional
    /// prior visible pairs and model destination before separate decision.
    pub fn issue_scoped(&self,session:&str,project:&str,skills:Vec<String>,question:String,include_history:bool,memory_target:Option<nero_config::curated_memory::Target>)->Result<ReviewedScopedIntent,ChatFailure>{
        self.issue_scoped_inner(session,project,skills,question,include_history,memory_target,None,None,None,None)
    }
    /// Held trusted host-only explicit proposal scope. Existing web/desktop
    /// scoped turns never enable a write target.
    pub fn issue_scoped_with_memory_add(&self,session:&str,project:&str,skills:Vec<String>,question:String,include_history:bool,memory_target:Option<nero_config::curated_memory::Target>,write_target:nero_config::curated_memory::Target)->Result<ReviewedScopedIntent,ChatFailure>{
        self.issue_scoped_inner(session,project,skills,question,include_history,memory_target,Some(write_target),None,None,None)
    }
    /// Held host only. Initial approval authorizes one proposal, not any
    /// publication or automatic use; no existing UI/route calls this.
    pub fn issue_scoped_with_skill_create(&self,session:&str,project:&str,skills:Vec<String>,question:String,include_history:bool,
        memory_target:Option<nero_config::curated_memory::Target>,name:String)->Result<ReviewedScopedIntent,ChatFailure>{
        self.issue_scoped_inner(session,project,skills,question,include_history,memory_target,None,Some(name),None,None)
    }
    /// Held exact patch scope only. Model proposal is distinct from create;
    /// full old/candidate documents require a later typed owner review.
    pub fn issue_scoped_with_skill_patch(&self,session:&str,project:&str,skills:Vec<String>,question:String,include_history:bool,
        memory_target:Option<nero_config::curated_memory::Target>,name:String)->Result<ReviewedScopedIntent,ChatFailure>{
        self.issue_scoped_inner(session,project,skills,question,include_history,memory_target,None,None,Some(name),None)
    }
    /// Held exact selected multi-file read-only scope; no existing active
    /// native UI or generic caller has this distinct owner decision.
    pub fn issue_scoped_selected_files(&self,session:&str,project:&str,skills:Vec<String>,question:String,include_history:bool,
        memory_target:Option<nero_config::curated_memory::Target>,paths:Vec<String>)->Result<ReviewedScopedIntent,ChatFailure>{
        self.issue_scoped_inner(session,project,skills,question,include_history,memory_target,None,None,None,Some(paths))
    }
    fn issue_scoped_inner(&self,session:&str,project:&str,skills:Vec<String>,question:String,include_history:bool,memory_target:Option<nero_config::curated_memory::Target>,write_target:Option<nero_config::curated_memory::Target>,create_skill:Option<String>,patch_skill:Option<String>,selected_files:Option<Vec<String>>)->Result<ReviewedScopedIntent,ChatFailure>{
        if !valid_text(&question,MAX_PROMPT_BYTES){return Err(ChatFailure::bad("Enter a bounded non-empty question."));}
        self.checked_timing_stamp()?;
        let review=match (create_skill,patch_skill,selected_files){
            (None,None,Some(paths)) if write_target.is_none()=>ScopedTurnReview::prepare_selected_files(self.context.home.clone(),session.into(),project,skills,question,include_history,memory_target,paths),
            (None,Some(name),None) if write_target.is_none()=>ScopedTurnReview::prepare_skill_patch(self.context.home.clone(),session.into(),project,skills,question,include_history,memory_target,name),
            (Some(name),None,None) if write_target.is_none()=>ScopedTurnReview::prepare_skill_create(self.context.home.clone(),session.into(),project,skills,question,include_history,memory_target,name),
            (None,None,None)=>ScopedTurnReview::prepare(self.context.home.clone(),session.into(),project,skills,question,include_history,memory_target,write_target),
            _=>return Err(ChatFailure::conflict()),
        }.map_err(|_|ChatFailure::unavailable())?;
        let mut projection=ReviewedScopedIntent{id:String::new(),project_id:review.project_id().into(),folder:review.folder().to_owned(),
            skills:review.skills().to_vec(),history:review.history().map(|h|h.to_vec()),memory:review.memory().map(|m|ReviewedScopedMemory{target:m.target(),revision:m.revision().into(),body:m.body().into()}),revision:review.revision(),question:review.question().into(),route:review.route().into(),destination:review.destination().into(),write_target:review.write_target(),write_revision:review.write_revision().map(str::to_owned),
            create_skill:review.create_skill().map(str::to_owned),create_revision:review.create_revision().map(str::to_owned),patch_skill:review.patch_skill().map(str::to_owned),patch_revision:review.patch_revision().map(str::to_owned),selected_files:review.selected_files().map(|files|files.to_vec())};
        projection.id=self.issue_inner(session,Some(IntentAttachment::Scoped(review)))?.id;
        if !self.scoped_intent_current(session,&projection.id,None){self.cancel(session,&projection.id);return Err(ChatFailure::conflict());}
        Ok(projection)
    }
    pub fn scoped_intent_current(&self,session:&str,id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool{
        if self.checked_timing_stamp().is_err(){return false;}
        let Ok(state)=self.state.lock()else{return false;};
        if state.closed||state.active.is_some(){return false;}
        let Some(intent)=state.intent.as_ref().filter(|i|i.session==session&&i.id==id&&i.expires>Instant::now())else{return false;};
        let Some(IntentAttachment::Scoped(review))=intent.attachment.as_ref()else{return false;};
        let matched=|s:&HttpSessionSnapshot|s.identity==intent.identity&&s.revision==intent.revision;
        if review.revision()!=intent.revision||snapshot.is_some_and(|s|!matched(s)){return false;}
        review.still_current()&&snapshot_http_session(&self.context.home,session).is_ok_and(|s|matched(&s))
            &&self.checked_timing_stamp().is_ok()&&intent.expires>Instant::now()
    }
    pub fn decide_scoped(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.decide_scoped_kind(session,id,decision,0)
    }
    pub fn decide_scoped_skill_create_scope(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.decide_scoped_kind(session,id,decision,1)
    }
    pub fn decide_scoped_skill_patch_scope(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.decide_scoped_kind(session,id,decision,2)
    }
    pub fn decide_scoped_selected_files(&self,session:&str,id:&str,decision:ReviewDecision)->Result<(),ChatFailure>{
        self.decide_scoped_kind(session,id,decision,3)
    }
    fn decide_scoped_kind(&self,session:&str,id:&str,decision:ReviewDecision,kind:u8)->Result<(),ChatFailure>{
        self.checked_timing_stamp()?;
        let mut state=self.state.lock().map_err(|_|ChatFailure::unavailable())?;
        if !state.intent.as_ref().is_some_and(|intent|intent.session==session&&intent.id==id
            &&matches!(intent.attachment.as_ref(),Some(IntentAttachment::Scoped(r)) if match kind{0=>r.create_skill().is_none()&&r.patch_skill().is_none()&&r.selected_files().is_none(),1=>r.create_skill().is_some()&&r.patch_skill().is_none()&&r.selected_files().is_none(),2=>r.patch_skill().is_some()&&r.create_skill().is_none()&&r.selected_files().is_none(),3=>r.selected_files().is_some()&&r.create_skill().is_none()&&r.patch_skill().is_none()&&r.write_target().is_none(),_=>false})){
            return Err(ChatFailure::conflict());
        }
        let mut intent=Self::take_intent(&mut state,session,id)?;
        let Some(IntentAttachment::Scoped(review))=intent.attachment.take()else{return Err(ChatFailure::conflict());};
        if decision==ReviewDecision::Deny{return Ok(());}
        if review.revision()!=intent.revision{return Err(ChatFailure::conflict());}
        let question=review.question().to_owned();
        let grant=review.approve().map_err(|_|ChatFailure::conflict())?;
        self.start_intent(&mut state,intent,question,Some(ApprovedAttachment::Scoped(grant)))
    }
    /// Held separate profile skill literal view. Never expose an unrelated
    /// project-scoped review or let generic tool decisions consume it.
    #[cfg(unix)]
    pub fn held_profile_skill_review(&self,session:&str,id:&str,snapshot:&HttpSessionSnapshot)->Option<ScopedReadReview>{
        let state=self.state.lock().ok()?;
        let active=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some())?;
        let turn=active.profile_skill.as_ref()?;
        if self.checked_timing_stamp().is_err()||!turn.still_current(){active.cancel();return None;}
        if active.commit.lock().map_or(true,|c|c.cancelled||c.committed){return None;}
        let review=turn.review(snapshot);
        if self.checked_timing_stamp().is_err()||!turn.still_current(){active.cancel();return None;}
        review
    }
    #[cfg(unix)]
    pub fn held_profile_skill_review_current(&self,session:&str,id:&str,review_id:&str,snapshot:&HttpSessionSnapshot)->bool{
        self.held_profile_skill_review(session,id,snapshot).is_some_and(|r|r.id==review_id)
    }
    #[cfg(unix)]
    pub fn decide_held_profile_skill(&self,session:&str,id:&str,review_id:&str,snapshot:&HttpSessionSnapshot,decision:ReviewDecision)->bool{
        let Ok(state)=self.state.lock()else{return false;};
        let Some(active)=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some())else{return false;};
        let Some(turn)=active.profile_skill.as_ref()else{return false;};
        if self.checked_timing_stamp().is_err()||!turn.still_current(){active.cancel();return false;}
        if active.commit.lock().map_or(true,|c|c.cancelled||c.committed){return false;}
        turn.decide(snapshot,review_id,decision)
    }
    /// Separate exact owner-only content review. Generic poll/decide cannot
    /// expose/approve it. Consumers must render body and destination literally.
    pub fn scoped_tool_review(&self,session:&str,id:&str)->Option<ScopedReadReview>{
        let state=self.state.lock().ok()?;
        let active=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some())?;
        let scoped=active.scoped.as_ref()?;
        if self.checked_timing_stamp().is_err()||!scoped.still_current(){active.cancel();return None;}
        let review=scoped.review();
        if self.checked_timing_stamp().is_err()||!scoped.still_current(){active.cancel();return None;}
        review
    }
    /// Exact selected-session projection recheck, not a new read or grant.
    /// A stale old review ID does not cancel a newer legitimate tool review.
    pub fn scoped_tool_review_current(&self,session:&str,id:&str,review_id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool{
        let Ok(state)=self.state.lock()else{return false;};
        let Some(active)=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some())else{return false;};
        let Some(scoped)=active.scoped.as_ref()else{return false;};
        if self.checked_timing_stamp().is_err()||!scoped.still_current(){active.cancel();return false;}
        let current=scoped.review_matches(review_id,snapshot)&&self.checked_timing_stamp().is_ok();
        if !current&&(self.checked_timing_stamp().is_err()||!scoped.still_current()){active.cancel();}
        current
    }
    pub fn decide_scoped_tool(&self,session:&str,id:&str,review_id:&str,decision:ReviewDecision)->bool{
        let Ok(state)=self.state.lock()else{return false;};
        let Some(active)=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some())else{return false;};
        if self.checked_timing_stamp().is_err(){active.cancel();return false;}
        if active.commit.lock().map_or(true,|c|c.cancelled||c.committed){return false;}
        active.scoped.as_ref().is_some_and(|s|s.decide(review_id,decision))
    }
    /// Held separate write review/decision. A read approval can never
    /// approve this mutation. No raw candidate is persisted by the host.
    pub fn scoped_memory_write_review(&self,session:&str,id:&str)->Option<ScopedMemoryWriteReview>{
        self.checked_timing_stamp().ok()?;
        let state=self.state.lock().ok()?;
        let active=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some())?;
        let scoped=active.scoped.as_ref()?;
        if !scoped.still_current(){active.cancel();return None;}
        let review=scoped.memory_write_review()?;
        self.checked_timing_stamp().ok()?;
        Some(review)
    }
    pub fn scoped_memory_write_review_current(&self,session:&str,id:&str,review_id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool{
        let Ok(state)=self.state.lock()else{return false;};
        let Some(active)=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some())else{return false;};
        let Some(scoped)=active.scoped.as_ref()else{return false;};
        if self.checked_timing_stamp().is_err()||!scoped.still_current(){active.cancel();return false;}
        let current=scoped.memory_write_review_matches(review_id,snapshot)&&self.checked_timing_stamp().is_ok();
        if !current&&(self.checked_timing_stamp().is_err()||!scoped.still_current()){active.cancel();}
        current
    }
    pub fn decide_scoped_memory_write(&self,session:&str,id:&str,review_id:&str,decision:ReviewDecision)->bool{
        let Ok(state)=self.state.lock()else{return false;};
        let Some(active)=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some())else{return false;};
        if self.checked_timing_stamp().is_err(){active.cancel();return false;}
        if active.commit.lock().map_or(true,|c|c.cancelled||c.committed||c.memory.is_some()||c.memory_attempt!=WriteAttempt::NotAttempted){return false;}
        let Some(scoped)=active.scoped.as_ref()else{return false;};
        // A stale artifact must wake the waiting broker. A wrong/old review
        // ID by itself must not cancel a still-current legitimate request.
        if !scoped.still_current(){active.cancel();return false;}
        if !scoped.memory_write_review_matches(review_id,None){
            if !scoped.still_current(){active.cancel();}
            return false;
        }
        scoped.decide_memory_write(review_id,decision)
    }
    /// Separate held skill proposal projection, never the generic/read or
    /// memory approval. The body is literal and kept off the saved ledger.
    pub fn scoped_skill_create_review(&self,session:&str,id:&str)->Option<ScopedSkillCreateReview>{
        self.checked_timing_stamp().ok()?;
        let state=self.state.lock().ok()?;
        let active=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some()&&a.create_skill.is_some())?;
        let scoped=active.scoped.as_ref()?;
        if !scoped.still_current(){active.cancel();return None;}
        let review=scoped.skill_create_review()?;
        self.checked_timing_stamp().ok()?;
        Some(review)
    }
    pub fn scoped_skill_create_review_current(&self,session:&str,id:&str,review_id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool{
        let Ok(state)=self.state.lock()else{return false;};
        let Some(active)=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some()&&a.create_skill.is_some())else{return false;};
        let Some(scoped)=active.scoped.as_ref()else{return false;};
        if self.checked_timing_stamp().is_err()||!scoped.still_current(){active.cancel();return false;}
        let current=scoped.skill_create_review_matches(review_id,snapshot)&&self.checked_timing_stamp().is_ok();
        if !current&&(self.checked_timing_stamp().is_err()||!scoped.still_current()){active.cancel();}
        current
    }
    pub fn decide_scoped_skill_create(&self,session:&str,id:&str,review_id:&str,decision:ReviewDecision)->bool{
        let Ok(state)=self.state.lock()else{return false;};
        let Some(active)=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some()&&a.create_skill.is_some())else{return false;};
        if self.checked_timing_stamp().is_err(){active.cancel();return false;}
        if active.commit.lock().map_or(true,|c|c.cancelled||c.committed||c.skill.is_some()||c.skill_attempt!=WriteAttempt::NotAttempted){return false;}
        let Some(scoped)=active.scoped.as_ref()else{return false;};
        if !scoped.still_current(){active.cancel();return false;}
        if !scoped.skill_create_review_matches(review_id,None){
            if !scoped.still_current(){active.cancel();}
            return false;
        }
        scoped.decide_skill_create(review_id,decision)
    }
    pub fn scoped_skill_patch_review(&self,session:&str,id:&str)->Option<ScopedSkillPatchReview>{
        let state=self.state.lock().ok()?;
        let active=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some()&&a.patch_skill.is_some())?;
        let scoped=active.scoped.as_ref()?;
        if self.checked_timing_stamp().is_err()||!scoped.still_current(){active.cancel();return None;}
        let review=scoped.skill_patch_review();
        if self.checked_timing_stamp().is_err()||!scoped.still_current(){active.cancel();return None;}
        review
    }
    pub fn scoped_skill_patch_review_current(&self,session:&str,id:&str,review_id:&str,snapshot:Option<&HttpSessionSnapshot>)->bool{
        let Ok(state)=self.state.lock()else{return false;};
        let Some(active)=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some()&&a.patch_skill.is_some())else{return false;};
        let Some(scoped)=active.scoped.as_ref()else{return false;};
        if self.checked_timing_stamp().is_err()||!scoped.still_current(){active.cancel();return false;}
        let current=scoped.skill_patch_review_matches(review_id,snapshot)&&self.checked_timing_stamp().is_ok();
        if !current&&(self.checked_timing_stamp().is_err()||!scoped.still_current()){active.cancel();}
        current
    }
    pub fn decide_scoped_skill_patch(&self,session:&str,id:&str,review_id:&str,decision:ReviewDecision)->bool{
        let Ok(state)=self.state.lock()else{return false;};
        let Some(active)=state.active.as_ref().filter(|a|a.session==session&&a.id==id&&a.worker.is_some()&&a.patch_skill.is_some())else{return false;};
        if self.checked_timing_stamp().is_err(){active.cancel();return false;}
        if active.commit.lock().map_or(true,|c|c.cancelled||c.committed||c.skill.is_some()||c.skill_attempt!=WriteAttempt::NotAttempted){return false;}
        let Some(scoped)=active.scoped.as_ref()else{return false;};
        if !scoped.still_current(){active.cancel();return false;}
        if !scoped.skill_patch_review_matches(review_id,None){
            if self.checked_timing_stamp().is_err()||!scoped.still_current(){active.cancel();}
            return false;
        }
        scoped.decide_skill_patch(review_id,decision)
    }
    pub fn take_scoped_skill_patch_receipt(&self,session:&str,id:&str)->Option<ScopedSkillPatchTerminalReceipt>{
        let mut state=self.state.lock().ok()?;
        let active=state.active.as_mut().filter(|a|a.session==session&&a.id==id&&a.patch_skill.is_some())?;
        active.terminal_skill_receipt(&self.context.home).map(ScopedSkillPatchTerminalReceipt)
    }
    /// Only after worker join. The opaque receipt survives leaving the view,
    /// cancellation and terminal chat errors; projection is physical-profile
    /// scoped. Caller must retain it without automatic retry/rollback.
    pub fn take_scoped_skill_receipt(&self,session:&str,id:&str)->Option<ScopedSkillTerminalReceipt>{
        let mut state=self.state.lock().ok()?;
        let active=state.active.as_mut().filter(|a|a.session==session&&a.id==id&&a.create_skill.is_some())?;
        active.terminal_skill_receipt(&self.context.home)
    }
    /// Owner-only historical result of this exact active turn, including a
    /// durable write followed by cancellation/failure of chat persistence.
    /// No memory entry or current private target is read or exposed here.
    pub fn scoped_memory_outcome(&self,session:&str,id:&str)->Option<ScopedMemoryOutcome>{
        let state=self.state.lock().ok()?;
        let active=state.active.as_ref().filter(|a|a.session==session&&a.id==id)?;
        if !matches_historical_profile(&self.context.home,&self.context.home,&active.origin_profile){return None;}
        let commit=active.commit.lock().ok()?;
        let (target,publication)=commit.memory?;
        Some(ScopedMemoryOutcome{target,publication,chat_saved:commit.committed})
    }
    /// Drain one terminal outcome before replacing a write-capable Active.
    /// This remains available after cancellation, leave-view, or shutdown;
    /// the opaque receipt itself enforces physical profile projection.
    pub fn take_scoped_memory_receipt(&self,session:&str,id:&str)->Option<ScopedMemoryTerminalReceipt>{
        let mut state=self.state.lock().ok()?;
        let active=state.active.as_mut().filter(|a|a.session==session&&a.id==id)?;
        active.terminal_memory_receipt(&self.context.home)
    }
    fn issue_inner(&self, session: &str, attachment: Option<IntentAttachment>) -> Result<ReviewedIntent, ChatFailure> {
        self.checked_timing_stamp()?;
        let config = local_provider_config(&self.context.config)?;
        let snapshot = snapshot_http_session(&self.context.home, session).map_err(scope_error)?;
        let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
        if state.closed {
            return Err(ChatFailure::unavailable());
        }
        if let Some(active) = state.active.as_mut() {
            active.reap();
            if active.worker.is_some() || active.has_undrained_write() {
                return Err(ChatFailure::conflict());
            }
        }
        state.active = None;
        state.default_composer=None;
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
        self.checked_timing_stamp()?;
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
        if self.checked_timing_stamp().is_err(){return false;}
        let Ok(state)=self.state.lock()else{return false;};
        if state.closed||state.active.is_some(){return false;}
        let Some(intent)=state.intent.as_ref().filter(|i|i.session==session&&i.id==id&&i.expires>Instant::now())else{return false;};
        let Some(IntentAttachment::Skill(skill))=intent.attachment.as_ref()else{return false;};
        let matched=|s:&HttpSessionSnapshot|s.identity==intent.identity&&s.revision==intent.revision;
        if snapshot.is_some_and(|s|!matched(s)){return false;}
        skill.review.still_current()
            &&snapshot_http_session(&self.context.home,session).is_ok_and(|s|matched(&s))
            &&self.checked_timing_stamp().is_ok()&&intent.expires>Instant::now()
    }
    /// Separate owner decision; exact session and intent, no supplied replacement
    /// question, skill bytes, provider, or tool authority. Denial consumes.
    pub fn decide_skill(&self, session: &str, id: &str, decision: ReviewDecision)
        -> Result<(), ChatFailure> {
        self.checked_timing_stamp()?;
        let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
        let mut intent = Self::take_intent(&mut state, session, id)?;
        let Some(IntentAttachment::Skill(skill)) = intent.attachment.take() else {return Err(ChatFailure::conflict());};
        if decision == ReviewDecision::Deny { return Ok(()); }
        let grant = skill.review.approve().map_err(|_| ChatFailure::conflict())?;
        self.start_intent(&mut state, intent, skill.question, Some(ApprovedAttachment::Skill(grant)))
    }

    fn take_intent(state: &mut HostState, session: &str, id: &str) -> Result<Intent, ChatFailure> {
        if state.closed || state.active.is_some() { return Err(ChatFailure::conflict()); }
        #[cfg(unix)]
        if state.intent.as_ref().is_some_and(|i|matches!(i.attachment.as_ref(),Some(IntentAttachment::Profile{..}))){
            return Err(ChatFailure::conflict());
        }
        let intent = state.intent.take().ok_or_else(ChatFailure::conflict)?;
        if intent.id != id || intent.session != session || intent.expires <= Instant::now() {
            return Err(ChatFailure::conflict());
        }
        Ok(intent)
    }

    fn start_intent(&self, state: &mut HostState, intent: Intent, question: String,
        attachment: Option<ApprovedAttachment>) -> Result<(), ChatFailure> {
        let profile = self.checked_timing_stamp()?;
        let origin_profile=profile.clone();
        #[cfg(unix)]
        let profile_skill_names=match attachment.as_ref(){
            Some(ApprovedAttachment::Profile{context,..}) if context.mode()==ProfileContextMode::CandidateSkillView=>
                Some(context.candidate_skill_names().ok_or_else(ChatFailure::conflict)?),
            _=>None,
        };
        #[cfg(not(unix))]
        let profile_skill_names:Option<Vec<String>>=None;
        let write_target=match attachment.as_ref(){Some(ApprovedAttachment::Scoped(grant))=>grant.write_target(),_=>None};
        let create_skill=match attachment.as_ref(){Some(ApprovedAttachment::Scoped(grant))=>grant.create_skill().map(str::to_owned),_=>None};
        let patch_skill=match attachment.as_ref(){Some(ApprovedAttachment::Scoped(grant))=>grant.patch_skill().map(str::to_owned),_=>None};
        let selected_paths=match attachment.as_ref(){Some(ApprovedAttachment::Scoped(grant))=>grant.selected_paths().map(|paths|paths.to_vec()),_=>None};
        if usize::from(write_target.is_some())+usize::from(create_skill.is_some())+usize::from(patch_skill.is_some())+usize::from(selected_paths.is_some())>1{return Err(ChatFailure::conflict());}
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
        // Only the currently reviewed persisted read-only timing mode may
        // opt into longer requests. Every mutation remains legacy5. Same
        // 80s worker / 90s durable claim; no model-driven selection.
        let slow=self.timing.mode()==AgentTimingMode::ReadOnlySlow
            &&write_target.is_none()&&create_skill.is_none()&&patch_skill.is_none();
        let turn_deadline=ticket.expires;
        let request_budget=if slow{ReviewedRequestBudget::held_read_only(turn_deadline).ok_or_else(ChatFailure::conflict)?}
            else if selected_paths.is_some()||profile_skill_names.is_some(){ReviewedRequestBudget::held_standard(turn_deadline).ok_or_else(ChatFailure::conflict)?}
            else{ReviewedRequestBudget::default()};
        #[cfg(unix)]
        let claim=match attachment.as_ref(){
            Some(ApprovedAttachment::Profile{absence,..})=>Claim::acquire_profile(&ticket,absence)?,
            _=>Claim::acquire(&ticket)?,
        };
        #[cfg(not(unix))]
        let claim=Claim::acquire(&ticket)?;
        let snapshot = verify_snapshot(&ticket)?;
        #[cfg(unix)]
        let profile_pending=match attachment.as_ref(){
            Some(ApprovedAttachment::Profile{context,absence})=>{
                if intent.expires<=Instant::now()||!absence.still_current(){return Err(ChatFailure::conflict());}
                let proof=context.retained_policy_proof().ok_or_else(ChatFailure::conflict)?;
                if intent.expires<=Instant::now()||!absence.still_current(){return Err(ChatFailure::conflict());}
                Some((proof,absence.clone()))
            },
            _=>None,
        };
        let interrupt = InterruptController::new();
        let guard = Arc::new(Guard {
            context: self.context.clone(),
            ticket,
            claim,
            interrupt: interrupt.clone(),
            timing:self.timing.clone(),
            #[cfg(unix)]
            profile_absence:profile_pending.as_ref().map(|(_,absence)|absence.clone()),
            #[cfg(unix)]
            profile_proof:profile_pending.as_ref().map(|(proof,_)|proof.clone()),
        });
        let broker = Arc::new(if slow||selected_paths.is_some()||profile_skill_names.is_some(){ApprovalBroker::bounded_by_turn(turn_deadline)}else{ApprovalBroker::default()});
        let commit=Arc::new(Mutex::new(CommitState{cancelled:false,committed:false,memory:None,memory_attempt:WriteAttempt::NotAttempted,skill:None,skill_attempt:WriteAttempt::NotAttempted}));
        let (attachment,scoped)=match attachment{
            Some(ApprovedAttachment::Scoped(grant))=>{
                let selected_guard=Arc::downgrade(&guard);
                let publication_state=commit.clone();
                let publication_guard=Arc::downgrade(&guard);
                let publication=Arc::new(move|addition:nero_config::curated_memory::ReviewedMemoryAddition,current:&dyn Fn()->bool|{
                    use nero_config::curated_memory::MemoryAdditionOutcome;
                    let target=addition.target();
                    let Ok(mut state)=publication_state.lock()else{return MemoryAdditionOutcome::Refused;};
                    if state.cancelled||state.committed||state.memory.is_some()||state.memory_attempt!=WriteAttempt::NotAttempted{return MemoryAdditionOutcome::Refused;}
                    state.memory_attempt=WriteAttempt::Entered;
                    let result=addition.commit(||current()&&publication_guard.upgrade().is_some_and(|g|g.verify().is_ok()));
                    state.memory=match &result{
                        MemoryAdditionOutcome::Saved(_)=>Some((target,MemoryWritePublication::Saved)),
                        MemoryAdditionOutcome::PublishedUncertain=>Some((target,MemoryWritePublication::PublishedUncertain)),
                        MemoryAdditionOutcome::Refused=>{state.memory_attempt=WriteAttempt::DefinitiveRefusal;None},
                    };
                    result
                });
                let external=Arc::new(move||selected_guard.upgrade().is_some_and(|g|g.verify().is_ok()));
                let controller=if let Some(name)=patch_skill.clone(){
                    let skill_state=commit.clone();let skill_guard=Arc::downgrade(&guard);
                    let home=self.context.home.clone();let policy=self.context.config.skills.clone();
                    let patch_publication=Arc::new(move|candidate:ReviewedPortableSkillPatch,current:&(dyn Fn()->bool+Send+Sync)|{
                        let Ok(mut state)=skill_state.lock()else{return PortableSkillPatchOutcome::PublishedUncertain;};
                        if state.cancelled||state.committed||state.skill.is_some()||state.skill_attempt!=WriteAttempt::NotAttempted||candidate.name()!=name{return PortableSkillPatchOutcome::NotPublished;}
                        state.skill_attempt=WriteAttempt::Entered;
                        let result=candidate.commit(&home,&policy,||current()&&skill_guard.upgrade().is_some_and(|g|g.verify().is_ok()));
                        state.skill=match &result{
                            PortableSkillPatchOutcome::Saved(_)=>Some(SkillTerminalPublication::Saved),
                            PortableSkillPatchOutcome::PublishedUncertain=>Some(SkillTerminalPublication::Uncertain),
                            PortableSkillPatchOutcome::NotPublished=>{state.skill_attempt=WriteAttempt::DefinitiveRefusal;None},
                        };
                        result
                    });
                    ScopedToolController::new_with_skill_patch(grant,broker.clone(),interrupt.clone(),external,patch_publication)
                }else if let Some(name)=create_skill.clone(){
                    let skill_state=commit.clone();
                    let skill_guard=Arc::downgrade(&guard);
                    let home=self.context.home.clone();let policy=self.context.config.skills.clone();
                    let skill_publication=Arc::new(move|candidate:ReviewedPortableSkillCreate,current:&(dyn Fn()->bool+Send+Sync)|{
                        let Ok(mut state)=skill_state.lock()else{return PortableSkillCreateOutcome::PublishedUncertain;};
                        if state.cancelled||state.committed||state.skill.is_some()||state.skill_attempt!=WriteAttempt::NotAttempted
                            ||candidate.name()!=name{return PortableSkillCreateOutcome::NotPublished;}
                        state.skill_attempt=WriteAttempt::Entered;
                        // Strict portable create does only synchronous checked
                        // descriptor work, with a ready before-publish future.
                        // Never block a reactor, spawn or detach a future. An
                        // unexpected Pending is dropped; its owned stage guard
                        // cleans only exact temporary entries, and publication
                        // remains conservatively uncertain.
                        let result=candidate.commit(&home,&policy,||current()&&skill_guard.upgrade().is_some_and(|g|g.verify().is_ok()))
                            .now_or_never().unwrap_or(PortableSkillCreateOutcome::PublishedUncertain);
                        state.skill=match &result{
                            PortableSkillCreateOutcome::Saved(_)=>Some(SkillTerminalPublication::Saved),
                            PortableSkillCreateOutcome::PublishedUncertain=>Some(SkillTerminalPublication::Uncertain),
                            PortableSkillCreateOutcome::NotPublished=>{state.skill_attempt=WriteAttempt::DefinitiveRefusal;None},
                        };
                        result
                    });
                    ScopedToolController::new_with_skill_create(grant,broker.clone(),interrupt.clone(),external,publication,skill_publication)
                }else{
                    ScopedToolController::new(grant,broker.clone(),interrupt.clone(),external,publication)
                }.map_err(|_|ChatFailure::conflict())?;
                (None,Some(controller))
            },
            other=>(other,None),
        };
        #[cfg(unix)]
        let (attachment,profile_skill)=match attachment{
            Some(ApprovedAttachment::Profile{context,..}) if context.mode()==ProfileContextMode::CandidateSkillView=>{
                let guarded=Arc::downgrade(&guard);
                let controller=ProfileSkillTurn::new(context,broker.clone(),interrupt.clone(),
                    Arc::new(move||guarded.upgrade().is_some_and(|g|g.verify().is_ok()))).ok_or_else(ChatFailure::conflict)?;
                (None,Some(controller))
            },
            other=>(other,None),
        };
        #[cfg(unix)]
        let worker_profile_skill=profile_skill.clone();
        let worker_scoped=scoped.clone();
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
            guard: guard.clone(),allowed_create_skill:create_skill.clone(),allowed_patch_skill:patch_skill.clone(),allowed_selected_paths:selected_paths,allowed_profile_skill_names:profile_skill_names,request_budget,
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
        .map_err(|_| ChatFailure::conflict())?.with_reviewed_request_budget(request_budget);
        let route = selected.route;
        let commit_worker = commit.clone();
        let worker = std::thread::Builder::new()
            .name("nero-reviewed-agent".into())
            .spawn(move || {
                let _scoped_cleanup=ScopedCleanup(worker_scoped.clone());
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .worker_threads(2)
                    .build()
                    .map_err(|_| ChatFailure::unavailable())?;
                let (result, completion) = runtime.block_on(async {
                    if let Some(controller)=worker_scoped{
                        return agent.run_scoped(controller).await.map(|(result,completion)|(result,Some(TurnCompletion::Scoped(completion))));
                    }
                    #[cfg(unix)]
                    if let Some(controller)=worker_profile_skill{
                        return agent.run_with_profile_candidate_skill_for_commit(controller).await.map(|(result,completion)|(result,Some(TurnCompletion::ProfileSkill(completion))));
                    }
                    match attachment {
                        Some(ApprovedAttachment::Skill(skill)) => agent.run_with_reviewed_skill_for_commit(question.clone(), skill)
                            .await.map(|(result, completion)| (result, Some(TurnCompletion::Skill(completion)))),
                        Some(ApprovedAttachment::Project(context)) => agent.run_with_project_context_for_commit(context)
                            .await.map(|(result, completion)| (result, Some(TurnCompletion::Project(completion)))),
                        Some(ApprovedAttachment::Memory(context)) => agent.run_with_memory_context_for_commit(context)
                            .await.map(|(result, completion)| (result, Some(TurnCompletion::Memory(completion)))),
                        Some(ApprovedAttachment::History(history)) => agent.run_with_history_for_commit(history)
                            .await.map(|(result, completion)| (result, Some(TurnCompletion::History(completion)))),
                        #[cfg(unix)]
                        Some(ApprovedAttachment::Profile{context,..})=>agent.run_with_profile_context_for_commit(context)
                            .await.map(|(result,completion)|(result,Some(TurnCompletion::Profile(completion)))),
                        Some(ApprovedAttachment::Scoped(_))=>Err(rejected()),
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
                #[cfg(unix)]
                if matches!(completion.as_ref(),Some(TurnCompletion::Profile(_)|TurnCompletion::ProfileSkill(_))){
                    let absence=guard.profile_absence.as_ref().ok_or_else(ChatFailure::conflict)?;
                    let sources_current=||match completion.as_ref(){
                        Some(TurnCompletion::Profile(profile))=>profile.sources_current(),
                        Some(TurnCompletion::ProfileSkill(skill))=>skill.completed_sources_current(),
                        _=>false,
                    };
                    let receipt=append_claimed_profile_agent_result_with_guarded_receipt(
                        &guard.ticket.home,&guard.ticket.session,&snapshot,&question,&result.messages,&route,&guard.claim.claim_id,absence,
                        &||guard.verify_non_db().is_ok()&&sources_current()&&guard.verify_non_db().is_ok()
                    ).map_err(scope_error)?;
                    commit.committed=true;
                    return Ok(receipt);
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
            scoped,
            commit,
            write_target,create_skill,patch_skill,
            origin_profile,
            receipt_taken:false,
            #[cfg(unix)]
            profile_pending,
            #[cfg(unix)]
            profile_skill,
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
            self.checked_timing_stamp().is_err()||!receipt.still_current(&self.context.home,session))){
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
        if self.checked_timing_stamp().is_err() {
            active.cancel();
        }
        #[cfg(unix)]
        if active.profile_pending.as_ref().is_some_and(|(proof,absence)|!proof.current()||!absence.still_current())
            ||active.profile_skill.as_ref().is_some_and(|turn|!turn.still_current()){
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
            self.checked_timing_stamp().is_ok()&&receipt.matches_snapshot(session,snapshot)));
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
        if self.checked_timing_stamp().is_err() {
            active.cancel();
            return false;
        }
        #[cfg(unix)]
        if active.profile_pending.as_ref().is_some_and(|(proof,absence)|!proof.current()||!absence.still_current()){
            active.cancel();return false;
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
            state.default_composer=None;
            if let Some(a) = state.active.as_ref() {
                a.cancel();
            }
        }
    }
    /// Held UI retirement boundary. Cancellation and actual worker join
    /// precede transfer of the historical skill receipt, even if mutation
    /// state was poisoned. Never infer outcome from a pending worker.
    pub(crate) fn close_and_take_skill_receipt(&mut self,session:&str,id:&str)->Option<ScopedSkillTerminalReceipt>{
        let state=self.state.get_mut().unwrap_or_else(|e|e.into_inner());
        if !state.active.as_ref().is_some_and(|a|a.session==session&&a.id==id&&a.create_skill.is_some()){return None;}
        state.closed=true;state.intent=None;state.default_composer=None;
        let active=state.active.as_mut()?;
        active.cancel();active.interrupt.interrupt(None);active.broker.cancel_all();
        if let Some(worker)=active.worker.take(){
            active.result=Some(worker.join().unwrap_or_else(|_|Err(ChatFailure::conflict())));
            active.scoped=None;
        }
        active.terminal_skill_receipt(&self.context.home)
    }
    /// Held patch consumers must retain this opaque result before retiring
    /// a host. No existing active controller/route uses the patch capability.
    pub fn close_and_take_skill_patch_receipt(&mut self,session:&str,id:&str)->Option<ScopedSkillPatchTerminalReceipt>{
        let state=self.state.get_mut().unwrap_or_else(|e|e.into_inner());
        if !state.active.as_ref().is_some_and(|a|a.session==session&&a.id==id&&a.patch_skill.is_some()){return None;}
        state.closed=true;state.intent=None;state.default_composer=None;
        let active=state.active.as_mut()?;
        active.cancel();active.interrupt.interrupt(None);active.broker.cancel_all();
        if let Some(worker)=active.worker.take(){
            active.result=Some(worker.join().unwrap_or_else(|_|Err(ChatFailure::conflict())));
            active.scoped=None;
        }
        active.terminal_skill_receipt(&self.context.home).map(ScopedSkillPatchTerminalReceipt)
    }
    pub fn shutdown(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            state.intent = None;
            state.default_composer=None;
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
        state.default_composer=None;
        if let Some(active) = state.active.as_mut() {
            active.cancel();
            // Even poisoned state cannot detach a worker.
            active.interrupt.interrupt(None);
            active.broker.cancel_all();
            #[cfg(unix)] if let Some(turn)=active.profile_skill.as_ref(){turn.cancel();}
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

    // Source-derived baseline oracle, not an executed Python reference.
    // Every question/answer is unique. The fixture refuses to pretend the
    // model remembered a prior answer if it was not actually on the wire.
    const DIFF_QUESTIONS: [&str;3] = [
        "DIFF-TURN-1: remember synthetic blue marker",
        "DIFF-TURN-2: recall previous marker then continue",
        "DIFF-TURN-3: recall the whole conversation",
    ];
    const DIFF_ANSWERS: [&str;3] = [
        "DIFF-ANSWER-1: blue marker stored",
        "DIFF-ANSWER-2: blue marker recalled",
        "DIFF-ANSWER-3: complete conversation recalled",
    ];
    const DIFF_MISSING: [&str;3] = [
        "DIFF-MISMATCH-1: unexpected context",
        "DIFF-MISMATCH-2: predecessor absent or changed",
        "DIFF-MISMATCH-3: history absent or changed",
    ];
    fn plain_wire(messages: &[Value]) -> Vec<Value> {
        messages.iter().filter(|m|m["role"]!="system").cloned().collect()
    }
    fn ideal_wire(turn:usize) -> Vec<Value> {
        let mut expected=Vec::new();
        for i in 0..turn {
            expected.push(json!({"role":"user","content":DIFF_QUESTIONS[i]}));
            expected.push(json!({"role":"assistant","content":DIFF_ANSWERS[i]}));
        }
        expected.push(json!({"role":"user","content":DIFF_QUESTIONS[turn]}));
        expected
    }
    fn diff_reply(messages:&[Value]) -> Option<Value>{
        let current=messages.last()?.get("content")?.as_str()?;
        let turn=DIFF_QUESTIONS.iter().position(|q|*q==current)?;
        // Normalize only the logical non-system role/content pair for this
        // intentionally tool-free fixture. Tool-call identities would need
        // their own exact projection in a later differential scenario.
        let actual:Vec<_>=plain_wire(messages).iter().map(|m|json!({"role":m["role"],"content":m["content"]})).collect();
        let answer=if actual==ideal_wire(turn){DIFF_ANSWERS[turn]}else{DIFF_MISSING[turn]};
        Some(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":answer}}]}))
    }

    const PROFILE_V2_BODY:&str="# Profile fixture workflow\nInspect the selected synthetic diff and report observed evidence.";
    #[derive(Clone, Default)]
    struct Mock {
        requests: Arc<Mutex<Vec<Value>>>,
        // Test-only event emitted when the actual loopback fixture receives
        // a request. Avoid hammering full profile/claim checks while the
        // worker is still preparing its first model call.
        received: Arc<tokio::sync::Notify>,
    }
    async fn model(
        AxumState(mock): AxumState<Mock>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        assert!(!headers.contains_key(axum::http::header::AUTHORIZATION));
        assert_eq!(body["model"], "fixture-model");
        assert_eq!(body["stream"], false);
        mock.requests.lock().unwrap().push(body.clone());
        mock.received.notify_one();
        let messages = body["messages"].as_array().unwrap();
        if let Some(answer)=diff_reply(messages) { return Json(answer); }
        if let Some(question)=messages.iter().rev().find_map(|m|m["content"].as_str().filter(|s|m["role"]=="user"&&s.starts_with("Profile skill v2 fixture"))){
            let tools=body["tools"].as_array().unwrap();assert_eq!(tools.len(),2);
            let skill=tools.iter().find(|t|t["function"]["name"]=="skill_view").unwrap();
            assert_eq!(skill.pointer("/function/parameters/properties/name/enum"),Some(&json!(["profile-guide"])));
            assert_eq!(skill.pointer("/function/parameters/additionalProperties"),Some(&json!(false)));
            assert!(tools.iter().any(|t|t["function"]["name"]=="project_summary"));
            let prompt=messages[1]["content"].as_str().unwrap();
            assert!(prompt.contains("PROFILE IDENTITY FIXTURE")&&prompt.contains("PROFILE MEMORY FIXTURE")&&prompt.contains("PROFILE USER FIXTURE"));
            let results=messages.iter().filter(|m|m["role"]=="tool").collect::<Vec<_>>();
            let mode=question.strip_prefix("Profile skill v2 fixture ").unwrap();
            if mode=="history"{assert!(messages.iter().any(|m|m["content"]=="Previous synthetic question")&&messages.iter().any(|m|m["content"]=="Previous synthetic answer"));}
            if results.is_empty(){
                assert!(messages.iter().all(|m|!m["content"].as_str().unwrap_or_default().contains(PROFILE_V2_BODY)));
                assert!(!body.to_string().contains("Inspect the selected synthetic diff and report observed evidence."));
                let(name,args)=match mode{
                    "aggregate"=>("project_summary","{}"),
                    "foreign"=>("skill_view","{\"name\":\"foreign-guide\"}"),
                    "duplicate"=>("skill_view","{\"name\":\"profile-guide\",\"name\":\"profile-guide\"}"),
                    "other-tool"=>("read_file","{\"path\":\"SKILL.md\"}"),
                    _=>("skill_view","{\"name\":\"profile-guide\"}"),
                };
                if mode!="no-tool"{
                    return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"profile-skill-v2-call","type":"function","function":{"name":name,"arguments":args}}]}}]}));
                }
            }else{
                assert_eq!(results.len(),1);assert_eq!(results[0]["tool_call_id"],"profile-skill-v2-call");
                let value:Value=serde_json::from_str(results[0]["content"].as_str().unwrap()).unwrap();
                if mode=="aggregate"{assert_eq!(value,json!({"registered":1,"ready":1,"missing_or_changed":0}));}
                else{assert_eq!(value["name"],"profile-guide");assert_eq!(value["content"],PROFILE_V2_BODY);assert!(value["revision"].as_str().unwrap().starts_with("sha256:"));}
                if mode=="second-call"{
                    return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"extra","type":"function","function":{"name":"project_summary","arguments":"{}"}}]}}]}));
                }
            }
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":format!("Reviewed answer for {question}.")}}]}));
        }
        if let Some(question)=messages.iter().rev().find_map(|m|m["content"].as_str().filter(|s|m["role"]=="user"&&s.starts_with("Normal profile fixture"))){
            assert_eq!(body["tools"].as_array().unwrap().len(),1);
            assert_eq!(body["tools"][0]["function"]["name"],"project_summary");
            let prompt=messages[1]["content"].as_str().unwrap();
            for marker in ["PROFILE IDENTITY FIXTURE","PROFILE MEMORY FIXTURE","PROFILE USER FIXTURE","profile-guide"]{assert!(prompt.contains(marker));}
            assert!(!body.to_string().contains("PROFILE SKILL BODY PRIVATE"));
            let calls=messages.iter().filter(|m|m["role"]=="tool").collect::<Vec<_>>();
            if question.ends_with("tool")&&calls.is_empty(){
                return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"profile-count","type":"function","function":{"name":"project_summary","arguments":"{}"}}]}}]}));
            }
            if question.ends_with("tool"){
                assert_eq!(calls.len(),1);assert_eq!(calls[0]["tool_call_id"],"profile-count");
                assert_eq!(serde_json::from_str::<Value>(calls[0]["content"].as_str().unwrap()).unwrap()["ready"],1);
            }else{assert!(calls.is_empty());}
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":format!("Reviewed answer for {question}.")}}]}));
        }
        if let Some(question)=messages.iter().find_map(|m|m["content"].as_str().filter(|s|m["role"]=="user"&&s.starts_with("Selected files fixture"))){
            let calls=messages.iter().filter(|m|m["role"]=="tool").collect::<Vec<_>>();
            let schema=body["tools"].as_array().unwrap().iter().find(|t|t["function"]["name"]=="read_file").unwrap();
            assert_eq!(schema.pointer("/function/parameters/properties/path/enum"),Some(&json!(SELECTED_NAMES)));
            assert_eq!(body["tools"].as_array().unwrap().len(),2);
            let emit=|id:&str,args:Value|Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":"read_file","arguments":args.to_string()}}]}}]}));
            let answer=||Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Selected files reviewed; no code changed or tests run."}}]}));
            assert!(!body.to_string().contains("UNSELECTED_SELECTED_FIXTURE"));
            if calls.is_empty(){
                for text in SELECTED_BODIES{assert!(!body.to_string().contains(text));}
                if question.ends_with("early"){return answer();}
                if question.ends_with("wrong"){return emit("selected-wrong",json!({"path":"other.rs"}));}
                if question.ends_with("extra"){return emit("selected-extra",json!({"path":SELECTED_NAMES[1],"offset":1}));}
                return emit("selected-b",json!({"path":SELECTED_NAMES[1]}));
            }
            let order=[1,0,2];
            for (i,call) in calls.iter().enumerate(){
                let result:Value=serde_json::from_str(call["content"].as_str().unwrap()).unwrap();
                assert_eq!(result["name"],SELECTED_NAMES[order[i]]);assert_eq!(result["content"],SELECTED_BODIES[order[i]]);
                assert_eq!(call["tool_call_id"],["selected-b","selected-a","selected-c"][i]);
            }
            return match calls.len(){
                1=>{
                    if question.ends_with("early-after-one"){return answer();}
                    if question.ends_with("repeat"){return emit("selected-repeat",json!({"path":SELECTED_NAMES[1]}));}
                    if question.ends_with("duplicate-id"){return emit("selected-b",json!({"path":SELECTED_NAMES[0]}));}
                    emit("selected-a",json!({"path":SELECTED_NAMES[0]}))
                }
                2=>emit("selected-c",json!({"path":SELECTED_NAMES[2]})),
                3=>answer(),
                _=>panic!("unexpected selected-file continuation"),
            }
        }
        if let Some(question)=messages.iter().find_map(|m|m["content"].as_str().filter(|s|m["role"]=="user"&&s.starts_with("Skill patch fixture"))){
            let calls=messages.iter().filter(|m|m["role"]=="tool").collect::<Vec<_>>();
            let emit=|id:&str,name:&str,args:Value|Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}));
            if calls.is_empty(){
                assert!(!body.to_string().contains(PATCH_BEFORE));
                if question.ends_with("no-proposal"){
                    return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"No enhancement needed; reviewed task only."}}]}));
                }
                if question.ends_with("early"){return emit("patch-too-early","skill_manage",json!({"action":"patch","name":PATCH_NAME,"expected_revision":format!("sha256:{}","0".repeat(64)),"old_string":PATCH_BEFORE,"new_string":PATCH_AFTER}));}
                return emit("patch-read","skill_view",json!({"name":PATCH_NAME}));
            }
            assert_eq!(calls.len(),1,"no continuation once patch publication attempted");
            let reviewed:Value=serde_json::from_str(calls[0]["content"].as_str().unwrap()).unwrap();
            assert_eq!(reviewed["name"],PATCH_NAME);assert!(reviewed["content"].as_str().unwrap().contains(PATCH_BEFORE));
            let name=if question.ends_with("wrong-target"){"other-skill"}else{PATCH_NAME};
            let revision=if question.ends_with("wrong-revision"){format!("sha256:{}","0".repeat(64))}else{reviewed["revision"].as_str().unwrap().into()};
            return emit("patch-write","skill_manage",json!({"action":"patch","name":name,"expected_revision":revision,"old_string":PATCH_BEFORE,"new_string":PATCH_AFTER}));
        }
        if body["tools"].as_array().unwrap().iter().any(|tool|tool["function"]["name"]=="skill_manage"){
            let question=messages.iter().find_map(|m|m["content"].as_str().filter(|s|m["role"]=="user"&&s.starts_with("Skill create fixture"))).expect("skill proposal question");
            let calls=messages.iter().filter(|m|m["role"]=="tool").collect::<Vec<_>>();
            let emit=|id:&str,name:&str,args:Value|Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}));
            assert_eq!(body["tools"].as_array().unwrap().len(),3);
            assert!(!body.to_string().contains("OTHER_PROFILE_MEMORY"));
            if question.ends_with("full"){
                match calls.len(){
                    0=>return emit("creation-skill","skill_view",json!({"name":"review/advisory"})),
                    1=>return emit("creation-file","read_file",json!({"path":"fixture.rs"})),
                    2=>return emit("creation-write","skill_manage",json!({"action":"create","name":CREATE_NAME,"content":CREATE_DOCUMENT})),
                    3=>{},_=>panic!("unexpected proposal continuation")
                }
            }else if calls.is_empty(){
                let name=if question.ends_with("wrong-name"){"wrong-name"}else{CREATE_NAME};
                let action=if question.ends_with("patch"){"patch"}else{"create"};
                let document=if question.ends_with("unsafe"){CREATE_DOCUMENT.replace("Confirm evidence","postgres://fixture:syntheticSecret@localhost/example")}else{CREATE_DOCUMENT.into()};
                return emit("creation-write","skill_manage",json!({"action":action,"name":name,"content":document}));
            }
            let receipt:Value=serde_json::from_str(calls.last().unwrap()["content"].as_str().unwrap()).unwrap();
            assert_eq!(receipt,json!({"status":"saved","name":CREATE_NAME}));
            if question.ends_with("partial"){return Json(json!({"model":"wrong-model","choices":[]}));}
            if question.ends_with("repeat"){return emit("duplicate-create","skill_manage",json!({"action":"create","name":CREATE_NAME,"content":CREATE_DOCUMENT}));}
            if question.ends_with("cancel-after-write"){tokio::time::sleep(Duration::from_secs(2)).await;}
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Reusable method saved; tests not run."}}]}));
        }
        if messages.iter().any(|m|m["role"]=="user"&&m["content"]=="Reuse reviewed skill fixture"){
            assert_eq!(body["tools"].as_array().unwrap().len(),2);
            let calls=messages.iter().filter(|m|m["role"]=="tool").collect::<Vec<_>>();
            if calls.is_empty(){
                assert!(!body.to_string().contains(CREATE_BODY));
                return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"reuse-created","type":"function","function":{"name":"skill_view","arguments":json!({"name":CREATE_NAME}).to_string()}}]}}]}));
            }
            assert_eq!(calls.len(),1);
            let reviewed:Value=serde_json::from_str(calls[0]["content"].as_str().unwrap()).unwrap();
            assert_eq!(reviewed["content"],CREATE_BODY);
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Reused the separately reviewed method."}}]}));
        }
        if body["tools"].as_array().unwrap().len()==3{
            let question=messages.iter().find_map(|m|m["content"].as_str().filter(|s|m["role"]=="user"&&s.starts_with("Memory write fixture"))).unwrap();
            let calls=messages.iter().filter(|m|m["role"]=="tool").collect::<Vec<_>>();
            assert!(!body.to_string().contains(MEMORY_CONTEXT)&&!body.to_string().contains("OTHER_PROFILE_MEMORY"));
            let emit=|id:&str,name:&str,args:Value|Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}));
            let final_reply=|text:&str|Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":text}}]}));
            if question.ends_with("full"){
                assert!(body.to_string().contains(USER_CONTEXT));
                match calls.len(){
                    0=>return emit("memory-skill","skill_view",json!({"name":"review/advisory"})),
                    1=>return emit("memory-file","read_file",json!({"path":"fixture.rs"})),
                    2=>return emit("memory-write","memory",json!({"action":"add","target":"memory","content":WRITE_ENTRY})),
                    3=>{
                        let receipt:Value=serde_json::from_str(calls[2]["content"].as_str().unwrap()).unwrap();
                        assert_eq!(receipt,json!({"status":"saved","target":"memory"}));
                        return final_reply("Memory addition saved. Reviewed access; tests not run.");
                    },
                    _=>panic!("too many memory calls")
                }
            }
            if calls.is_empty(){
                let target=if question.ends_with("wrong-target"){"user"}else{"memory"};
                let entry=if question.ends_with("unsafe"){"postgres://fixture:syntheticSecret@localhost/example"}else{WRITE_ENTRY};
                let action=if question.ends_with("replace"){"replace"}else{"add"};
                return emit("memory-write","memory",json!({"action":action,"target":target,"content":entry}));
            }
            let receipt:Value=serde_json::from_str(calls[0]["content"].as_str().unwrap()).unwrap();
            assert_eq!(receipt,json!({"status":"saved","target":"memory"}));
            if question.ends_with("partial"){return Json(json!({"model":"wrong-model","choices":[]}));}
            if question.ends_with("cancel-after-write"){tokio::time::sleep(Duration::from_secs(2)).await;}
            return final_reply("Memory addition saved.");
        }
        if body["tools"].as_array().unwrap().len()==2{
            let question=messages.iter().find(|m|m["role"]=="user"&&m["content"].as_str().is_some_and(|s|s.starts_with("Scoped reviewer fixture"))).expect("scoped question");
            let question=question["content"].as_str().unwrap();
            let calls=messages.iter().filter(|m|m["role"]=="tool").collect::<Vec<_>>();
            let emit=|id:&str,name:&str,args:Value|Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}));
            assert!(!body.to_string().contains("UNSELECTED_PROFILE_FIXTURE"));
            assert!(!body.to_string().contains("UNSELECTED_PROJECT_FIXTURE"));
            if question.ends_with("with history"){assert_eq!(messages[1]["content"],"Earlier objective.");assert_eq!(messages[2]["content"],"Carry prior note.");}
            match calls.len(){
                0=>{
                    assert!(!body.to_string().contains("SCOPED_SKILL_BODY"));
                    if question.ends_with("traversal"){return emit("scoped-file","read_file",json!({"path":"../other.rs"}));}
                    if question.ends_with("unselected"){return emit("scoped-skill","skill_view",json!({"name":"review/other"}));}
                    if question.ends_with("extra"){return emit("scoped-file","read_file",json!({"path":"fixture.rs","offset":1}));}
                    return emit("scoped-skill","skill_view",json!({"name":"review/advisory"}));
                },
                1=>{
                    assert_eq!(calls[0]["tool_call_id"],"scoped-skill");
                    let result:Value=serde_json::from_str(calls[0]["content"].as_str().unwrap()).unwrap();
                    assert_eq!(result["content"],"# SCOPED_SKILL_BODY: review observed access.");
                    assert!(!body.to_string().contains("SCOPED_SOURCE_BODY"));
                    return emit("scoped-file","read_file",json!({"path":"fixture.rs"}));
                },
                2=>{
                    assert_eq!(calls[1]["tool_call_id"],"scoped-file");
                    let result:Value=serde_json::from_str(calls[1]["content"].as_str().unwrap()).unwrap();
                    assert_eq!(result["content"],"// SCOPED_SOURCE_BODY: synthetic owner guard");
                    return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Advisory: verify owner guard; tests not run."}}]}));
                },
                _=>panic!("unexpected scoped call count")
            }
        }
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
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
        if messages.get(3).is_some_and(|m|m["content"]=="Check project counts again?"){
            assert_eq!(messages[1]["content"],"How many ready projects?");
            assert_eq!(messages[2]["content"],"One ready project.");
            if messages.len()==4{
                return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"fresh-count","type":"function","function":{"name":"project_summary","arguments":"{}"}}]}}]}));
            }
            assert_eq!(messages.len(),6);
            assert_eq!(messages[5]["role"],"tool");
            assert_eq!(messages[5]["tool_call_id"],"fresh-count");
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Fresh reviewed count."}}]}));
        }
        if messages.last().is_some_and(|m|m["content"]=="Repeat the prior result?"){
            assert_eq!(messages.len(),4);
            assert_eq!(messages[1]["role"],"user");
            assert_eq!(messages[1]["content"],"How many ready projects?");
            assert_eq!(messages[2]["role"],"assistant");
            assert_eq!(messages[2]["content"],"One ready project.");
            assert_eq!(messages[3]["role"],"user");
            assert!(!body.to_string().contains("OTHER_PROFILE_HISTORY"));
            assert!(!body.to_string().contains("HIDDEN_SYSTEM_HISTORY"));
            assert!(!body.to_string().contains("call-one"));
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Previously: one ready project."}}]}));
        }
        if messages.len()==4&&messages[1]["content"]=="How many ready projects?"&&messages[2]["content"]=="One ready project."&&messages[3]["content"]=="How many ready projects?"{
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Same prior question, answered again."}}]}));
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
    #[derive(Clone,Copy)]
    enum HeldDelayMode{Aggregate,Scoped,Mutation,StallHeaders,StallBody}
    #[derive(Clone)]
    struct HeldDelayedModel{
        mode:HeldDelayMode,
        requests:Arc<Mutex<Vec<Value>>>,
        arrival:Arc<tokio::sync::Notify>,
        partial:Arc<tokio::sync::Notify>,
    }
    async fn held_delayed_model(AxumState(state):AxumState<HeldDelayedModel>,headers:HeaderMap,Json(body):Json<Value>)->axum::response::Response{
        use axum::response::IntoResponse;
        assert!(!headers.contains_key(axum::http::header::AUTHORIZATION));
        assert_eq!(body["model"],"fixture-model");assert_eq!(body["stream"],false);
        let tools=body["tools"].as_array().unwrap().iter().map(|s|s["function"]["name"].as_str().unwrap()).collect::<Vec<_>>();
        let scoped=matches!(state.mode,HeldDelayMode::Scoped);
        if matches!(state.mode,HeldDelayMode::Mutation){
            assert_eq!(tools.len(),3);assert!(tools.contains(&"skill_view")&&tools.contains(&"read_file")&&tools.contains(&"skill_manage"));
        }else if scoped{assert_eq!(tools.len(),2);assert!(tools.contains(&"skill_view")&&tools.contains(&"read_file"));}
        else{assert_eq!(tools,vec!["project_summary"]);}
        let index={let mut calls=state.requests.lock().unwrap();let n=calls.len();calls.push(body.clone());n};
        state.arrival.notify_one();
        if matches!(state.mode,HeldDelayMode::StallHeaders){
            tokio::time::sleep(Duration::from_secs(25)).await;
            return axum::http::StatusCode::BAD_GATEWAY.into_response();
        }
        if matches!(state.mode,HeldDelayMode::StallBody){
            use futures::StreamExt;
            let partial=state.partial.clone();
            let bytes=futures::stream::once(async move{
                Ok::<_,std::io::Error>(axum::body::Bytes::from_static(b"{\"model\":\"fixture-model\",\"choices\":["))
            }).chain(futures::stream::once(async move{
                // The server has already yielded its first incomplete chunk.
                partial.notify_one();
                futures::future::pending::<Result<axum::body::Bytes,std::io::Error>>().await
            }));
            return axum::http::Response::builder().header("content-type","application/json")
                .body(axum::body::Body::from_stream(bytes)).unwrap();
        }
        let messages=body["messages"].as_array().unwrap();
        let results=messages.iter().filter(|m|m["role"]=="tool").collect::<Vec<_>>();
        assert_eq!(results.len(),index);
        assert_eq!(messages[0]["role"],"system");
        assert_eq!(messages[1]["role"],"user");
        let q=if matches!(state.mode,HeldDelayMode::Mutation){"Slow mutation must remain standard"}else if scoped{"Slow scoped review fixture"}else{"How many ready projects?"};
        assert_eq!(messages[1]["content"],q);
        assert!(!body.to_string().contains("Earlier question.")&&!body.to_string().contains("UNSELECTED_PROJECT_FIXTURE"));
        let emit=|id:&str,name:&str,args:Value|Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]})).into_response();
        // A deliberate delayed *complete* response on every actual request.
        tokio::time::sleep(Duration::from_millis(6200)).await;
        if matches!(state.mode,HeldDelayMode::Mutation){
            assert_eq!(index,0);
            return emit("slow-unapproved-create","skill_manage",json!({"action":"create","name":CREATE_NAME,"content":CREATE_DOCUMENT}));
        }
        match (scoped,index){
            (false,0)=>emit("slow-count","project_summary",json!({})),
            (false,1)=>{
                let counts:Value=serde_json::from_str(results[0]["content"].as_str().unwrap()).unwrap();
                assert_eq!(counts["registered"],1);
                Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Slow aggregate completed."}}]})).into_response()
            },
            (true,0)=>emit("slow-skill","skill_view",json!({"name":"review/advisory"})),
            (true,1)=>{
                assert!(results[0]["content"].as_str().unwrap().contains("SCOPED_SKILL_BODY"));
                emit("slow-file","read_file",json!({"path":"fixture.rs"}))
            },
            (true,2)=>{
                assert!(results[1]["content"].as_str().unwrap().contains("SCOPED_SOURCE_BODY"));
                Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Slow scoped review completed."}}]})).into_response()
            },
            _=>panic!("unexpected delayed continuation"),
        }
    }
    struct HeldDelayFixture{
        fixture:Fixture,
        state:HeldDelayedModel,
        server:tokio::task::JoinHandle<()>,
    }
    impl HeldDelayFixture{
        async fn new(mode:HeldDelayMode)->Self{
            let mut f=Fixture::new().await;
            let state=HeldDelayedModel{mode,requests:Arc::new(Mutex::new(vec![])),arrival:Arc::new(tokio::sync::Notify::new()),partial:Arc::new(tokio::sync::Notify::new())};
            let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port=listener.local_addr().unwrap().port();
            let app=Router::new().route("/v1/chat/completions",post(held_delayed_model)).with_state(state.clone());
            let server=tokio::spawn(async move{axum::serve(listener,app).await.unwrap();});
            f.config.llm_providers.get_mut("fixture").unwrap().base_url=Some(format!("http://127.0.0.1:{port}/v1"));f.write_config();
            Self{fixture:f,state,server}
        }
        fn calls(&self)->usize{self.state.requests.lock().unwrap().len()}
        fn open_slow(&self)->NativeReviewedAgentHost{
            use nero_config::local_model_setup::{review_agent_timing,save,AgentTimingChoice,agent_timing_status};
            let home=&self.fixture.home;
            assert_eq!(agent_timing_status(home),Some(AgentTimingMode::Standard));
            let old:GatewayConfig=serde_yaml::from_slice(&std::fs::read(home.join("config.yaml")).unwrap()).unwrap();
            let old_host=NativeReviewedAgentHost::for_listener(home.clone(),&old).unwrap_or_else(|_|panic!("valid standard host"));
            assert_eq!(old_host.request_timing_mode(),Some(AgentTimingMode::Standard));
            let review=review_agent_timing(home,AgentTimingChoice::ReadOnlySlow).unwrap();
            assert!(review.still_current(home));assert_eq!(self.calls(),0);
            let saved=save(home,review).unwrap();assert!(saved.still_current(home));assert_eq!(self.calls(),0);
            assert!(old_host.request_timing_mode().is_none());assert!(NativeReviewedAgentHost::for_listener(home.clone(),&old).is_err());
            let loaded:GatewayConfig=serde_yaml::from_slice(&std::fs::read(home.join("config.yaml")).unwrap()).unwrap();
            let host=NativeReviewedAgentHost::for_listener(home.clone(),&loaded).unwrap_or_else(|_|panic!("reviewed fresh timing host"));
            assert_eq!(host.request_timing_mode(),Some(AgentTimingMode::ReadOnlySlow));host
        }
        fn claim_count(&self)->i64{
            let(conn,_)=open_existing_http_db(&self.fixture.home,false).unwrap();
            conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get(0)).unwrap()
        }
        fn rows(&self)->Vec<(i64,String,Option<String>,String)>{
            snapshot_http_session(&self.fixture.home,"owned").unwrap().messages.into_iter().map(|r|(r.id,r.role,r.content,r.created_at)).collect()
        }
    }
    impl Drop for HeldDelayFixture{fn drop(&mut self){self.server.abort();}}
    async fn held_delayed_finish(host:&NativeReviewedAgentHost,id:&str,limit:Duration)->ReviewedAgentStatus{
        let deadline=Instant::now()+limit;
        loop{
            match host.poll("owned",id).unwrap_or_else(|_|panic!("held delayed poll")){
                s@ReviewedAgentStatus::Saved{..}|s@ReviewedAgentStatus::Failed(_)=>return s,
                _=>{},
            }
            assert!(Instant::now()<deadline,"delayed worker did not join within test bound");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn active_reviewed_timing_aggregate_two_delayed_requests_real_approval_and_no_legacy_retry(){
        let f=HeldDelayFixture::new(HeldDelayMode::Aggregate).await;
        let home=&f.fixture.home;
        let snap=snapshot_http_session(home,"owned").unwrap();
        nero_agent::session_scope::append_http_agent_result(home,"owned",&snap,"Earlier question.",&[Message::user("Earlier question."),Message::assistant("Earlier answer.")],"fixture").unwrap();
        let before=f.rows();
        let standard=f.fixture.open();let id=f.fixture.begin(&standard);
        assert!(matches!(held_delayed_finish(&standard,&id,Duration::from_secs(10)).await,ReviewedAgentStatus::Failed(_)));
        assert_eq!(f.calls(),1);assert_eq!(f.rows(),before);assert_eq!(f.claim_count(),0);drop(standard);
        // Fresh private fixture: no retry, no reused prior endpoint counter.
        let f=HeldDelayFixture::new(HeldDelayMode::Aggregate).await;let home=&f.fixture.home;
        let snap=snapshot_http_session(home,"owned").unwrap();
        nero_agent::session_scope::append_http_agent_result(home,"owned",&snap,"Earlier question.",&[Message::user("Earlier question."),Message::assistant("Earlier answer.")],"fixture").unwrap();
        let before=f.rows();
        let mut foreign=f.fixture.config.clone();foreign.model=Some("fixture:wrong-model".into());
        assert!(NativeReviewedAgentHost::for_listener(home.clone(),&foreign).is_err());
        let host=f.open_slow();let issued=host.issue("owned").unwrap_or_else(|_|panic!("issue"));
        assert_eq!(f.calls(),0);
        let start=Instant::now();
        host.start("owned",&issued.id,"How many ready projects?".into()).unwrap_or_else(|_|panic!("start"));
        let deadline=Instant::now()+Duration::from_secs(12);
        let approval=loop{
            match host.poll("owned",&issued.id).unwrap_or_else(|_|panic!("poll")){
                ReviewedAgentStatus::Review(r)=>break r,
                ReviewedAgentStatus::Running=>{},
                _=>panic!("slow legitimate tool did not reach separate review"),
            }
            assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(start.elapsed()>Duration::from_secs(5));assert_eq!(f.calls(),1);assert_eq!(f.rows(),before);assert_eq!(f.claim_count(),1);
        assert!(!host.decide("other",&issued.id,&approval.id,ReviewDecision::Approve));
        let continued=Instant::now();
        assert!(host.decide("owned",&issued.id,&approval.id,ReviewDecision::Approve));
        assert!(matches!(held_delayed_finish(&host,&issued.id,Duration::from_secs(12)).await,ReviewedAgentStatus::Saved{..}));
        assert!(continued.elapsed()>Duration::from_secs(5));assert_eq!(f.calls(),2);assert_eq!(f.claim_count(),0);
        let after=f.rows();assert_eq!(&after[..before.len()],before.as_slice());
        let visible=after[before.len()..].iter().filter(|r|r.1=="user"||r.1=="assistant"&&r.2.as_deref().is_some_and(|s|!s.is_empty())).collect::<Vec<_>>();
        assert_eq!(visible.len(),2);assert_eq!(visible[0].2.as_deref(),Some("How many ready projects?"));assert_eq!(visible[1].2.as_deref(),Some("Slow aggregate completed."));
        assert!(host.start("owned",&issued.id,"duplicate".into()).is_err());assert_eq!(f.calls(),2);
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn active_reviewed_timing_scoped_read_only_each_delayed_tool_and_final_require_exact_reviews(){
        let f=HeldDelayFixture::new(HeldDelayMode::Scoped).await;prepare_scoped_fixture(&f.fixture);
        let host=f.open_slow();let intent=scoped_begin(&host,"Slow scoped review fixture",false);
        assert_eq!(f.calls(),0);assert!(host.decide_scoped("owned",&intent.id,ReviewDecision::Approve).is_ok());
        for (index,tool) in ["skill_view","read_file"].into_iter().enumerate(){
            let deadline=Instant::now()+Duration::from_secs(12);
            let review=loop{
                if let Some(r)=host.scoped_tool_review("owned",&intent.id){break r;}
                assert!(!matches!(host.poll("owned",&intent.id).unwrap_or_else(|_|panic!("poll")),ReviewedAgentStatus::Failed(_)));
                assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;
            };
            assert_eq!(review.tool,tool);assert_eq!(f.calls(),index+1);assert!(f.rows().is_empty());
            assert!(host.decide_scoped_tool("owned",&intent.id,&review.id,ReviewDecision::Approve));
        }
        assert!(matches!(held_delayed_finish(&host,&intent.id,Duration::from_secs(12)).await,ReviewedAgentStatus::Saved{..}));
        assert_eq!(f.calls(),3);assert_eq!(f.claim_count(),0);
        let rows=f.rows();assert_eq!(rows.last().unwrap().2.as_deref(),Some("Slow scoped review completed."));
        assert!(rows.iter().all(|r|r.2.as_deref().is_none_or(|s|!s.contains("SCOPED_SKILL_BODY")&&!s.contains("SCOPED_SOURCE_BODY"))));
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn active_reviewed_timing_never_extends_mutation_schema(){
        let f=HeldDelayFixture::new(HeldDelayMode::Mutation).await;prepare_scoped_fixture(&f.fixture);
        let host=f.open_slow();let intent=host.issue_scoped_with_skill_create("owned","project-k",vec!["review/advisory".into()],
            "Slow mutation must remain standard".into(),false,None,CREATE_NAME.into()).ok().expect("exact mutation scope");
        assert_eq!(f.calls(),0);
        assert!(host.decide_scoped_skill_create_scope("owned",&intent.id,ReviewDecision::Approve).is_ok());
        assert!(matches!(held_delayed_finish(&host,&intent.id,Duration::from_secs(10)).await,ReviewedAgentStatus::Failed(_)));
        assert_eq!(f.calls(),1);assert!(f.rows().is_empty());assert_eq!(f.claim_count(),0);
        assert!(!f.fixture.home.join("skills").join(CREATE_NAME).join("SKILL.md").exists());
        let receipt=host.take_scoped_skill_receipt("owned",&intent.id).unwrap().for_profile(&f.fixture.home).unwrap();
        assert!(receipt.publication==SkillTerminalPublication::NotPublished&&!receipt.chat_saved);
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn active_reviewed_timing_cancel_before_headers_and_incomplete_body_joins_promptly_without_save(){
        for mode in [HeldDelayMode::StallHeaders,HeldDelayMode::StallBody]{
            let f=HeldDelayFixture::new(mode).await;
            let host=f.open_slow();let id=f.fixture.begin(&host);
            tokio::time::timeout(Duration::from_secs(5),f.state.arrival.notified()).await.unwrap();
            if matches!(mode,HeldDelayMode::StallBody){
                tokio::time::timeout(Duration::from_secs(5),f.state.partial.notified()).await.unwrap();
            }
            let before=f.rows();assert_eq!(f.calls(),1);assert_eq!(f.claim_count(),1);
            let start=Instant::now();assert!(host.cancel("owned",&id));
            assert!(matches!(held_delayed_finish(&host,&id,Duration::from_secs(5)).await,ReviewedAgentStatus::Failed(_)));
            assert!(start.elapsed()<Duration::from_secs(5));
            assert_eq!(f.rows(),before);assert_eq!(f.claim_count(),0);assert_eq!(f.calls(),1);
            assert!(host.issue("owned").is_ok(),"joined claim releases for a new explicit intent");
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn active_reviewed_timing_fresh_listener_exact_loaded_config_and_stale_preference_refuse(){
        use nero_config::local_model_setup::{review_agent_timing,save,AgentTimingChoice};
        let f=HeldDelayFixture::new(HeldDelayMode::Aggregate).await;let home=&f.fixture.home;
        // Persist an actual explicit private home before reviewing timing;
        // real listener's trusted normalization must not break admission.
        let mut cfg=f.fixture.config.clone();cfg.home_dir=Some(home.to_string_lossy().into());
        nero_config::private_file::write_private_file(&home.join("config.yaml"),serde_yaml::to_string(&cfg).unwrap().as_bytes()).unwrap();
        enable_default(home);
        save(home,review_agent_timing(home,AgentTimingChoice::ReadOnlySlow).unwrap()).unwrap();
        let raw=std::fs::read(home.join("config.yaml")).unwrap();
        let loaded:GatewayConfig=serde_yaml::from_slice(&raw).unwrap();
        let state=crate::HttpServerState::build_for_listener(loaded.clone()).await.unwrap();
        let snap=snapshot_http_session(home,"owned").unwrap();
        {
            let mut slot=state.native_reviewed_agent.lock().unwrap();
            assert!(slot.as_mut().unwrap().conversation_default_composer("owned",&snap).is_some());
        }
        assert_eq!(f.calls(),0);
        let mut wrong=loaded.clone();wrong.max_turns=wrong.max_turns.saturating_add(1);
        assert!(NativeReviewedAgentHost::for_listener(home.clone(),&wrong).is_err());
        let mut wrong=loaded.clone();wrong.model=Some("fixture:wrong-model".into());
        assert!(NativeReviewedAgentHost::for_listener(home.clone(),&wrong).is_err());
        let host=NativeReviewedAgentHost::for_listener(home.clone(),&loaded).unwrap_or_else(|_|panic!("current timing"));
        assert_eq!(host.request_timing_mode(),Some(AgentTimingMode::ReadOnlySlow));
        let old=host.conversation_default_composer("owned",&snap).unwrap();
        // Exact same bytes on a different private inode invalidate existing
        // loaded host/ticket; a fresh explicit host may load persisted values.
        nero_config::private_file::write_private_file(&home.join("config.yaml"),&raw).unwrap();
        assert!(host.request_timing_mode().is_none());
        assert!(host.start_default_question("owned",&old.ticket,"Never dispatch stale ticket".into()).is_err());
        assert!(NativeReviewedAgentHost::for_listener(home.clone(),&loaded).is_ok());
        for alteration in ["unknown","route","null","malformed"]{
            let mut value:serde_yaml::Value=serde_yaml::from_slice(&raw).unwrap();
            match alteration{
                "unknown"=>value["synthetic_unknown_changed"]=true.into(),
                "route"=>value["model"]="fixture:wrong-model".into(),
                "null"=>value["native_reviewed_timing"]=serde_yaml::Value::Null,
                _=>value["native_reviewed_timing"]["choice"]="arbitrary-timeout".into(),
            }
            nero_config::private_file::write_private_file(&home.join("config.yaml"),serde_yaml::to_string(&value).unwrap().as_bytes()).unwrap();
            assert!(NativeReviewedAgentHost::open(home.clone()).is_err(),"stale {alteration} must not select standard");
        }
        // Copy a valid persisted config to another physical profile: fail.
        let foreign=Fixture::new().await;
        nero_config::private_file::write_private_file(&foreign.home.join("config.yaml"),&raw).unwrap();
        assert!(NativeReviewedAgentHost::open(foreign.home.clone()).is_err());
        assert_eq!(f.calls(),0);assert!(f.rows().is_empty());
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn active_reviewed_timing_changed_private_config_during_partial_response_never_commits(){
        let f=HeldDelayFixture::new(HeldDelayMode::StallBody).await;
        let host=f.open_slow();let id=f.fixture.begin(&host);
        tokio::time::timeout(Duration::from_secs(5),f.state.partial.notified()).await.unwrap();
        let raw=std::fs::read(f.fixture.home.join("config.yaml")).unwrap();
        nero_config::private_file::write_private_file(&f.fixture.home.join("config.yaml"),&raw).unwrap();
        assert!(host.request_timing_mode().is_none());
        // Ordinary polling observes stale physical scope and cancels the
        // exact worker; do not wait for the longer inference allowance.
        assert!(matches!(held_delayed_finish(&host,&id,Duration::from_secs(5)).await,ReviewedAgentStatus::Failed(_)));
        assert!(f.rows().is_empty());assert_eq!(f.calls(),1);assert_eq!(f.claim_count(),0);
    }
    fn enable_default(home:&Path){
        use nero_config::local_model_setup::{review_conversation_default,save,ConversationChoice};
        save(home,review_conversation_default(home,ConversationChoice::AgentDefault).unwrap()).unwrap();
    }
    fn prepare_normal_profile_sources(f:&Fixture){
        use nero_config::curated_memory::{CuratedMemory,Edit,Target};
        enable_default(&f.home);
        let private=|path:&Path,body:&str|nero_config::private_file::write_private_file(path,body.as_bytes()).unwrap();
        private(&f.home.join("SOUL.md"),"PROFILE IDENTITY FIXTURE");
        for dir in [f.home.join("skills"),f.home.join("skills/profile-guide")]{
            std::fs::create_dir(&dir).unwrap();std::fs::set_permissions(&dir,std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        private(&f.home.join("skills/profile-guide/SKILL.md"),"PROFILE SKILL BODY PRIVATE");
        CuratedMemory::new(f.home.clone()).edit(Target::Memory,Edit::Add("PROFILE MEMORY FIXTURE")).unwrap();
        CuratedMemory::new(f.home.clone()).edit(Target::User,Edit::Add("PROFILE USER FIXTURE")).unwrap();
    }
    fn prepare_normal_profile_policy(f:&Fixture){
        use nero_agent::host_reviewed_agent::{ProfileContextPolicyReview,ProfilePolicySaveOutcome};
        prepare_normal_profile_sources(f);
        let policy=ProfileContextPolicyReview::prepare_enable(f.home.clone()).unwrap();
        assert!(policy.prompt().unwrap().contains("PROFILE IDENTITY FIXTURE"));
        assert_eq!(policy.save(||true),ProfilePolicySaveOutcome::SavedCurrent);
        assert_eq!(f.calls(),0);
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn active_web_profile_policy_actual_settings_restart_main_send_and_exact_history(){
        use axum::{body::Body,extract::ConnectInfo,http::{Request,StatusCode}};
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        use nero_config::profile_context_policy::{profile_context_policy_status,ProfileContextPolicyStatus};
        async fn call_origin(app:&Router,method:&str,path:&str,form:&str,origin:&str)->(StatusCode,String){
            let req=Request::builder().method(method).uri(path).header("Host","127.0.0.1:8080")
                .header("Origin",origin).header("content-type","application/x-www-form-urlencoded")
                .extension(ConnectInfo("127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap()))
                .body(Body::from(form.to_owned())).unwrap();
            let response=app.clone().oneshot(req).await.unwrap();let status=response.status();
            (status,String::from_utf8(response.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
        async fn call(app:&Router,method:&str,path:&str,form:&str)->(StatusCode,String){
            call_origin(app,method,path,form,"http://127.0.0.1:8080").await
        }
        fn token(html:&str,field:&str)->String{
            html.split_once(&format!("name=\"{field}\" value=\"")).expect("exact typed owner token").1.split('"').next().unwrap().into()
        }
        async fn wait(app:&Router,marker:&str)->String{
            let deadline=Instant::now()+Duration::from_secs(10);
            loop{
                let(status,html)=call(app,"GET","/native/chat/owned","").await;
                if status==StatusCode::OK&&html.contains(marker){return html;}
                assert!(Instant::now()<deadline,"waiting for {marker}; HTTP {status}");
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }
        async fn listener(f:&Fixture)->Router{
            let loaded=serde_yaml::from_slice(&std::fs::read(f.home.join("config.yaml")).unwrap()).unwrap();
            crate::router(crate::HttpServerState::build_for_listener(loaded).await.unwrap())
        }
        fn no_profile(html:&str){assert!(!html.contains("PROFILE IDENTITY FIXTURE")&&!html.contains("PROFILE MEMORY FIXTURE")&&!html.contains("PROFILE USER FIXTURE")&&!html.contains("PROFILE SKILL BODY PRIVATE"));}
        let f=Fixture::new().await;prepare_normal_profile_sources(&f);
        let path=f.home.join("config.yaml");
        let mut loaded:GatewayConfig=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        loaded.home_dir=Some(f.home.to_string_lossy().into());
        nero_config::private_file::write_private_file(&path,serde_yaml::to_string(&loaded).unwrap().as_bytes()).unwrap();
        let mut app=listener(&f).await;
        let initial=wait(&app,"name=\"default_ticket\"").await;no_profile(&initial);
        assert!(initial.contains("This question only, no prior conversation history"));
        let old_default=token(&initial,"default_ticket");
        // Existing Settings destination: metadata only, explicit review
        // contains literal source values but not skill body or provider call.
        let(_,settings)=call(&app,"GET","/native/settings/model","").await;no_profile(&settings);
        let intent=token(&settings,"profile_context_intent");
        let review_form=format!("profile_context_intent={intent}&action=enable");
        let(status,wrong)=call_origin(&app,"POST","/native/settings/model/profile-context-review",&review_form,"http://127.0.0.1:9876").await;
        assert_eq!(status,StatusCode::FORBIDDEN);no_profile(&wrong);
        let(status,review)=call(&app,"POST","/native/settings/model/profile-context-review",&review_form).await;
        assert_eq!(status,StatusCode::OK);
        assert!(review.contains("PROFILE IDENTITY FIXTURE")&&review.contains("PROFILE MEMORY FIXTURE")&&review.contains("PROFILE USER FIXTURE")&&review.contains("profile-guide"));
        assert!(!review.contains("PROFILE SKILL BODY PRIVATE"));assert_eq!(f.calls(),0);
        let save_token=token(&review,"profile_context_save_token");
        let save_form=format!("profile_context_save_token={save_token}");
        assert_eq!(call(&app,"POST","/native/settings/model/save",&format!("model_save_token={save_token}")).await.0,StatusCode::CONFLICT);
        let _=call(&app,"GET","/native/chat/other","").await;
        assert_eq!(call(&app,"POST","/native/settings/model/profile-context-save",&save_form).await.0,StatusCode::CONFLICT);
        assert_eq!(profile_context_policy_status(&f.home),Some(ProfileContextPolicyStatus::Absent));
        let(_,settings)=call(&app,"GET","/native/settings/model","").await;
        let(_,review)=call(&app,"POST","/native/settings/model/profile-context-review",&format!("profile_context_intent={}&action=enable",token(&settings,"profile_context_intent"))).await;
        let save_form=format!("profile_context_save_token={}",token(&review,"profile_context_save_token"));
        assert_eq!(call_origin(&app,"POST","/native/settings/model/profile-context-save",&save_form,"http://127.0.0.1:9876").await.0,StatusCode::FORBIDDEN);
        let(status,saved)=call(&app,"POST","/native/settings/model/profile-context-save",&save_form).await;
        assert_eq!(status,StatusCode::OK);assert!(saved.contains("Agent context preference saved")&&saved.contains("Restart"));
        assert!(call(&app,"POST","/native/chat/owned/agent/default-send",&format!("default_ticket={old_default}&text=No+stale+send")).await.0.is_client_error());
        assert_eq!(f.calls(),0);assert_eq!(profile_context_policy_status(&f.home),Some(ProfileContextPolicyStatus::EnabledCheckSources));
        drop(app);app=listener(&f).await;
        for turn in 0..3{
            if turn==1{
                // Use existing history Settings and actual listener restart,
                // not an ambient or hidden change to conversation replay.
                let(_,settings)=call(&app,"GET","/native/settings/model","").await;
                let form=format!("history_intent={}&history_action=enable",token(&settings,"history_intent"));
                let(status,r)=call(&app,"POST","/native/settings/model/history-review",&form).await;assert_eq!(status,StatusCode::OK);
                let form=format!("model_save_token={}",token(&r,"model_save_token"));
                assert_eq!(call(&app,"POST","/native/settings/model/save",&form).await.0,StatusCode::OK);
                drop(app);app=listener(&f).await;
            }
            let page=wait(&app,"name=\"default_ticket\"").await;no_profile(&page);
            assert!(page.contains("Reviewed profile context enabled"));
            let question=if turn==0{"Normal profile fixture first tool".to_owned()}else{format!("Normal profile fixture turn {turn}")};
            let submit=|page:&str|format!("default_ticket={}&text={}",token(page,"default_ticket"),question.replace(' ',"+"));
            let before=f.calls();
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/default-send",&submit(&page)).await.0,StatusCode::SEE_OTHER);
            if turn==0{
                let r=wait(&app,"approve_project_counts").await;no_profile(&r);assert_eq!(f.calls(),before+1);
                let decision=format!("agent_id={}&review_id={}&decision=approve_project_counts",token(&r,"agent_id"),token(&r,"review_id"));
                assert_eq!(call(&app,"POST","/native/chat/owned/agent/decide",&decision).await.0,StatusCode::SEE_OTHER);
            }else{
                let r=wait(&app,"approve_profile_history").await;assert!(r.contains("PROFILE USER FIXTURE"));assert_eq!(f.calls(),before);
                let wrong=format!("agent_id={}&decision=approve_history",token(&r,"agent_id"));
                assert_eq!(call(&app,"POST","/native/chat/owned/agent/history-decision",&wrong).await.0,StatusCode::CONFLICT);
                if turn==1{
                    let deny=format!("agent_id={}&decision=deny_profile_history",token(&r,"agent_id"));
                    assert_eq!(call(&app,"POST","/native/chat/owned/agent/history-decision",&deny).await.0,StatusCode::SEE_OTHER);
                    assert_eq!(f.calls(),before);
                    let page=wait(&app,"name=\"default_ticket\"").await;no_profile(&page);
                    assert_eq!(call(&app,"POST","/native/chat/owned/agent/default-send",&submit(&page)).await.0,StatusCode::SEE_OTHER);
                }
                let r=wait(&app,"approve_profile_history").await;
                let approve=format!("agent_id={}&decision=approve_profile_history",token(&r,"agent_id"));
                assert_eq!(call_origin(&app,"POST","/native/chat/owned/agent/history-decision",&approve,"http://127.0.0.1:9876").await.0,StatusCode::FORBIDDEN);
                assert_eq!(call(&app,"POST","/native/chat/owned/agent/history-decision",&approve).await.0,StatusCode::SEE_OTHER);
            }
            let saved=wait(&app,"name=\"default_ticket\"").await;no_profile(&saved);
            assert!(saved.contains(&format!("Reviewed answer for {question}.")));
            assert_eq!(f.calls(),before+if turn==0{2}else{1});
            let rows=snapshot_http_session(&f.home,"owned").unwrap().messages;
            assert_eq!(rows.len(),4+turn*2);
            assert!(rows.iter().all(|r|!r.content.as_deref().unwrap_or_default().contains("PROFILE IDENTITY FIXTURE")));
            drop(app);app=listener(&f).await;
        }
        // Stale same-byte source replacement cannot fall back or send.
        let page=wait(&app,"name=\"default_ticket\"").await;
        nero_config::private_file::write_private_file(&f.home.join("SOUL.md"),b"PROFILE IDENTITY FIXTURE").unwrap();
        assert_eq!(call(&app,"POST","/native/chat/owned/agent/default-send",&format!("default_ticket={}&text=Normal+profile+fixture+stale",token(&page,"default_ticket"))).await.0,StatusCode::CONFLICT);
        assert_eq!(f.calls(),4);
        let(_,settings)=call(&app,"GET","/native/settings/model","").await;no_profile(&settings);
        let(status,clear)=call(&app,"POST","/native/settings/model/profile-context-review",&format!("profile_context_intent={}&action=clear",token(&settings,"profile_context_intent"))).await;
        assert_eq!(status,StatusCode::OK);no_profile(&clear);
        assert_eq!(call(&app,"POST","/native/settings/model/profile-context-save",&format!("profile_context_save_token={}",token(&clear,"profile_context_save_token"))).await.0,StatusCode::OK);
        drop(app);app=listener(&f).await;
        let page=wait(&app,"name=\"default_ticket\"").await;no_profile(&page);
        assert!(!page.contains("Reviewed profile context enabled"));assert_eq!(profile_context_policy_status(&f.home),Some(ProfileContextPolicyStatus::Absent));
        assert_eq!(f.calls(),4);
    }
    #[test]
    fn held_native_profile_skill_transport_rejects_mixed_schema_and_unknown_call_shape(){
        let names=vec!["profile-guide".to_owned()];
        let response=|function:Value|json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,
            "tool_calls":[{"id":"fixture-call","type":"function","function":function}]}}]}).to_string();
        let valid=response(json!({"name":"skill_view","arguments":"{\"name\":\"profile-guide\"}"}));
        assert!(parse_response_held_modes(valid.as_bytes(),"fixture-model",false,false,None,None,None,Some(&names)).is_ok());
        assert!(parse_response_held_modes(valid.as_bytes(),"fixture-model",true,false,None,None,None,Some(&names)).is_err());
        assert!(parse_response_scoped_mode(valid.as_bytes(),"fixture-model",false,false,None,None,None).is_err());
        for function in [
            json!({"name":"skill_view","arguments":"{\"name\":\"other-guide\"}"}),
            json!({"name":"skill_view","arguments":"{\"name\":\"profile-guide\",\"name\":\"profile-guide\"}"}),
            json!({"name":"skill_view","arguments":"{\"name\":\"profile-guide\",\"file_path\":\"other\"}"}),
            json!({"name":"skill_view","arguments":"{\"name\":\"profile-guide\"}","unrecognized":"value"}),
            json!({"name":"read_file","arguments":"{\"path\":\"SKILL.md\"}"}),
            json!({"name":"project_summary","arguments":"{\"x\":1}"}),
        ]{
            assert!(parse_response_held_modes(response(function).as_bytes(),"fixture-model",false,false,None,None,None,Some(&names)).is_err());
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_native_profile_skill_v2_actual_loopback_exact_broker_and_timed_claim(){
        use nero_agent::host_reviewed_agent::{ProfileContextPolicyReview,ProfilePolicySaveOutcome};
        for mode in ["approve","history","aggregate","no-tool","deny","cancel","stale","foreign","duplicate","other-tool","second-call"]{
            let f=Fixture::new().await;prepare_normal_profile_sources(&f);
            let skill=f.home.join("skills/profile-guide/SKILL.md");
            let literal=format!("---\nname: profile-guide\nversion: v1\n---\n{PROFILE_V2_BODY}");
            nero_config::private_file::write_private_file(&skill,literal.as_bytes()).unwrap();
            assert_eq!(ProfileContextPolicyReview::prepare_enable_candidate_skill_view(f.home.clone()).unwrap().save(||true),ProfilePolicySaveOutcome::SavedCurrent);
            if mode=="history"{
                let prior=snapshot_http_session(&f.home,"owned").unwrap();
                nero_agent::session_scope::append_http_turn(&f.home,"owned",&prior.identity,&prior.revision,"Previous synthetic question","Previous synthetic answer",None).unwrap();
                use nero_config::local_model_setup::{review_history_mode,save};
                save(&f.home,review_history_mode(&f.home,true).unwrap()).unwrap();
            }
            let before=snapshot_http_session(&f.home,"owned").unwrap();
            let host=f.open();
            assert!(host.held_profile_default_composer("owned",&before).is_none());
            assert!(host.conversation_default_composer("owned",&before).is_none());
            let composer=host.held_profile_skill_default_composer("owned",&before).unwrap();
            assert!(host.held_profile_skill_default_composer_current("owned",&composer.ticket,&before));
            assert!(host.submit_held_profile_default("owned",&composer.ticket,"Wrong v1 mode".into()).is_err());
            assert!(host.held_profile_skill_default_composer_current("owned",&composer.ticket,&before));
            assert_eq!(f.calls(),0);
            let question=format!("Profile skill v2 fixture {mode}");
            // A five-second model-request budget is NOT a five-second
            // end-to-end review budget: source checks, exact claim acquisition
            // and the approval preparation execute outside model IO. Use the
            // existing immutable whole-turn bound, conservatively starting
            // before submit/history approval. Never extend a production TTL.
            let observation_started=Instant::now();
            let observation_deadline=observation_started+WORKER_TTL;
            let submission=host.submit_held_profile_skill_default("owned",&composer.ticket,question.clone()).unwrap_or_else(|_|panic!("v2 submission failed: {mode}"));
            let id=match submission{
                HeldProfileDefaultSubmission::Started(i)=>{assert_ne!(mode,"history");i.id},
                HeldProfileDefaultSubmission::HistoryReview(r)=>{
                    assert_eq!(mode,"history");assert_eq!(r.history.len(),2);
                    assert!(!r.prompt.contains(PROFILE_V2_BODY));assert_eq!(f.calls(),0);
                    assert!(!host.held_profile_history_current("owned",&r.id,Some(&before)));
                    assert!(host.decide_held_profile_history("owned",&r.id,ReviewDecision::Approve).is_err());
                    assert!(host.held_profile_skill_history_current("owned",&r.id,Some(&before)));
                    host.decide_held_profile_skill_history("owned",&r.id,ReviewDecision::Approve).unwrap_or_else(|_|panic!("held v2 history approval unavailable"));r.id
                },
            };
            assert!(host.submit_held_profile_skill_default("owned",&composer.ticket,question.clone()).is_err());
            if !["no-tool","foreign","duplicate","other-tool"].contains(&mode){
                // Stage 1: synchronize on the real synthetic HTTP arrival.
                // No expensive native approval projections before the model
                // has even received the request. Observe only thread state
                // to surface a genuine early terminal failure immediately.
                let worker_finished=||{
                    let state=host.state.lock().unwrap();
                    let active=state.active.as_ref().expect("expected active held v2 worker");
                    assert_eq!(active.id,id);
                    active.result.is_some()||active.worker.as_ref().is_some_and(|w|w.is_finished())
                };
                while f.calls()==0 {
                    if worker_finished(){
                        let _=host.poll("owned",&id).unwrap_or_else(|_|panic!("held v2 early terminal poll unavailable"));
                        panic!("held v2 worker ended before fixture request: {mode}");
                    }
                    assert!(Instant::now()<observation_deadline,"held v2 fixture request not observed: {mode}");
                    let _=tokio::time::timeout(Duration::from_millis(100),f.mock.received.notified()).await;
                }
                assert_eq!(f.calls(),1);
                // Stage 2: still exercise the actual public literal/aggregate
                // review, with all its source guards. Do not run generic poll
                // as a second expensive source validation on each literal
                // attempt; only use terminal poll once the worker has ended.
                loop{
                    if mode=="aggregate"{
                        if let ReviewedAgentStatus::Review(r)=host.poll("owned",&id).unwrap_or_else(|_|panic!("held v2 aggregate poll unavailable")){
                            assert!(host.held_profile_skill_review("owned",&id,&before).is_none());
                            assert_eq!(f.calls(),1);
                            assert!(host.decide("owned",&id,&r.id,ReviewDecision::Approve));break;
                        }
                    }else if let Some(r)=host.held_profile_skill_review("owned",&id,&before){
                        assert_eq!(r.body,PROFILE_V2_BODY);assert_eq!(r.name,"profile-guide");assert_eq!(f.calls(),1);
                        assert!(host.scoped_tool_review("owned",&id).is_none());
                        assert!(!host.decide_scoped_tool("owned",&id,&r.id,ReviewDecision::Approve));
                        assert!(!host.decide("owned",&id,&r.id,ReviewDecision::Approve));
                        assert!(!host.decide_held_profile_skill("other",&id,&r.id,&before,ReviewDecision::Approve));
                        assert!(host.held_profile_skill_review_current("owned",&id,&r.id,&before));
                        // Real competing timed-claim native host cannot
                        // dispatch another request for this exact session.
                        let concurrent=f.open();let second=concurrent.held_profile_skill_default_composer("owned",&before);
                        if let Some(second)=second{
                            match concurrent.submit_held_profile_skill_default("owned",&second.ticket,question.clone()){
                                Err(_)=>(),
                                Ok(HeldProfileDefaultSubmission::HistoryReview(r))=>assert!(concurrent.decide_held_profile_skill_history("owned",&r.id,ReviewDecision::Approve).is_err()),
                                Ok(HeldProfileDefaultSubmission::Started(_))=>panic!("competing claim started"),
                            }
                        }
                        assert_eq!(f.calls(),1);drop(concurrent);
                        match mode{
                            "deny"=>assert!(host.decide_held_profile_skill("owned",&id,&r.id,&before,ReviewDecision::Deny)),
                            "cancel"=>assert!(host.cancel("owned",&id)),
                            "stale"=>{
                                nero_config::private_file::write_private_file(&skill,literal.as_bytes()).unwrap();
                                assert!(!host.held_profile_skill_review_current("owned",&id,&r.id,&before));
                                assert!(!host.decide_held_profile_skill("owned",&id,&r.id,&before,ReviewDecision::Approve));
                            },
                            _=>assert!(host.decide_held_profile_skill("owned",&id,&r.id,&before,ReviewDecision::Approve)),
                        }
                        assert!(!host.decide_held_profile_skill("owned",&id,&r.id,&before,ReviewDecision::Approve));break;
                    }
                    if worker_finished(){
                        let status=host.poll("owned",&id).unwrap_or_else(|_|panic!("held v2 review poll unavailable"));
                        let terminal=match status{ReviewedAgentStatus::Failed(_)=>"failed",ReviewedAgentStatus::Saved{..}=>"saved-without-review",_=>"unexpected"};
                        panic!("held v2 terminal before required review: {mode}, {terminal}, fixture requests={}",f.calls());
                    }
                    assert!(Instant::now()<observation_deadline,
                        "held v2 review not observed within whole-turn bound: {mode}, fixture requests={}, elapsed_ms={}",f.calls(),observation_started.elapsed().as_millis());
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            let status=finish(&host,&id).await;
            let saved=["approve","history","aggregate","no-tool"].contains(&mode);
            assert_eq!(matches!(status,ReviewedAgentStatus::Saved{..}),saved,"held v2 outcome {mode}");
            let after=snapshot_http_session(&f.home,"owned").unwrap();
            assert_eq!(after.messages.len(),before.messages.len()+if saved{if mode=="no-tool"{2}else{4}}else{0});
            assert!(before.messages.iter().zip(&after.messages).all(|(a,b)|a.id==b.id&&a.content==b.content&&a.created_at==b.created_at));
            assert!(after.messages.iter().all(|m|!m.content.as_deref().unwrap_or_default().contains(PROFILE_V2_BODY)
                &&!m.content.as_deref().unwrap_or_default().contains("PROFILE IDENTITY FIXTURE")));
            if saved{assert!(host.saved_matches("owned",&id,&after));assert_eq!(after.messages.last().unwrap().content.as_deref(),Some(format!("Reviewed answer for {question}.").as_str()));}
            assert_eq!(f.calls(),if ["approve","history","aggregate","second-call"].contains(&mode){2}else{1});
            let(conn,_)=open_existing_http_db(&f.home,false).unwrap();
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get::<_,i64>(0)).unwrap(),0);
            assert!(snapshot_http_session(&f.home,"other").unwrap().messages.is_empty());
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_native_profile_v2_never_mints_existing_default_ticket(){
        use nero_agent::host_reviewed_agent::{ProfileContextPolicyReview,ProfilePolicySaveOutcome};
        let f=Fixture::new().await;prepare_normal_profile_policy(&f);
        let before=snapshot_http_session(&f.home,"owned").unwrap();
        let host=f.open();
        let v1=host.held_profile_default_composer("owned",&before).expect("v1 exact default");
        assert_eq!(ProfileContextPolicyReview::prepare_enable_candidate_skill_view(f.home.clone()).unwrap().save(||true),ProfilePolicySaveOutcome::SavedCurrent);
        assert!(!host.held_profile_default_composer_current("owned",&v1.ticket,&before));
        assert!(host.submit_held_profile_default("owned",&v1.ticket,"No stale v1 send".into()).is_err());drop(host);
        let host=f.open();assert!(host.held_profile_default_composer("owned",&before).is_none());
        assert!(host.conversation_default_composer("owned",&before).is_none());
        assert_eq!(f.calls(),0);drop(host);
        assert_eq!(ProfileContextPolicyReview::prepare_enable_aggregate_only(f.home.clone()).unwrap().save(||true),ProfilePolicySaveOutcome::SavedCurrent);
        let host=f.open();assert!(host.held_profile_default_composer("owned",&before).is_some());
        assert_eq!(f.calls(),0);
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_native_profile_default_real_loopback_repeated_policy_history_and_exact_tool(){
        let f=Fixture::new().await;prepare_normal_profile_policy(&f);
        for turn in 0..3{
            if turn==1{
                // History remains an explicit, separate preference plus
                // per-turn review. Source policy survives unrelated config
                // history metadata write, with a freshly loaded host.
                use nero_config::local_model_setup::{review_history_mode,save};
                save(&f.home,review_history_mode(&f.home,true).unwrap()).unwrap();
            }
            let host=f.open();let before=snapshot_http_session(&f.home,"owned").unwrap();let calls=f.calls();
            assert!(host.conversation_default_composer("owned",&before).is_none()); // old path must refuse
            let display=host.held_profile_default_composer("owned",&before).unwrap();
            assert_eq!(display.review_history,turn>0);
            assert!(host.held_profile_default_composer_current("owned",&display.ticket,&before));
            assert_eq!(f.calls(),calls);
            let question=if turn==0{"Normal profile fixture first tool".to_owned()}else{format!("Normal profile fixture turn {turn}")};
            assert!(host.submit_held_profile_default("other",&display.ticket,question.clone()).is_err());
            let submitted=host.submit_held_profile_default("owned",&display.ticket,question.clone()).unwrap_or_else(|_|panic!("held profile submission refused"));
            let id=match submitted{
                HeldProfileDefaultSubmission::Started(i)=>{assert_eq!(turn,0);i.id},
                HeldProfileDefaultSubmission::HistoryReview(r)=>{
                    assert!(turn>0);assert_eq!(r.history.len(),turn*2);
                    assert!(r.prompt.contains("PROFILE USER FIXTURE"));assert_eq!(r.question,question);
                    assert_eq!(f.calls(),calls);
                    assert!(host.held_profile_history_current("owned",&r.id,Some(&before)));
                    assert!(host.decide_history("owned",&r.id,ReviewDecision::Approve).is_err());
                    assert!(host.held_profile_history_current("owned",&r.id,Some(&before)));
                    assert!(host.decide_held_profile_history("other",&r.id,ReviewDecision::Approve).is_err());
                    assert!(host.decide_held_profile_history("owned",&r.id,ReviewDecision::Approve).is_ok());
                    r.id
                }
            };
            assert!(host.submit_held_profile_default("owned",&display.ticket,question.clone()).is_err());
            if turn==0{
                let r=review(&host,&id).await;assert_eq!(f.calls(),1);
                assert!(!host.decide("other",&id,&r.id,ReviewDecision::Approve));
                assert!(host.decide("owned",&id,&r.id,ReviewDecision::Approve));
            }
            assert!(matches!(finish(&host,&id).await,ReviewedAgentStatus::Saved{..}));
            let after=snapshot_http_session(&f.home,"owned").unwrap();
            assert!(host.saved_matches("owned",&id,&after));assert_eq!(f.calls(),calls+if turn==0{2}else{1});
            assert_eq!(after.messages.len(),4+turn*2);
            assert_eq!(after.messages[before.messages.len()].content.as_deref(),Some(question.as_str()));
            assert_eq!(after.messages.last().unwrap().content.as_deref(),Some(format!("Reviewed answer for {question}.").as_str()));
            assert!(after.messages.iter().all(|r|!r.content.as_deref().unwrap_or_default().contains("PROFILE IDENTITY FIXTURE")));
            assert!(before.messages.iter().zip(&after.messages).all(|(a,b)|a.id==b.id&&a.content==b.content&&a.created_at==b.created_at));
            let req=f.mock.requests.lock().unwrap();let wire=req[calls]["messages"].as_array().unwrap();
            assert_eq!(wire.len(),3+2*turn);
            if turn>0{assert_eq!(wire[2]["content"],"Normal profile fixture first tool");}
            assert_eq!(wire.last().unwrap()["content"],question);
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_native_profile_default_stale_denied_cancelled_and_wrong_kind_no_partial(){
        for mode in 0..7{
            let f=Fixture::new().await;prepare_normal_profile_policy(&f);
            if mode==1||mode==2{
                use nero_config::local_model_setup::{review_history_mode,save};
                // Seed a complete pair so the exact history consent is real.
                let before=snapshot_http_session(&f.home,"owned").unwrap();
                nero_agent::session_scope::append_http_turn(&f.home,"owned",&before.identity,&before.revision,"Prior fixture question","Prior fixture answer",None).unwrap();
                save(&f.home,review_history_mode(&f.home,true).unwrap()).unwrap();
            }
            let host=f.open();let before=snapshot_http_session(&f.home,"owned").unwrap();
            let display=host.held_profile_default_composer("owned",&before).unwrap();
            let path=f.home.join("SOUL.md");
            let change=||nero_config::private_file::write_private_file(&path,b"PROFILE IDENTITY FIXTURE").unwrap(); // same-byte inode replacement
            if mode==6{
                // A new explicit Clear tombstone changes the exact
                // remembered-context generation even while logically absent.
                nero_agent::session_scope::context_preference::PreferenceReview::prepare_clear(&f.home,"owned",&before).unwrap().approve().unwrap();
                assert!(!host.held_profile_default_composer_current("owned",&display.ticket,&before));
                assert!(host.submit_held_profile_default("owned",&display.ticket,"Normal profile fixture tool".into()).is_err());
            }else if mode==0{change();assert!(host.submit_held_profile_default("owned",&display.ticket,"Normal profile fixture tool".into()).is_err());}
            else{
                let submission=host.submit_held_profile_default("owned",&display.ticket,"Normal profile fixture tool".into()).unwrap_or_else(|_|panic!("held profile submission refused"));
                match submission{
                    HeldProfileDefaultSubmission::HistoryReview(r)=>{
                        assert!(mode==1||mode==2);assert!(host.start("owned",&r.id,"Wrong generic start".into()).is_err());
                        assert!(host.held_profile_history_current("owned",&r.id,None));assert_eq!(f.calls(),0);
                        if mode==2{change();assert!(!host.held_profile_history_current("owned",&r.id,None));
                            assert!(host.decide_held_profile_history("owned",&r.id,ReviewDecision::Approve).is_err());}
                        else{assert!(host.decide_held_profile_history("owned",&r.id,ReviewDecision::Deny).is_ok());}
                    },
                    HeldProfileDefaultSubmission::Started(i)=>{
                        let r=review(&host,&i.id).await;assert_eq!(f.calls(),1);
                        match mode{
                            3=>{change();assert!(!host.decide("owned",&i.id,&r.id,ReviewDecision::Approve));},
                            4=>assert!(host.decide("owned",&i.id,&r.id,ReviewDecision::Deny)),
                            5=>assert!(host.cancel("owned",&i.id)),
                            _=>panic!("wrong profile fixture mode")
                        }
                        assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Failed(_)));
                    }
                }
            }
            assert_eq!(snapshot_http_session(&f.home,"owned").unwrap().revision,before.revision);
            assert_eq!(f.calls(),if mode<=2||mode==6{0}else{1});
            // No retained active claim after rejection/terminal join.
            let (conn,_)=open_existing_http_db(&f.home,false).ok().unwrap();
            let count:i64=conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='nero_native_turn_claims'",[],|r|r.get(0)).unwrap();
            if count>0{assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get::<_,i64>(0)).unwrap(),0);}
        }
    }
    #[tokio::test]
    async fn held_profile_policy_present_null_and_malformed_never_legacy_text_or_default_fallback(){
        use nero_config::local_model_setup::{review_conversation_default,save,ConversationChoice,ConversationMode};
        use crate::native_reviewed_agent_web::{conversation_mode,text_mode_allowed,default_composer};
        for mode in 0..4{
            let f=Fixture::new().await;let path=f.home.join("config.yaml");
            let mut cfg=f.config.clone();cfg.home_dir=Some(f.home.to_string_lossy().into());cfg.native_reviewed_agent=mode!=0;
            nero_config::private_file::write_private_file(&path,serde_yaml::to_string(&cfg).unwrap().as_bytes()).unwrap();
            if mode>=2{
                let choice=if mode==2{ConversationChoice::AgentDefault}else{ConversationChoice::ChatOnly};
                save(&f.home,review_conversation_default(&f.home,choice).unwrap()).unwrap();
            }
            let raw=std::fs::read(&path).unwrap();
            let loaded=serde_yaml::from_slice(&raw).unwrap();
            let state=crate::HttpServerState::build_for_listener(loaded).await.unwrap();
            let snap=snapshot_http_session(&f.home,"owned").unwrap();
            assert_eq!(text_mode_allowed(&state),mode!=2);
            assert_eq!(default_composer(&state,"owned",&snap).is_some(),mode==2);
            drop(state);
            for malformed in [serde_yaml::Value::Null,serde_yaml::Value::String("invalid".into())]{
                let mut value:serde_yaml::Value=serde_yaml::from_slice(&raw).unwrap();
                value.as_mapping_mut().unwrap().insert(serde_yaml::Value::String("native_reviewed_profile_context".into()),malformed);
                nero_config::private_file::write_private_file(&path,serde_yaml::to_string(&value).unwrap().as_bytes()).unwrap();
                let loaded=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                let state=crate::HttpServerState::build_for_listener(loaded).await.unwrap();
                assert!(!text_mode_allowed(&state));assert!(default_composer(&state,"owned",&snap).is_none());
                assert_eq!(conversation_mode(&state),if mode==2{ConversationMode::AgentDefault}else{ConversationMode::ReviewRequired});
                assert_eq!(f.calls(),0);assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());assert!(snapshot_http_session(&f.home,"other").unwrap().messages.is_empty());
                if mode==2{
                    // Never silently revoke a retained policy via ChatOnly.
                    assert!(review_conversation_default(&f.home,ConversationChoice::ChatOnly).is_err());
                }
            }
            if mode==2{
                use nero_config::profile_context_policy::{ProfileContextStorageReview,PolicySaveOutcome};
                assert_eq!(ProfileContextStorageReview::clear(&f.home).unwrap().save(||true),PolicySaveOutcome::Saved);
                save(&f.home,review_conversation_default(&f.home,ConversationChoice::ChatOnly).unwrap()).unwrap();
                let state=crate::HttpServerState::build_for_listener(serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap()).await.unwrap();
                assert_eq!(conversation_mode(&state),ConversationMode::ChatOnly);assert!(text_mode_allowed(&state));assert_eq!(f.calls(),0);
            }
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn default_composer_metadata_only_then_one_explicit_question_only_agent_dispatch(){
        let f=Fixture::new().await;
        enable_default(&f.home);
        let host=f.open();
        let initial=snapshot_http_session(&f.home,"owned").unwrap();
        nero_agent::session_scope::append_http_agent_result(&f.home,"owned",&initial,"Earlier private question",
            &[Message::user("Earlier private question"),Message::assistant("Earlier private answer")],"fixture").unwrap();
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let display=host.default_composer("owned",&snapshot).unwrap();
        assert_eq!(display.model,"fixture-model");
        assert_eq!(host.default_composer("owned",&snapshot).unwrap().ticket,display.ticket);
        assert!(host.default_composer_current("owned",&display.ticket,&snapshot));
        {
            let state=host.state.lock().unwrap();
            assert!(state.intent.is_none()&&state.active.is_none());
        }
        let conn=rusqlite::Connection::open(f.home.join("sessions.db")).unwrap();
        let table=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",[],|r|r.get::<_,bool>(0)).unwrap();
        if table{assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get::<_,i64>(0)).unwrap(),0);}
        drop(conn);
        assert_eq!(f.calls(),0);
        assert!(host.start_default_question("other",&display.ticket,DIFF_QUESTIONS[0].into()).is_err());
        assert!(host.start_default_question("owned","wrong-ticket",DIFF_QUESTIONS[0].into()).is_err());
        assert!(host.default_composer_current("owned",&display.ticket,&snapshot));
        let issued=host.start_default_question("owned",&display.ticket,DIFF_QUESTIONS[0].into()).ok().expect("synthetic valid reviewed host request");
        assert_ne!(issued.id,display.ticket);
        assert!(host.start_default_question("owned",&display.ticket,DIFF_QUESTIONS[0].into()).is_err());
        assert!(matches!(finish(&host,&issued.id).await,ReviewedAgentStatus::Saved{message_count} if message_count==snapshot.messages.len()+2));
        assert_eq!(f.calls(),1);
        let requests=f.mock.requests.lock().unwrap();
        assert_eq!(requests[0]["messages"].as_array().unwrap().len(),2);
        assert_eq!(requests[0]["messages"][1]["content"],DIFF_QUESTIONS[0]);
        assert!(!requests[0].to_string().contains("Earlier private"));
        drop(requests);
        let saved=snapshot_http_session(&f.home,"owned").unwrap();
        assert_eq!(saved.messages.len(),snapshot.messages.len()+2);
        assert_eq!(saved.messages[..snapshot.messages.len()].iter().map(|m|m.id).collect::<Vec<_>>(),snapshot.messages.iter().map(|m|m.id).collect::<Vec<_>>());
        assert_eq!(saved.messages.last().unwrap().content.as_deref(),Some(DIFF_ANSWERS[0]));
        let next=host.default_composer("owned",&saved).unwrap();assert_ne!(next.ticket,display.ticket);
        assert_eq!(f.calls(),1);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn default_composer_refuses_unreviewed_modes_stale_sessions_and_foreign_hosts(){
        use nero_config::local_model_setup::{review_conversation_default,save,review_history_mode,ConversationChoice};
        use nero_agent::session_scope::{rename_http_session,delete_http_session};
        let f=Fixture::new().await;
        let before=snapshot_http_session(&f.home,"owned").unwrap();
        let legacy=f.open();
        assert!(legacy.default_composer("owned",&before).is_none());
        assert!(legacy.start_default_question("owned","invented",DIFF_QUESTIONS[0].into()).is_err());
        drop(legacy);
        enable_default(&f.home);
        assert!(NativeReviewedAgentHost::for_listener(f.home.clone(),&f.config).is_err(),"old listener must restart");
        let host=f.open();
        let display=host.default_composer("owned",&before).unwrap();
        let foreign=f.prepare_memory();
        enable_default(&foreign);
        let foreign_host=NativeReviewedAgentHost::open(foreign.clone()).ok().expect("synthetic valid reviewed host request");
        let foreign_snapshot=snapshot_http_session(&foreign,"owned").unwrap();
        assert!(foreign_host.default_composer("owned",&before).is_none());
        let foreign_ticket=foreign_host.default_composer("owned",&foreign_snapshot).unwrap();
        assert!(foreign_host.start_default_question("owned",&display.ticket,DIFF_QUESTIONS[0].into()).is_err());
        assert!(host.start_default_question("owned",&foreign_ticket.ticket,DIFF_QUESTIONS[0].into()).is_err());
        assert_eq!(f.calls(),0);
        rename_http_session(&f.home,"owned","Changed title").unwrap();
        assert!(!host.default_composer_current("owned",&display.ticket,&before));
        assert!(host.start_default_question("owned",&display.ticket,DIFF_QUESTIONS[0].into()).is_err());
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let display=host.default_composer("owned",&snapshot).unwrap();
        delete_http_session(&f.home,"owned").unwrap();
        create_http_session(&f.home,"owned","Replacement conversation",None).unwrap();
        assert!(host.start_default_question("owned",&display.ticket,DIFF_QUESTIONS[0].into()).is_err());
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let display=host.default_composer("owned",&snapshot).unwrap();
        host.state.lock().unwrap().default_composer.as_mut().unwrap().expires=Instant::now();
        assert!(host.start_default_question("owned",&display.ticket,DIFF_QUESTIONS[0].into()).is_err());
        let display=host.default_composer("owned",&snapshot).unwrap();
        host.leave_view();
        assert!(host.start_default_question("owned",&display.ticket,DIFF_QUESTIONS[0].into()).is_err());
        let display=host.default_composer("owned",&snapshot).unwrap();
        save(&f.home,review_history_mode(&f.home,true).unwrap()).unwrap();
        assert!(host.start_default_question("owned",&display.ticket,DIFF_QUESTIONS[0].into()).is_err());
        let history_host=f.open();assert!(history_host.default_composer("owned",&snapshot).is_none(),"history mode must not silently dispatch question only");
        save(&f.home,review_conversation_default(&f.home,ConversationChoice::ChatOnly).unwrap()).unwrap();
        assert!(NativeReviewedAgentHost::open(f.home.clone()).is_err(),"ChatOnly never opens reviewed agent host");
        assert_eq!(f.calls(),0);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn default_composer_listener_rejects_stale_history_preference_before_host_load(){
        use nero_config::local_model_setup::{review_history_mode,save};
        let f=Fixture::new().await;enable_default(&f.home);
        save(&f.home,review_history_mode(&f.home,true).unwrap()).unwrap();
        let loaded:GatewayConfig=serde_yaml::from_slice(&std::fs::read(f.home.join("config.yaml")).unwrap()).unwrap();
        assert!(loaded.native_reviewed_history.is_some());
        // The listener had history review ON, but disk is changed before
        // opening the real host. It cannot silently admit question-only.
        save(&f.home,review_history_mode(&f.home,false).unwrap()).unwrap();
        assert!(NativeReviewedAgentHost::for_listener(f.home.clone(),&loaded).is_err());
        let current:GatewayConfig=serde_yaml::from_slice(&std::fs::read(f.home.join("config.yaml")).unwrap()).unwrap();
        let host=NativeReviewedAgentHost::for_listener(f.home.clone(),&current).ok().expect("synthetic valid reviewed host request");
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        assert!(host.default_composer("owned",&snapshot).is_some());
        assert_eq!(f.calls(),0);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn default_composer_refuses_stale_explicit_history_metadata(){
        use nero_config::local_model_setup::{review_history_mode,save,history_mode_status};
        let f=Fixture::new().await;enable_default(&f.home);
        save(&f.home,review_history_mode(&f.home,true).unwrap()).unwrap();
        let mut config:GatewayConfig=serde_yaml::from_slice(&std::fs::read(f.home.join("config.yaml")).unwrap()).unwrap();
        // Same valid default route, but mismatched retained history metadata.
        config.native_reviewed_history.as_mut().unwrap().model="stale-model".into();
        nero_config::private_file::write_private_file(&f.home.join("config.yaml"),serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
        assert_eq!(history_mode_status(&f.home),Some(false));
        let host=NativeReviewedAgentHost::for_listener(f.home.clone(),&config).ok().expect("synthetic valid reviewed host request");
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        assert!(host.default_composer("owned",&snapshot).is_none());
        assert!(host.conversation_default_composer("owned",&snapshot).is_none());
        assert!(host.start_default_question("owned","invented",DIFF_QUESTIONS[0].into()).is_err());
        assert!(host.review_default_history("owned","invented",DIFF_QUESTIONS[0].into()).is_err());
        assert_eq!(f.calls(),0);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn default_composer_uses_shared_controller_and_existing_tool_approval(){
        let f=Fixture::new().await;
        enable_default(&f.home);
        let mut ui=crate::reviewed_agent_ui::ReviewedAgentUi::open(f.home.clone()).unwrap();
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let display=ui.default_composer("owned",&snapshot).unwrap();
        assert!(!ui.has_mode()&&f.calls()==0);
        assert!(ui.default_composer_current("owned",&display.ticket,&snapshot));
        assert!(ui.submit_default_question("owned",&display.ticket,"How many ready projects?".into()));
        assert!(!ui.submit_default_question("owned",&display.ticket,"Another question".into()));
        let deadline=Instant::now()+Duration::from_secs(7);
        let(id,ask)=loop{
            if let Some(crate::reviewed_agent_ui::AgentView::Review{id,review,..})=ui.view("owned"){break(id,review);}
            assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(f.calls(),1,"no tool result before exact approval");
        assert!(!ui.decide("owned",&id,"wrong-review",ReviewDecision::Approve));
        assert_eq!(f.calls(),1);
        assert!(ui.decide("owned",&id,&ask.id,ReviewDecision::Approve));
        let deadline=Instant::now()+Duration::from_secs(7);
        loop{
            if matches!(ui.view("owned"),Some(crate::reviewed_agent_ui::AgentView::Saved{..})){break;}
            assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(f.calls(),2);
        let saved=snapshot_http_session(&f.home,"owned").unwrap();
        assert!(ui.default_composer("owned",&saved).is_some());
        assert_eq!(f.calls(),2);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn conversation_default_enabled_history_reviews_each_exact_turn_before_loopback(){
        use nero_config::local_model_setup::{review_history_mode,save};
        use crate::reviewed_agent_ui::{ReviewedAgentUi,AgentView};
        let f=Fixture::new().await;enable_default(&f.home);
        save(&f.home,review_history_mode(&f.home,true).unwrap()).unwrap();
        let other=f.prepare_memory();
        let foreign=snapshot_http_session(&other,"owned").unwrap();
        nero_agent::session_scope::append_http_agent_result(&other,"owned",&foreign,"Foreign fixture question",
            &[Message::user("Foreign fixture question"),Message::assistant("PRIVATE_FOREIGN_HISTORY")],"fixture").unwrap();
        let conn=rusqlite::Connection::open(f.home.join("sessions.db")).unwrap();
        conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES('owned','system','HIDDEN_DEFAULT_HISTORY','fixture')",[]).unwrap();
        drop(conn);
        let mut ui=ReviewedAgentUi::open(f.home.clone()).unwrap();
        for turn in 0..3{
            let prior=snapshot_http_session(&f.home,"owned").unwrap();
            assert!(ui.default_composer("owned",&prior).is_none(),"question-only does not silently omit enabled history");
            let composer=ui.conversation_default_composer("owned",&prior).unwrap();
            assert!(composer.review_history&&ui.conversation_default_composer_current("owned",&composer.ticket,&prior));
            assert_eq!(f.calls(),turn);
            assert!(!ui.submit_default_question("owned",&composer.ticket,DIFF_QUESTIONS[turn].into()));
            assert!(ui.submit_default_conversation("owned",&composer.ticket,DIFF_QUESTIONS[turn].into()));
            assert!(!ui.submit_default_conversation("owned",&composer.ticket,DIFF_QUESTIONS[turn].into()));
            let Some(AgentView::HistoryReview{review,..})=ui.view("owned")else{panic!("expected exact default history review");};
            assert_eq!(review.history.len(),turn*2);
            assert_eq!(review.question,DIFF_QUESTIONS[turn]);
            assert!(ui.history_review_current("owned",&review.id,Some(&prior)));
            assert!(!ui.decide_skill("owned",&review.id,ReviewDecision::Approve));
            assert_eq!(f.calls(),turn,"no provider before explicit history decision");
            assert!(ui.decide_history("owned",&review.id,ReviewDecision::Approve));
            let deadline=Instant::now()+Duration::from_secs(7);
            loop{
                if matches!(ui.view("owned"),Some(AgentView::Saved{..})){break;}
                assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let after=snapshot_http_session(&f.home,"owned").unwrap();
            assert_eq!(after.messages.len(),prior.messages.len()+2);
            for (a,b) in after.messages.iter().zip(&prior.messages){
                assert_eq!((a.id,&a.role,&a.content,&a.tool_call_id,&a.tool_calls,&a.created_at),(b.id,&b.role,&b.content,&b.tool_call_id,&b.tool_calls,&b.created_at));
            }
            assert_eq!(after.messages.last().unwrap().content.as_deref(),Some(DIFF_ANSWERS[turn]));
            let requests=f.mock.requests.lock().unwrap();
            assert_eq!(requests.len(),turn+1);
            let wire=requests[turn]["messages"].as_array().unwrap();
            let normalized:Vec<_>=plain_wire(wire).iter().map(|m|json!({"role":m["role"],"content":m["content"]})).collect();
            assert_eq!(normalized,ideal_wire(turn));
            assert!(!requests[turn].to_string().contains("HIDDEN_DEFAULT_HISTORY")&&!requests[turn].to_string().contains("PRIVATE_FOREIGN_HISTORY"));
        }
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn conversation_default_history_controller_preserves_navigation_and_context_entry_ownership(){
        use nero_config::local_model_setup::{review_history_mode,save};
        use crate::reviewed_agent_ui::{ReviewedAgentUi,AgentView};
        let f=Fixture::new().await;enable_default(&f.home);
        save(&f.home,review_history_mode(&f.home,true).unwrap()).unwrap();
        create_http_session(&f.home,"another","Separate fixture conversation",None).unwrap();
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let mut ui=ReviewedAgentUi::open(f.home.clone()).unwrap();
        let composer=ui.conversation_default_composer("owned",&snapshot).unwrap();
        let context=ui.default_context_entry("owned",&snapshot).unwrap();
        assert!(ui.default_context_entry_current("owned",&context,&snapshot));
        assert!(!ui.submit_default_conversation("owned",&context,DIFF_QUESTIONS[0].into()));
        assert!(ui.conversation_default_composer_current("owned",&composer.ticket,&snapshot));
        let _=ui.view("another");
        assert!(!ui.conversation_default_composer_current("owned",&composer.ticket,&snapshot));
        assert!(!ui.submit_default_conversation("owned",&composer.ticket,DIFF_QUESTIONS[0].into()));
        assert!(!ui.open_default_context_entry("owned",&context,&snapshot));
        let fresh=ui.conversation_default_composer("owned",&snapshot).unwrap();
        let details=ui.default_context_entry("owned",&snapshot).unwrap();
        assert!(ui.open_default_context_entry("owned",&details,&snapshot));
        let Some(AgentView::Ready{id,..})=ui.view("owned")else{panic!("expected context-only Ready");};
        assert!(ui.default_context_ready_current("owned",&id));
        assert!(!ui.start("owned",&id,DIFF_QUESTIONS[0].into()));
        assert!(!ui.submit_default_conversation("owned",&fresh.ticket,DIFF_QUESTIONS[0].into()));
        ui.leave_view();
        let fresh=ui.conversation_default_composer("owned",&snapshot).unwrap();
        let details=ui.default_context_entry("owned",&snapshot).unwrap();
        assert!(ui.submit_default_conversation("owned",&fresh.ticket,DIFF_QUESTIONS[0].into()));
        assert!(!ui.open_default_context_entry("owned",&details,&snapshot));
        let Some(AgentView::HistoryReview{review,..})=ui.view("owned")else{panic!("expected exact history review");};
        let _=ui.view("another");
        assert!(!ui.decide_history("owned",&review.id,ReviewDecision::Approve));
        assert_eq!(f.calls(),0);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn conversation_default_controller_retains_joined_memory_receipt_until_exact_ack(){
        use nero_config::{curated_memory::Target,local_model_setup::{review_history_mode,save}};
        use crate::reviewed_agent_ui::{ReviewedAgentUi,AgentView};
        for history_enabled in [false,true]{
            let f=Fixture::new().await;prepare_scoped_fixture(&f);let _other=f.prepare_memory();enable_default(&f.home);
            if history_enabled{save(&f.home,review_history_mode(&f.home,true).unwrap()).unwrap();}
            let mut ui=ReviewedAgentUi::open(f.home.clone()).unwrap();
            let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
            let composer=ui.conversation_default_composer("owned",&snapshot).unwrap();
            let context=ui.default_context_entry("owned",&snapshot).unwrap();
            assert!(ui.open_default_context_entry("owned",&context,&snapshot));
            let Some(AgentView::Ready{id,..})=ui.view("owned")else{panic!("expected context Ready");};
            assert!(ui.review_scoped_with_memory_add("owned",&id,"project-k",vec!["review/advisory".into()],
                "Memory write fixture full".into(),false,Some(Target::User),Target::Memory));
            let Some(AgentView::ScopedScopeReview{review,..})=ui.view("owned")else{panic!("expected scoped review");};
            assert!(ui.decide_scoped("owned",&review.id,ReviewDecision::Approve));
            let deadline=Instant::now()+Duration::from_secs(7);
            // No need to approve any relay or write. Cancel and join the
            // accepted write-capable worker, then retain its actual outcome.
            assert!(ui.cancel("owned",&review.id));
            let receipt=loop{
                if let Some(receipt)=ui.memory_receipt(){break receipt;}
                assert!(Instant::now()<deadline,"worker receipt timed out");
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            assert!(ui.has_pending_memory_receipt());
            let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
            let calls=f.calls();
            assert!(ui.conversation_default_composer("owned",&snapshot).is_none());
            assert!(ui.default_composer("owned",&snapshot).is_none());
            assert!(!ui.conversation_default_composer_current("owned",&composer.ticket,&snapshot));
            assert!(!ui.default_composer_current("owned",&composer.ticket,&snapshot));
            assert!(!ui.submit_default_conversation("owned",&composer.ticket,DIFF_QUESTIONS[0].into()));
            assert!(!ui.submit_default_question("owned",&composer.ticket,DIFF_QUESTIONS[0].into()));
            assert!(!ui.acknowledge_memory_receipt("wrong-receipt"));
            assert_eq!(ui.memory_receipt().unwrap().id,receipt.id);
            assert_eq!(f.calls(),calls);
            assert!(ui.acknowledge_memory_receipt(&receipt.id));
            assert!(!ui.has_pending_memory_receipt());
            assert!(ui.conversation_default_composer("owned",&snapshot).is_some());
            assert_eq!(f.calls(),calls);
        }
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn conversation_default_history_denial_stale_snapshot_and_revoked_preference_never_dispatch(){
        use nero_config::local_model_setup::{review_history_mode,save};
        use nero_agent::session_scope::rename_http_session;
        let f=Fixture::new().await;enable_default(&f.home);
        save(&f.home,review_history_mode(&f.home,true).unwrap()).unwrap();
        let host=f.open();
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let ticket=host.conversation_default_composer("owned",&snapshot).unwrap();
        assert!(ticket.review_history);
        assert!(host.review_default_history("other",&ticket.ticket,DIFF_QUESTIONS[0].into()).is_err());
        assert!(host.start_default_question("owned",&ticket.ticket,DIFF_QUESTIONS[0].into()).is_err());
        let reviewed=host.review_default_history("owned",&ticket.ticket,DIFF_QUESTIONS[0].into()).ok().expect("exact review");
        assert!(host.review_default_history("owned",&ticket.ticket,DIFF_QUESTIONS[0].into()).is_err());
        assert!(host.history_intent_current("owned",&reviewed.id,Some(&snapshot)));
        assert_eq!(f.calls(),0);
        assert!(host.decide_history("owned",&reviewed.id,ReviewDecision::Deny).is_ok());
        assert!(host.decide_history("owned",&reviewed.id,ReviewDecision::Approve).is_err());
        let ticket=host.conversation_default_composer("owned",&snapshot).unwrap();
        rename_http_session(&f.home,"owned","Changed after render").unwrap();
        assert!(host.review_default_history("owned",&ticket.ticket,DIFF_QUESTIONS[0].into()).is_err());
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let ticket=host.conversation_default_composer("owned",&snapshot).unwrap();
        let reviewed=host.review_default_history("owned",&ticket.ticket,DIFF_QUESTIONS[0].into()).ok().expect("fresh review");
        rename_http_session(&f.home,"owned","Changed during history review").unwrap();
        assert!(!host.history_intent_current("owned",&reviewed.id,None));
        assert!(host.decide_history("owned",&reviewed.id,ReviewDecision::Approve).is_err());
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let ticket=host.conversation_default_composer("owned",&snapshot).unwrap();
        let reviewed=host.review_default_history("owned",&ticket.ticket,DIFF_QUESTIONS[0].into()).ok().expect("fresh review");
        save(&f.home,review_history_mode(&f.home,false).unwrap()).unwrap();
        assert!(host.decide_history("owned",&reviewed.id,ReviewDecision::Approve).is_err());
        assert_eq!(f.calls(),0);
        let fresh=f.open();
        let ticket=fresh.conversation_default_composer("owned",&snapshot).unwrap();
        assert!(!ticket.review_history,"explicit OFF only after new host");
        assert!(fresh.review_default_history("owned",&ticket.ticket,DIFF_QUESTIONS[0].into()).is_err());
        assert_eq!(f.calls(),0);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn actual_loopback_history_resume_requires_exact_owner_review_and_appends_only_new_turn(){
        let f=Fixture::new().await;
        let first=f.open();
        let id=f.begin(&first);
        let ask=review(&first,&id).await;
        assert!(first.decide("owned",&id,&ask.id,ReviewDecision::Approve));
        assert!(matches!(finish(&first,&id).await,ReviewedAgentStatus::Saved{message_count:4}));
        drop(first);
        let prior=snapshot_http_session(&f.home,"owned").unwrap();
        let other=f.prepare_memory();
        let other_snapshot=snapshot_http_session(&other,"owned").unwrap();
        nero_agent::session_scope::append_http_agent_result(&other,"owned",&other_snapshot,"Other profile question",
            &[Message::user("Other profile question"),Message::assistant("OTHER_PROFILE_HISTORY")],"fixture").unwrap();
        // Synthetic system metadata is not sent to the reviewed transport.
        let conn=rusqlite::Connection::open(f.home.join("sessions.db")).unwrap();
        conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES('owned','system','HIDDEN_SYSTEM_HISTORY','fixture')",[]).unwrap();
        drop(conn);
        let host=f.open();
        let intent=host.issue_history("owned","Repeat the prior result?".into()).unwrap_or_else(|_|panic!("history review"));
        assert_eq!(f.calls(),2);
        assert_eq!(intent.history,vec![Message::user("How many ready projects?"),Message::assistant("One ready project.")]);
        assert!(host.history_intent_current("owned",&intent.id,None));
        assert!(!host.history_intent_current("other",&intent.id,None));
        assert!(host.decide_history("owned",&intent.id,ReviewDecision::Approve).is_ok());
        assert!(matches!(finish(&host,&intent.id).await,ReviewedAgentStatus::Saved{message_count:7}));
        assert_eq!(f.calls(),3);
        assert!(host.decide_history("owned",&intent.id,ReviewDecision::Approve).is_err());
        let after=snapshot_http_session(&f.home,"owned").unwrap();
        assert_eq!(after.messages.len(),7);
        assert_eq!(after.messages[5].content.as_deref(),Some("Repeat the prior result?"));
        assert_eq!(after.messages[6].content.as_deref(),Some("Previously: one ready project."));
        assert_eq!(after.messages[..4].iter().map(|m|m.id).collect::<Vec<_>>(),prior.messages.iter().map(|m|m.id).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn original_ready_intent_cannot_match_changed_or_recreated_conversation(){
        let f=Fixture::new().await;let host=f.open();let intent=host.issue("owned").unwrap_or_else(|_|panic!("intent"));
        let original=snapshot_http_session(&f.home,"owned").unwrap();
        assert!(host.ready_intent_current("owned",&intent.id,&original));
        assert!(!host.ready_intent_current("other",&intent.id,&original));
        nero_agent::session_scope::append_http_turn(&f.home,"owned",&original.identity,&original.revision,"Changed question","Changed answer",None).unwrap();
        let changed=snapshot_http_session(&f.home,"owned").unwrap();
        assert!(!host.ready_intent_current("owned",&intent.id,&original));
        assert!(!host.ready_intent_current("owned",&intent.id,&changed));
        let current=host.issue("owned").unwrap_or_else(|_|panic!("current intent"));
        assert!(host.ready_intent_current("owned",&current.id,&changed));
        nero_agent::session_scope::delete_http_session(&f.home,"owned").unwrap();
        nero_agent::session_scope::create_http_session(&f.home,"owned","Replacement",None).unwrap();
        let replaced=snapshot_http_session(&f.home,"owned").unwrap();
        assert!(!host.ready_intent_current("owned",&current.id,&replaced));
        assert!(!host.ready_intent_current("owned",&current.id,&changed));assert_eq!(f.calls(),0);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn actual_loopback_history_repeated_question_does_not_duplicate_previous_turn(){
        let f=Fixture::new().await;
        let first=f.open();
        let id=f.begin(&first);
        let ask=review(&first,&id).await;
        assert!(first.decide("owned",&id,&ask.id,ReviewDecision::Approve));
        assert!(matches!(finish(&first,&id).await,ReviewedAgentStatus::Saved{message_count:4}));
        drop(first);
        let host=f.open();
        let intent=host.issue_history("owned","How many ready projects?".into()).unwrap_or_else(|_|panic!("history review"));
        assert!(host.decide_history("owned",&intent.id,ReviewDecision::Approve).is_ok());
        assert!(matches!(finish(&host,&intent.id).await,ReviewedAgentStatus::Saved{message_count:6}));
        let rows=snapshot_http_session(&f.home,"owned").unwrap().messages;
        assert_eq!(rows.len(),6);
        assert_eq!(rows[4].content.as_deref(),Some("How many ready projects?"));
        assert_eq!(rows[5].content.as_deref(),Some("Same prior question, answered again."));
        assert_eq!(f.calls(),3);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn history_replay_does_not_grant_a_fresh_aggregate_tool_read(){
        let f=Fixture::new().await;
        let first=f.open();
        let id=f.begin(&first);
        let ask=review(&first,&id).await;
        assert!(first.decide("owned",&id,&ask.id,ReviewDecision::Approve));
        assert!(matches!(finish(&first,&id).await,ReviewedAgentStatus::Saved{message_count:4}));
        drop(first);
        let host=f.open();
        let intent=host.issue_history("owned","Check project counts again?".into()).unwrap_or_else(|_|panic!("history review"));
        assert!(host.decide_history("owned",&intent.id,ReviewDecision::Approve).is_ok());
        let second=review(&host,&intent.id).await;
        assert_eq!(f.calls(),3);
        assert_eq!(snapshot_http_session(&f.home,"owned").unwrap().messages.len(),4);
        assert!(!host.decide("owned",&intent.id,&ask.id,ReviewDecision::Approve));
        assert!(host.decide("owned",&intent.id,&second.id,ReviewDecision::Approve));
        assert!(matches!(finish(&host,&intent.id).await,ReviewedAgentStatus::Saved{message_count:8}));
        assert_eq!(f.calls(),4);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn history_denial_cancellation_stale_and_wrong_intents_dispatch_nothing(){
        let f=Fixture::new().await;
        let host=f.open();
        let issue=||host.issue_history("owned","Follow up?".into()).unwrap_or_else(|_|panic!("history review"));
        let denied=issue();
        assert!(host.decide_history("owned",&denied.id,ReviewDecision::Deny).is_ok());
        assert!(host.decide_history("owned",&denied.id,ReviewDecision::Approve).is_err());
        let cancelled=issue();
        assert!(host.cancel("owned",&cancelled.id));
        assert!(host.decide_history("owned",&cancelled.id,ReviewDecision::Approve).is_err());
        let wrong=issue();
        assert!(host.start("owned",&wrong.id,"Follow up?".into()).is_err());
        let wrong=issue();
        assert!(host.decide_skill("owned",&wrong.id,ReviewDecision::Approve).is_err());
        let wrong=issue();
        assert!(host.decide_history("other",&wrong.id,ReviewDecision::Approve).is_err());
        let stale=issue();
        let snap=snapshot_http_session(&f.home,"owned").unwrap();
        nero_agent::session_scope::append_http_agent_result(&f.home,"owned",&snap,"Added after review",
            &[Message::user("Added after review"),Message::assistant("Fresh reply")],"fixture").unwrap();
        assert!(!host.history_intent_current("owned",&stale.id,None));
        assert!(host.decide_history("owned",&stale.id,ReviewDecision::Approve).is_err());
        let unsafe_snap=snapshot_http_session(&f.home,"owned").unwrap();
        nero_agent::session_scope::append_http_agent_result(&f.home,"owned",&unsafe_snap,"Fixture credential",
            &[Message::user("Fixture credential"),Message::assistant("postgres://fixture:syntheticSecret@localhost/example")],"fixture").unwrap();
        assert!(host.issue_history("owned","Follow up?".into()).is_err());
        assert_eq!(f.calls(),0);
    }
    fn diff_ledger(snapshot:&HttpSessionSnapshot)->Vec<Value> {
        snapshot.messages.iter().map(|m|json!({
            "row":m.id,"role":m.role,"content":m.content,
            "tool_call_id":m.tool_call_id,"tool_calls":m.tool_calls,
            "created_at":m.created_at
        })).collect()
    }
    fn diff_projection(ledger:&[Value])->Vec<Value>{
        ledger.iter().filter(|m|matches!(m["role"].as_str(),Some("user"|"assistant")))
            .map(|m|json!({"role":m["role"],"content":m["content"]})).collect()
    }
    fn seed_other_session(home:&std::path::Path,id:&str,canary:&str){
        let s=snapshot_http_session(home,id).unwrap();
        nero_agent::session_scope::append_http_turn(home,id,&s.identity,&s.revision,
            canary,"private synthetic answer",Some("fixture:fixture-model")).unwrap();
    }
    #[derive(Clone, Copy)]
    enum DifferentialSurface { OrdinaryText, AgentHistorylessOptOut, AgentReviewedHistory }
    impl DifferentialSurface{
        fn label(self)->&'static str{
            match self {Self::OrdinaryText=>"ordinary_text",Self::AgentHistorylessOptOut=>"agent_historyless_opt_out",Self::AgentReviewedHistory=>"agent_reviewed_history"}
        }
    }
    async fn measure_differential_surface(surface:DifferentialSurface)->Vec<bool>{
        let mut f=Fixture::new().await;
        // Same explicitly local provider/wire contract on both surfaces.
        // JSON rather than SSE isolates history behavior from streaming.
        f.config.streaming.enabled=false;
        f.write_config();
        seed_other_session(&f.home,"other","DIFF-OTHER-SESSION");
        let other=f.prepare_memory();
        seed_other_session(&other,"owned","DIFF-OTHER-PROFILE");
        f.prepare_project_context();
        f.write_skill("DIFF-UNREVIEWED-SKILL");
        let mut cells=Vec::new();
        let mut prior=diff_ledger(&snapshot_http_session(&f.home,"owned").unwrap());
        assert!(prior.is_empty());
        for (turn,question) in DIFF_QUESTIONS.iter().enumerate(){
            // Fresh host/context instance each turn against the *same* explicit
            // private profile and selected session. No model/provider mocking.
            match surface{
                DifferentialSurface::AgentHistorylessOptOut => {
                    let host=f.open();
                    let intent=host.issue("owned").unwrap_or_else(|_|panic!("diagnostic intent unavailable"));
                    host.start("owned",&intent.id,question.to_string()).unwrap_or_else(|_|panic!("diagnostic start unavailable"));
                    assert!(matches!(finish(&host,&intent.id).await,ReviewedAgentStatus::Saved{..}));
                    host.shutdown();
                }
                DifferentialSurface::AgentReviewedHistory => {
                    let host=f.open();
                    let before=snapshot_http_session(&f.home,"owned").unwrap();
                    let intent=host.issue_history("owned",question.to_string()).unwrap_or_else(|_|panic!("history review unavailable"));
                    assert_eq!(f.calls(),turn,"history review must not dispatch");
                    let shown:Vec<_>=intent.history.iter().map(|m|json!({"role":m.role,"content":m.content})).collect();
                    assert_eq!(shown,diff_projection(&prior),"review must display exactly prior visible pairs");
                    assert_eq!(intent.question,*question);
                    assert_eq!(intent.revision,before.revision);
                    assert_eq!(intent.route,"fixture:fixture-model");
                    assert_eq!(intent.destination,f.config.llm_providers["fixture"].base_url.as_ref().unwrap().as_str());
                    assert!(host.history_intent_current("owned",&intent.id,Some(&before)));
                    assert!(!host.history_intent_current("other",&intent.id,None));
                    assert_eq!(diff_ledger(&snapshot_http_session(&f.home,"owned").unwrap()),prior);
                    // Synthetic owner decision for this exact projected review.
                    host.decide_history("owned",&intent.id,ReviewDecision::Approve).unwrap_or_else(|_|panic!("history approval unavailable"));
                    assert!(matches!(finish(&host,&intent.id).await,ReviewedAgentStatus::Saved{..}));
                    assert!(host.decide_history("owned",&intent.id,ReviewDecision::Approve).is_err(),"grant is one use");
                    host.shutdown();
                }
                DifferentialSurface::OrdinaryText => {
                    let ctx=NativeTextContext::from_explicit_profile(f.home.clone()).unwrap_or_else(|_|panic!("diagnostic text context"));
                    let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
                    let ticket=composer(&ctx,"owned",&snapshot).unwrap().ticket;
                    submit(&ctx,"owned",&SendForm{ticket,text:question.to_string(),tabs:None,active:None})
                        .await.unwrap_or_else(|_|panic!("diagnostic text send"));
                }
            }
            let actual_rows=diff_ledger(&snapshot_http_session(&f.home,"owned").unwrap());
            assert_eq!(actual_rows.len(),prior.len()+2,"exactly two new visible rows");
            assert_eq!(&actual_rows[..prior.len()],prior.as_slice(),"old rows altered");
            assert_eq!(actual_rows[prior.len()]["role"],"user");
            assert_eq!(actual_rows[prior.len()]["content"],*question);
            assert_eq!(actual_rows[prior.len()+1]["role"],"assistant");
            assert!(actual_rows.iter().all(|r|r["tool_call_id"].is_null()&&r["tool_calls"].is_null()));
            let rows=f.mock.requests.lock().unwrap();
            assert_eq!(rows.len(),turn+1,"one actual provider request per turn");
            let wire=rows[turn]["messages"].as_array().unwrap();
            let serialized=serde_json::to_string(wire).unwrap();
            // No unreviewed context or unrelated selected conversation.
            for forbidden in ["DIFF-OTHER-SESSION","DIFF-OTHER-PROFILE","DIFF-UNREVIEWED-SKILL",MEMORY_CONTEXT,USER_CONTEXT,"OTHER_PROFILE_MEMORY",PROJECT_CONTEXT,"private sibling convention","profile personality fixture"] {
                assert!(!serialized.contains(forbidden),"foreign or unreviewed context leaked");
            }
            let actual:Vec<_>=plain_wire(wire).iter().map(|m|json!({"role":m["role"],"content":m["content"]})).collect();
            let mut want=diff_projection(&prior);
            want.push(json!({"role":"user","content":question}));
            let prefix=actual==want;
            let answer_matches=actual_rows[prior.len()+1]["content"]==DIFF_ANSWERS[turn];
            println!("DIFF_LEDGER {}",json!({
                "surface":surface.label(),
                "oracle":"pinned_python_source_expectation_only",
                "turn":turn+1,"wire_messages":wire,
                "expected_non_system":want,"actual_non_system":actual,
                "persisted_rows":actual_rows,"replay_matches":prefix,
                "conditional_answer_matches":answer_matches,
                "old_rows_unchanged":true,"foreign_context_absent":true,
                "status":match surface {
                    DifferentialSurface::AgentHistorylessOptOut if !prefix || !answer_matches=>"EXPECTED_OPT_OUT_HISTORYLESS_NOT_PARITY",
                    _ if prefix&&answer_matches=>"MATCH_VISIBLE_REPLAY",
                    _=>"MISMATCH_VISIBLE_REPLAY"
                }
            }));
            cells.push(prefix&&answer_matches);
            drop(rows);
            prior=actual_rows;
        }
        // Verify fixture foreign transcripts still exist and are unchanged.
        assert_eq!(snapshot_http_session(&f.home,"other").unwrap().messages[0].content.as_deref(),Some("DIFF-OTHER-SESSION"));
        assert_eq!(snapshot_http_session(&other,"owned").unwrap().messages[0].content.as_deref(),Some("DIFF-OTHER-PROFILE"));
        cells
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn differential_owner_reviewed_history_replays_visible_source_oracle(){
        let ordinary=measure_differential_surface(DifferentialSurface::OrdinaryText).await;
        let agent=measure_differential_surface(DifferentialSurface::AgentReviewedHistory).await;
        println!("DIFF_SUMMARY {}",json!({
            "original_reference":"SOURCE_EXPECTATION_ONLY",
            "ordinary_visible_replay":ordinary,
            "owner_reviewed_agent_visible_replay":agent
        }));
        assert_eq!(ordinary,vec![true,true,true],"ordinary text visible replay mismatch");
        assert_eq!(agent,vec![true,true,true],"Owner-reviewed Agent visible replay MISMATCH against pinned Python source expectation. See DIFF_LEDGER; no original execution claimed.");
    }

    // Separate negative contract: explicit historyless opt-out must not
    // silently send old history. Its deliberate mismatches are not parity.
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn differential_historyless_opt_out_is_not_parity(){
        let omitted=measure_differential_surface(DifferentialSurface::AgentHistorylessOptOut).await;
        println!("DIFF_OPT_OUT_SUMMARY {}",json!({
            "original_reference":"SOURCE_EXPECTATION_ONLY",
            "historyless_visible_replay":omitted,
            "classification":"EXPECTED_OPT_OUT_HISTORYLESS_NOT_PARITY"
        }));
        assert_eq!(omitted,vec![true,false,false],"historyless opt-out must not silently replay");
    }

    const CREATE_NAME:&str="new-review-guide";
    const CREATE_BODY:&str="# Review method\nConfirm evidence before advice.";
    const CREATE_DOCUMENT:&str="---\nname: new-review-guide\ndescription: Reusable local review.\nversion: v1\n---\n# Review method\nConfirm evidence before advice.";
    async fn skill_create_review(host:&NativeReviewedAgentHost,id:&str)->ScopedSkillCreateReview{
        let until=Instant::now()+Duration::from_secs(7);
        loop{
            if let Some(review)=host.scoped_skill_create_review("owned",id){return review;}
            assert!(Instant::now()<until,"skill create review timed out");
            assert!(!matches!(host.poll("owned",id).unwrap_or_else(|_|panic!("poll")),ReviewedAgentStatus::Failed(_)),"skill proposal failed before review");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    fn begin_skill_create(host:&NativeReviewedAgentHost,question:&str)->ReviewedScopedIntent{
        let i=host.issue_scoped_with_skill_create("owned","project-k",vec!["review/advisory".into()],question.into(),false,None,CREATE_NAME.into())
            .unwrap_or_else(|_|panic!("skill create scope"));
        assert_eq!(i.create_skill.as_deref(),Some(CREATE_NAME));assert!(i.create_revision.is_some());
        assert!(i.write_target.is_none());
        assert!(host.decide_scoped("owned",&i.id,ReviewDecision::Approve).is_err(),"generic scope cannot enable creation");
        assert!(host.decide_scoped_skill_create_scope("owned",&i.id,ReviewDecision::Approve).is_ok());
        i
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_scoped_skill_create_actual_loopback_review_save_and_independent_reuse(){
        let f=Fixture::new().await;prepare_scoped_fixture(&f);let other=f.prepare_memory();
        let host=f.open();
        let proposed=host.issue_scoped_with_skill_create("owned","project-k",vec!["review/advisory".into()],
            "Skill create fixture full".into(),false,None,CREATE_NAME.into()).ok().expect("scope");
        assert_eq!(f.calls(),0);
        assert!(host.decide_scoped_skill_create_scope("owned",&proposed.id,ReviewDecision::Deny).is_ok());
        assert_eq!(f.calls(),0);
        let i=begin_skill_create(&host,"Skill create fixture full");
        let file=f.home.join("skills").join(CREATE_NAME).join("SKILL.md");
        for expected in ["skill_view","read_file"]{
            let read=scoped_review(&host,&i.id).await;assert_eq!(read.tool,expected);
            assert!(!host.decide_scoped_skill_create("owned",&i.id,&read.id,ReviewDecision::Approve));
            assert!(host.decide_scoped_tool("owned",&i.id,&read.id,ReviewDecision::Approve));
        }
        let write=skill_create_review(&host,&i.id).await;
        let own=snapshot_http_session(&f.home,"owned").unwrap();let wrong=snapshot_http_session(&f.home,"other").unwrap();
        assert_eq!(write.name,CREATE_NAME);assert_eq!(write.document,CREATE_DOCUMENT);
        assert!(host.scoped_skill_create_review_current("owned",&i.id,&write.id,Some(&own)));
        assert!(!host.scoped_skill_create_review_current("owned",&i.id,&write.id,Some(&wrong)));
        assert!(!host.decide("owned",&i.id,&write.id,ReviewDecision::Approve));
        assert!(!host.decide_scoped_tool("owned",&i.id,&write.id,ReviewDecision::Approve));
        assert!(!host.decide_scoped_memory_write("owned",&i.id,&write.id,ReviewDecision::Approve));
        assert!(!host.decide_scoped_skill_create("other",&i.id,&write.id,ReviewDecision::Approve));
        assert!(!host.decide_scoped_skill_create("owned",&i.id,"wrong-id",ReviewDecision::Approve));
        assert_eq!(f.calls(),3);assert!(!file.exists());
        assert!(host.take_scoped_skill_receipt("owned",&i.id).is_none());
        assert!(host.decide_scoped_skill_create("owned",&i.id,&write.id,ReviewDecision::Approve));
        assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Saved{message_count:8}));
        assert_eq!(f.calls(),4);assert_eq!(std::fs::read(&file).unwrap(),CREATE_DOCUMENT.as_bytes());
        assert!(host.issue("owned").is_err(),"joined receipt must be drained first");
        assert!(host.take_scoped_memory_receipt("owned",&i.id).is_none());
        let receipt=host.take_scoped_skill_receipt("owned",&i.id).unwrap();
        let status=receipt.for_profile(&f.home).unwrap();
        assert!(status.name==CREATE_NAME&&status.publication==SkillTerminalPublication::Saved&&status.chat_saved);
        assert!(receipt.for_profile(&other).is_none());
        assert!(host.take_scoped_skill_receipt("owned",&i.id).is_none());
        assert!(!host.decide_scoped_skill_create("owned",&i.id,&write.id,ReviewDecision::Approve));
        let rows=snapshot_http_session(&f.home,"owned").unwrap().messages;
        assert!(rows.iter().all(|m|!m.content.as_deref().unwrap_or("").contains(CREATE_BODY)
            &&!m.tool_calls.as_deref().unwrap_or("").contains(CREATE_NAME)));
        // New separate turn explicitly selects the now persisted skill; no
        // automatic use and no implicit body relay from the creation receipt.
        let i=host.issue_scoped("owned","project-k",vec![CREATE_NAME.into()],"Reuse reviewed skill fixture".into(),false,None)
            .ok().expect("reuse scope");
        assert!(host.decide_scoped("owned",&i.id,ReviewDecision::Approve).is_ok());
        let read=scoped_review(&host,&i.id).await;
        assert_eq!(read.name,CREATE_NAME);assert_eq!(read.body,CREATE_BODY);
        assert_eq!(f.calls(),5);assert!(host.decide_scoped_tool("owned",&i.id,&read.id,ReviewDecision::Approve));
        assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Saved{..}));assert_eq!(f.calls(),6);
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_scoped_skill_create_denial_cancel_stale_invalid_never_publish(){
        for mode in 0..7{
            let f=Fixture::new().await;prepare_scoped_fixture(&f);let host=f.open();
            let q=match mode{3=>"Skill create fixture wrong-name",4=>"Skill create fixture unsafe",5=>"Skill create fixture patch",_=>"Skill create fixture"};
            let i=begin_skill_create(&host,q);
            let file=f.home.join("skills").join(CREATE_NAME).join("SKILL.md");
            if mode<3||mode==6{
                let write=skill_create_review(&host,&i.id).await;assert!(!file.exists());
                match mode{
                    0=>assert!(host.decide_scoped_skill_create("owned",&i.id,&write.id,ReviewDecision::Deny)),
                    1=>assert!(host.cancel("owned",&i.id)),
                    6=>{f.write_config();assert!(!host.decide_scoped_skill_create("owned",&i.id,&write.id,ReviewDecision::Approve));},
                    _=>{
                        nero_config::private_file::ensure_private_directory(&f.home.join("skills/category/NEW-REVIEW-GUIDE")).unwrap();
                        assert!(!host.decide_scoped_skill_create("owned",&i.id,&write.id,ReviewDecision::Approve));
                    },
                }
                assert!(!host.decide_scoped_skill_create("owned",&i.id,&write.id,ReviewDecision::Approve));
            }
            assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Failed(_)));
            assert_eq!(f.calls(),1);assert!(!file.exists());
            let receipt=host.take_scoped_skill_receipt("owned",&i.id).unwrap();
            let status=receipt.for_profile(&f.home).unwrap();
            assert!(status.publication==SkillTerminalPublication::NotPublished&&!status.chat_saved);
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_scoped_skill_create_partial_after_real_save_and_chat_failure_or_cancel(){
        for q in ["Skill create fixture partial","Skill create fixture cancel-after-write","Skill create fixture repeat"]{
            let f=Fixture::new().await;prepare_scoped_fixture(&f);let host=f.open();
            let cancel=q.ends_with("cancel-after-write");
            let i=begin_skill_create(&host,q);let write=skill_create_review(&host,&i.id).await;
            assert!(host.decide_scoped_skill_create("owned",&i.id,&write.id,ReviewDecision::Approve));
            if cancel{
                let until=Instant::now()+Duration::from_secs(7);
                while f.calls()<2{assert!(Instant::now()<until);tokio::time::sleep(Duration::from_millis(10)).await;}
                assert!(host.cancel("owned",&i.id));
            }
            assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Failed(_)));
            assert_eq!(f.calls(),2);
            let receipt=host.take_scoped_skill_receipt("owned",&i.id).unwrap();
            let status=receipt.for_profile(&f.home).unwrap();
            assert!(status.publication==SkillTerminalPublication::Saved&&!status.chat_saved);
            assert_eq!(std::fs::read(f.home.join("skills").join(CREATE_NAME).join("SKILL.md")).unwrap(),CREATE_DOCUMENT.as_bytes());
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        }
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_scoped_skill_create_stale_initial_scope_never_dispatches_and_panic_receipt_uncertain(){
        let f=Fixture::new().await;prepare_scoped_fixture(&f);let host=f.open();
        let proposal=host.issue_scoped_with_skill_create("owned","project-k",vec!["review/advisory".into()],
            "Skill create fixture".into(),false,None,CREATE_NAME.into()).ok().expect("scope");
        nero_config::private_file::ensure_private_directory(&f.home.join("skills/category/NEW-REVIEW-GUIDE")).unwrap();
        assert!(!host.scoped_intent_current("owned",&proposal.id,None));
        assert!(host.decide_scoped_skill_create_scope("owned",&proposal.id,ReviewDecision::Approve).is_err());
        assert_eq!(f.calls(),0);
        let commit=Arc::new(Mutex::new(CommitState{cancelled:false,committed:false,memory:None,memory_attempt:WriteAttempt::NotAttempted,
            skill:None,skill_attempt:WriteAttempt::NotAttempted}));
        let worker_commit=commit.clone();
        let worker=std::thread::spawn(move||->Result<CommittedHttpAgentResult,ChatFailure>{
            let mut state=worker_commit.lock().unwrap();state.skill_attempt=WriteAttempt::Entered;
            panic!("synthetic post-attempt worker failure without actual publication");
        });
        let mut active=Active{id:"synthetic".into(),session:"owned".into(),interrupt:InterruptController::new(),broker:Arc::new(ApprovalBroker::default()),
            scoped:None,commit,write_target:None,create_skill:Some(CREATE_NAME.into()),patch_skill:None,
            origin_profile:profile_stamp(&f.home).unwrap_or_else(|_|panic!("private profile")),profile_pending:None,profile_skill:None,receipt_taken:false,worker:Some(worker),result:None};
        let until=Instant::now()+Duration::from_secs(2);
        while active.worker.as_ref().is_some_and(|w|!w.is_finished()){assert!(Instant::now()<until);tokio::time::sleep(Duration::from_millis(5)).await;}
        let receipt=active.terminal_skill_receipt(&f.home).unwrap();
        let status=receipt.for_profile(&f.home).unwrap();
        assert!(status.publication==SkillTerminalPublication::Uncertain&&!status.chat_saved);
        assert!(active.terminal_skill_receipt(&f.home).is_none());
    }

    fn held_ui_skill_scope(ui:&mut crate::reviewed_agent_ui::ReviewedAgentUi,f:&Fixture,question:&str,default_mode:bool)->Arc<ReviewedScopedIntent>{
        use crate::reviewed_agent_ui::AgentView;
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        if default_mode{
            let details=ui.default_context_entry("owned",&snapshot).expect("explicit details entry");
            assert!(ui.open_default_context_entry("owned",&details,&snapshot));
        }else{assert!(ui.prepare("owned"));}
        let Some(AgentView::Ready{id,..})=ui.view("owned")else{panic!("expected current Ready");};
        let review=ui.review_scoped_with_skill_create("owned",&id,"project-k",vec!["review/advisory".into()],
            question.into(),false,None,CREATE_NAME.into()).expect("held creation scope");
        assert_eq!(review.create_skill.as_deref(),Some(CREATE_NAME));assert!(review.create_revision.is_some());assert!(review.write_target.is_none());
        assert!(ui.skill_create_scope_review("owned",&review.id,Some(&snapshot)).is_some());
        assert!(!ui.scoped_review_current("owned",&review.id,Some(&snapshot)));
        assert!(matches!(ui.view("owned"),Some(AgentView::ScopedSkillCreateScopeReview{review:current,..}) if current.id==review.id),"only distinct literal create scope projection");
        assert!(!ui.decide_scoped("owned",&review.id,ReviewDecision::Approve));
        assert_eq!(f.calls(),0);
        review
    }
    async fn held_ui_skill_proposal(ui:&mut crate::reviewed_agent_ui::ReviewedAgentUi,id:&str)->ScopedSkillCreateReview{
        let deadline=Instant::now()+Duration::from_secs(7);
        loop{
            if let Some(review)=ui.scoped_skill_create_review("owned",id,None){return review;}
            assert!(Instant::now()<deadline,"held controller proposal timed out");
            assert!(!matches!(ui.view("owned"),Some(crate::reviewed_agent_ui::AgentView::Failed{..})));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    async fn held_ui_skill_read(ui:&mut crate::reviewed_agent_ui::ReviewedAgentUi,expected:&str)->(String,ScopedReadReview){
        use crate::reviewed_agent_ui::AgentView;
        let deadline=Instant::now()+Duration::from_secs(7);
        loop{
            match ui.view("owned"){
                Some(AgentView::ScopedToolReview{id,review,..})=>{assert_eq!(review.tool,expected);return (id,review);},
                Some(AgentView::Failed{..})=>panic!("scoped read failed"),
                _=>{},
            }
            assert!(Instant::now()<deadline,"held controller read timed out");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_skill_create_controller_exact_reviews_receipt_transfer_ack_and_separate_reuse(){
        use crate::reviewed_agent_ui::{ReviewedAgentUi,SkillCreateReceiptInbox,AgentView};
        let f=Fixture::new().await;prepare_scoped_fixture(&f);let other=f.prepare_memory();enable_default(&f.home);
        let inbox=SkillCreateReceiptInbox::default();
        let mut ui=ReviewedAgentUi::open_with_skill_receipts(f.home.clone(),inbox.clone()).unwrap();
        let scope=held_ui_skill_scope(&mut ui,&f,"Skill create fixture full",true);
        let mut prior_foreign=ReviewedAgentUi::open_with_skill_receipts(other.clone(),inbox.clone()).unwrap();
        assert!(prior_foreign.prepare("owned"));
        let Some(AgentView::Ready{id:foreign_id,..})=prior_foreign.view("owned")else{panic!("foreign Ready");};
        assert!(!inbox.blocked());assert_eq!(inbox.admit_idle(||true),Some(true));
        assert!(!ui.decide_skill_create_scope("other",&scope.id,ReviewDecision::Approve));
        assert!(ui.decide_skill_create_scope("owned",&scope.id,ReviewDecision::Approve));
        assert!(inbox.blocked());assert!(inbox.admit_idle(||true).is_none());
        assert!(!prior_foreign.start("owned",&foreign_id,"Foreign blocked question".into()));
        drop(prior_foreign);
        assert!(!ui.decide_skill_create_scope("owned",&scope.id,ReviewDecision::Approve));
        let other_scope=snapshot_http_session(&f.home,"other").unwrap();
        for expected in ["skill_view","read_file"]{
            let (id,read)=held_ui_skill_read(&mut ui,expected).await;assert_eq!(id,scope.id);
            assert!(!ui.decide_scoped_skill_create("owned",&id,&read.id,ReviewDecision::Approve));
            assert!(ui.decide_scoped_tool("owned",&id,&read.id,ReviewDecision::Approve));
        }
        let proposal=held_ui_skill_proposal(&mut ui,&scope.id).await;
        assert_eq!(proposal.document,CREATE_DOCUMENT);assert_eq!(proposal.name,CREATE_NAME);
        let own=snapshot_http_session(&f.home,"owned").unwrap();
        assert!(ui.scoped_skill_create_review_current("owned",&scope.id,&proposal.id,Some(&own)));
        assert!(!ui.scoped_skill_create_review_current("owned",&scope.id,&proposal.id,Some(&other_scope)));
        assert!(!ui.decide_scoped_tool("owned",&scope.id,&proposal.id,ReviewDecision::Approve));
        assert!(!ui.decide_scoped_memory_write("owned",&scope.id,&proposal.id,ReviewDecision::Approve));
        assert!(!ui.decide_scoped_skill_create("owned",&scope.id,"wrong-id",ReviewDecision::Approve));
        let path=f.home.join("skills").join(CREATE_NAME).join("SKILL.md");
        assert!(!path.exists());assert_eq!(f.calls(),3);
        assert!(ui.decide_scoped_skill_create("owned",&scope.id,&proposal.id,ReviewDecision::Approve));
        let deadline=Instant::now()+Duration::from_secs(7);
        let receipt=loop{
            if let Some(receipt)=ui.skill_receipt(){break receipt;}
            assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(receipt.publication==SkillTerminalPublication::Saved&&receipt.chat_saved);
        assert_eq!(std::fs::read(&path).unwrap(),CREATE_DOCUMENT.as_bytes());assert_eq!(f.calls(),4);
        assert!(ui.has_pending_write_receipt());assert!(ui.has_mode());
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        assert!(ui.conversation_default_composer("owned",&snapshot).is_none());
        assert!(ui.default_context_entry("owned",&snapshot).is_none());
        assert!(!ui.prepare("owned"));assert!(!ui.acknowledge_skill_receipt("wrong-id"));
        assert!(!ui.decide_scoped_skill_create("owned",&scope.id,&proposal.id,ReviewDecision::Approve));
        // Transfer the shared opaque inbox to the next profile/controller;
        // no destructive take, and old vs new handles share the same block.
        ui.leave_view();drop(ui);
        let transferred=inbox.clone();
        let mut foreign=ReviewedAgentUi::open_with_skill_receipts(other.clone(),transferred.clone()).unwrap();
        assert!(foreign.has_mode()&&foreign.has_pending_write_receipt());
        assert!(foreign.skill_receipt().is_none());assert!(!foreign.acknowledge_skill_receipt(&receipt.id));
        assert!(!foreign.prepare("owned"));assert!(transferred.blocked());drop(foreign);
        let mut ui=ReviewedAgentUi::open_with_skill_receipts(f.home.clone(),transferred).unwrap();
        assert_eq!(ui.skill_receipt().unwrap().id,receipt.id);
        assert!(ui.acknowledge_skill_receipt(&receipt.id));assert!(!ui.acknowledge_skill_receipt(&receipt.id));assert!(!inbox.blocked());assert_eq!(inbox.admit_idle(||true),Some(true));
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let details=ui.default_context_entry("owned",&snapshot).unwrap();assert!(ui.open_default_context_entry("owned",&details,&snapshot));
        let Some(AgentView::Ready{id,..})=ui.view("owned")else{panic!("reuse Ready");};
        assert!(ui.review_scoped("owned",&id,"project-k",vec![CREATE_NAME.into()],"Reuse reviewed skill fixture".into(),false,None));
        let Some(AgentView::ScopedScopeReview{review,..})=ui.view("owned")else{panic!("reuse scope");};
        assert!(ui.decide_scoped("owned",&review.id,ReviewDecision::Approve));
        let (id,read)=held_ui_skill_read(&mut ui,"skill_view").await;assert_eq!(read.name,CREATE_NAME);assert_eq!(read.body,CREATE_BODY);
        assert_eq!(f.calls(),5);assert!(ui.decide_scoped_tool("owned",&id,&read.id,ReviewDecision::Approve));
        let deadline=Instant::now()+Duration::from_secs(7);
        loop{
            if matches!(ui.view("owned"),Some(AgentView::Saved{..})){break;}
            assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(f.calls(),6);assert!(!inbox.blocked());
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_skill_create_controller_legacy_constructor_and_stale_initial_scope_refuse(){
        use crate::reviewed_agent_ui::{ReviewedAgentUi,SkillCreateReceiptInbox,AgentView};
        let f=Fixture::new().await;prepare_scoped_fixture(&f);
        let mut old=ReviewedAgentUi::open(f.home.clone()).unwrap();assert!(old.prepare("owned"));
        let Some(AgentView::Ready{id,..})=old.view("owned")else{panic!("ordinary Ready");};
        assert!(old.review_scoped_with_skill_create("owned",&id,"project-k",vec!["review/advisory".into()],
            "Skill create fixture".into(),false,None,CREATE_NAME.into()).is_none());
        drop(old);
        let inbox=SkillCreateReceiptInbox::default();
        let mut ui=ReviewedAgentUi::open_with_skill_receipts(f.home.clone(),inbox.clone()).unwrap();
        let scope=held_ui_skill_scope(&mut ui,&f,"Skill create fixture",false);
        let _=ui.view("other");
        assert!(ui.skill_create_scope_review("owned",&scope.id,None).is_none());
        assert!(!ui.decide_skill_create_scope("owned",&scope.id,ReviewDecision::Approve));
        assert!(!inbox.blocked());
        let scope=held_ui_skill_scope(&mut ui,&f,"Skill create fixture",false);
        nero_config::private_file::ensure_private_directory(&f.home.join("skills/category/NEW-REVIEW-GUIDE")).unwrap();
        assert!(ui.skill_create_scope_review("owned",&scope.id,None).is_none());
        assert!(!ui.decide_skill_create_scope("owned",&scope.id,ReviewDecision::Approve));
        assert!(!inbox.blocked());assert_eq!(f.calls(),0);
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_skill_create_controller_drop_joins_partial_cancel_denial_and_stale_receipts(){
        use crate::reviewed_agent_ui::{ReviewedAgentUi,SkillCreateReceiptInbox};
        for mode in 0..4{
            let f=Fixture::new().await;prepare_scoped_fixture(&f);
            let inbox=SkillCreateReceiptInbox::default();
            let mut ui=ReviewedAgentUi::open_with_skill_receipts(f.home.clone(),inbox.clone()).unwrap();
            let q=if mode==0{"Skill create fixture cancel-after-write"}else{"Skill create fixture"};
            let scope=held_ui_skill_scope(&mut ui,&f,q,false);
            assert!(ui.decide_skill_create_scope("owned",&scope.id,ReviewDecision::Approve));
            let pending=held_ui_skill_proposal(&mut ui,&scope.id).await;
            match mode{
                0=>{
                    assert!(ui.decide_scoped_skill_create("owned",&scope.id,&pending.id,ReviewDecision::Approve));
                    let deadline=Instant::now()+Duration::from_secs(7);
                    while f.calls()<2{assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;}
                },
                1=>assert!(ui.decide_scoped_skill_create("owned",&scope.id,&pending.id,ReviewDecision::Deny)),
                2=>{},
                _=>{
                    nero_config::private_file::ensure_private_directory(&f.home.join("skills/category/NEW-REVIEW-GUIDE")).unwrap();
                    assert!(!ui.decide_scoped_skill_create("owned",&scope.id,&pending.id,ReviewDecision::Approve));
                },
            }
            ui.leave_view();
            assert!(ui.scoped_skill_create_review("owned",&scope.id,None).is_none());
            assert!(!ui.decide_scoped_skill_create("owned",&scope.id,&pending.id,ReviewDecision::Approve));
            // No poll/receipt drain before Drop: exact held host worker joins
            // and transfers its historical outcome to the app-owned inbox.
            drop(ui);
            let receipt=inbox.projection(&f.home).expect("joined receipt survives controller retirement");
            let expected=if mode==0{SkillTerminalPublication::Saved}else{SkillTerminalPublication::NotPublished};
            assert!(receipt.publication==expected&&!receipt.chat_saved);
            assert!(inbox.blocked());
            assert_eq!(f.home.join("skills").join(CREATE_NAME).join("SKILL.md").exists(),mode==0);
            assert_eq!(f.calls(),if mode==0{2}else{1});
            let archived=f.home.parent().unwrap().join("former-profile");
            std::fs::rename(&f.home,&archived).unwrap();std::fs::create_dir(&f.home).unwrap();
            std::fs::set_permissions(&f.home,std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(inbox.projection(&f.home).is_none()&&!inbox.acknowledge(&f.home,&receipt.id));
            assert!(inbox.projection(&archived).is_none()&&!inbox.acknowledge(&archived,&receipt.id));
            assert!(inbox.blocked());
            std::fs::remove_dir(&f.home).unwrap();std::fs::rename(&archived,&f.home).unwrap();
            assert_eq!(inbox.projection(&f.home).unwrap().id,receipt.id);
            assert!(inbox.acknowledge(&f.home,&receipt.id));assert!(!inbox.blocked());
        }
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_listener_mutation_actual_routes_refuse_active_and_joined_skill_inbox(){
        use crate::reviewed_agent_ui::ReviewedAgentUi;
        use axum::{body::Body,extract::ConnectInfo,http::{Request,StatusCode}};
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        fn request(method:&str,path:&str,body:&str,native:bool)->Request<Body>{
            let mut req=Request::builder().method(method).uri(path);
            if native{
                req=req.header("Host","127.0.0.1:8080").header("Origin","http://127.0.0.1:8080")
                    .header("content-type","application/x-www-form-urlencoded")
                    .extension(ConnectInfo("127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap()));
            }else{req=req.header("content-type","application/json");}
            req.body(Body::from(body.to_owned())).unwrap()
        }
        async fn call(app:&Router,method:&str,path:&str,body:&str,native:bool)->(StatusCode,String){
            let res=app.clone().oneshot(request(method,path,body,native)).await.unwrap();
            let status=res.status();let body=res.into_body().collect().await.unwrap().to_bytes();
            (status,String::from_utf8(body.to_vec()).unwrap_or_default())
        }
        fn token(html:&str,field:&str)->String{
            let marker=format!("name=\"{field}\" value=\"");
            html.split_once(&marker).expect("review token").1.split('"').next().unwrap().into()
        }
        let f=Fixture::new().await;prepare_scoped_fixture(&f);enable_default(&f.home);
        let path=f.home.join("config.yaml");
        let mut loaded:GatewayConfig=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        loaded.home_dir=Some(f.home.to_string_lossy().into());
        nero_config::private_file::write_private_file(&path,serde_yaml::to_string(&loaded).unwrap().as_bytes()).unwrap();
        let state=crate::HttpServerState::build_for_listener(loaded).await.unwrap();
        let app=crate::router(state.clone());
        let before=std::fs::read(&path).unwrap();
        let skill_path=f.home.join("skills/review/advisory/SKILL.md");
        let old_skill=std::fs::read(&skill_path).unwrap();
        let old_env=std::fs::read(f.home.join(".env")).ok();
        let (_,html)=call(&app,"GET","/native/settings/model","",true).await;
        let intent=token(&html,"model_intent");
        let review_body=format!("model_intent={intent}&model_name=qwen3.5%3A0.8b&port=11434");
        let (status,html)=call(&app,"POST","/native/settings/model/review",&review_body,true).await;
        assert_eq!(status,StatusCode::OK,"setup review must be real");
        let save=token(&html,"model_save_token");
        let save_body=format!("model_save_token={save}");
        // Held test-only controller construction. No active create route.
        let mut ui=ReviewedAgentUi::for_listener_with_skill_receipts(f.home.clone(),&state.config,state.native_skill_receipts.clone()).unwrap();
        let scope=held_ui_skill_scope(&mut ui,&f,"Skill create fixture",true);
        assert!(ui.decide_skill_create_scope("owned",&scope.id,ReviewDecision::Approve));
        let _pending=held_ui_skill_proposal(&mut ui,&scope.id).await;assert_eq!(f.calls(),1);
        *state.native_reviewed_agent.lock().unwrap()=Some(ui);
        let fake_uuid=uuid::Uuid::new_v4().to_string();
        let rename=format!("rename_ticket={fake_uuid}&title=Changed");
        let approval=format!("review_id={fake_uuid}&decision=approve");
        let count_sessions=||{
            let (conn,_)=open_existing_http_db(&f.home,false).unwrap();
            conn.query_row("SELECT COUNT(*) FROM sessions",[],|r|r.get::<_,i64>(0)).unwrap()
        };
        let count_before=count_sessions();
        for joined in [false,true]{
            assert!(state.native_skill_receipts.blocked());
            for (method,route,body,native) in [
                ("PUT","/api/config",r#"{"config":{"model":"blocked-fixture"}}"#,false),
                ("PUT","/api/config/raw",r#"{"yaml_text":"model: blocked-fixture"}"#,false),
                ("PUT","/api/env",r#"{"key":"NERO_MUTATION_GATE_SYNTHETIC","value":"fixture"}"#,false),
                ("DELETE","/api/env",r#"{"key":"NERO_MUTATION_GATE_SYNTHETIC"}"#,false),
                ("PUT","/api/skills/toggle",r#"{"name":"review/advisory","enabled":false}"#,false),
                ("DELETE","/api/sessions/other","",false),
                ("POST","/api/cron/jobs",r#"{"name":"fixture","prompt":"fixture","schedule":"0 0 * * *"}"#,false),
                ("DELETE","/api/cron/jobs/fixture","",false),
                ("POST","/api/cron/jobs/fixture/pause","",false),
                ("POST","/api/cron/jobs/fixture/resume","",false),
                ("POST","/api/cron/jobs/fixture/trigger","",false),
                ("PUT","/api/dashboard/plugins",r#"{"plugins":[]}"#,false),
                ("POST","/api/dashboard/plugins/rescan","",false),
                ("PUT","/api/dashboard/theme",r#"{"name":"default"}"#,false),
                ("POST","/api/providers/oauth/fixture/start","",false),
                ("DELETE","/api/providers/oauth/fixture","",false),
                ("POST","/v1/sessions",r#"{"title":"New fixture"}"#,false),
                ("POST","/v1/sessions/other",r#"{"title":"Change fixture"}"#,false),
                ("DELETE","/v1/sessions/other","",false),
                ("POST","/native/chat/new","title=New+fixture",true),
                ("POST","/native/chat/other/rename",rename.as_str(),true),
                ("POST","/native/chat/other/approval",approval.as_str(),true),
                ("POST","/native/settings/model/review",review_body.as_str(),true),
                ("POST","/native/settings/model/save",save_body.as_str(),true),
            ]{
                let (status,_)=call(&app,method,route,body,native).await;
                assert_eq!(status,StatusCode::CONFLICT,"blocked mutation {method} {route}");
            }
            for route in ["/health","/v1/sessions","/api/sessions","/api/config/defaults","/api/skills"]{
                assert_eq!(call(&app,"GET",route,"",false).await.0,StatusCode::OK,"read-only {route}");
            }
            assert_eq!(std::fs::read(&path).unwrap(),before);
            assert_eq!(std::fs::read(&skill_path).unwrap(),old_skill);
            assert_eq!(std::fs::read(f.home.join(".env")).ok(),old_env);
            assert_eq!(count_sessions(),count_before);
            let other=snapshot_http_session(&f.home,"other").unwrap();
            assert_eq!(other.title.as_deref(),Some("Other"));
            assert!(!f.home.join("skills").join(CREATE_NAME).exists());
            assert!(crate::native_mode_admission::non_skill_dispatch_idle(&state));
            assert_eq!(f.calls(),1);
            if !joined{
                // Actual existing cancellation route is permitted under
                // the reservation. The receipt must still block ingress
                // after the durable session claim has gone away.
                let exit=format!("agent_id={}",scope.id);
                assert_eq!(call(&app,"POST","/native/chat/owned/agent/exit",&exit,true).await.0,StatusCode::SEE_OTHER);
                let deadline=Instant::now()+Duration::from_secs(7);
                loop{
                    let receipt=state.native_reviewed_agent.lock().unwrap().as_mut().unwrap().skill_receipt();
                    if let Some(receipt)=receipt{
                        assert!(receipt.publication==SkillTerminalPublication::NotPublished&&!receipt.chat_saved);break;
                    }
                    assert!(Instant::now()<deadline,"joined receipt");tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let (conn,_)=open_existing_http_db(&f.home,false).unwrap();
                assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get::<_,i64>(0)).unwrap(),0);
            }
        }
        let receipt=state.native_skill_receipts.projection(&f.home).unwrap();
        assert!(state.native_skill_receipts.acknowledge(&f.home,&receipt.id));
        assert!(!state.native_skill_receipts.blocked());
        assert_eq!(call(&app,"POST","/v1/sessions/other",r#"{"title":"After acknowledgement"}"#,false).await.0,StatusCode::OK);
        assert_eq!(snapshot_http_session(&f.home,"other").unwrap().title.as_deref(),Some("After acknowledgement"));
        assert_eq!(call(&app,"POST","/native/chat/new","title=After+acknowledgement",true).await.0,StatusCode::SEE_OTHER);
        assert_eq!(count_sessions(),count_before+1);assert_eq!(f.calls(),1);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn active_skill_create_browser_exact_two_approvals_receipt_partial_and_replay(){
        use axum::{body::Body,extract::ConnectInfo,http::{Request,StatusCode}};
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        async fn call_origin(app:&Router,method:&str,path:&str,form:&str,origin:&str)->(StatusCode,String){
            let req=Request::builder().method(method).uri(path).header("Host","127.0.0.1:8080")
                .header("Origin",origin).header("content-type","application/x-www-form-urlencoded")
                .extension(ConnectInfo("127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap()))
                .body(Body::from(form.to_owned())).unwrap();
            let res=app.clone().oneshot(req).await.unwrap();
            let status=res.status();let body=res.into_body().collect().await.unwrap().to_bytes();
            (status,String::from_utf8(body.to_vec()).unwrap())
        }
        async fn call(app:&Router,method:&str,path:&str,form:&str)->(StatusCode,String){
            call_origin(app,method,path,form,"http://127.0.0.1:8080").await
        }
        async fn wrong_origin(app:&Router,path:&str,form:&str){
            let (status,html)=call_origin(app,"POST",path,form,"http://127.0.0.1:9876").await;
            assert!(status==StatusCode::FORBIDDEN||status==StatusCode::UNAUTHORIZED,"wrong origin must refuse, got {status}");
            assert!(!html.contains(CREATE_NAME)&&!html.contains(CREATE_BODY));
        }
        fn token(html:&str,field:&str)->String{
            html.split_once(&format!("name=\"{field}\" value=\"")).expect("typed owner form").1.split('"').next().unwrap().into()
        }
        async fn wait(app:&Router,session:&str,marker:&str)->String{
            let path=format!("/native/chat/{session}");let deadline=Instant::now()+Duration::from_secs(10);
            loop{
                let (status,html)=call(app,"GET",&path,"").await;
                if status==StatusCode::OK&&html.contains(marker){return html;}
                assert!(Instant::now()<deadline,"waiting for {marker}; HTTP {status}");tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }
        // Existing actual loopback fixture drives distinct read and create
        // proposals. No API calls outside the synthetic fixture.
        for (question,approve_create,expected_calls,stale_scope) in [("Skill create fixture full",true,4,false),("Skill create fixture",false,1,false),("Skill create fixture partial",true,2,false),("Skill create fixture",false,0,true)]{
            let f=Fixture::new().await;prepare_scoped_fixture(&f);enable_default(&f.home);
            let config_path=f.home.join("config.yaml");
            let mut loaded:GatewayConfig=serde_yaml::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
            loaded.home_dir=Some(f.home.to_string_lossy().into());
            nero_config::private_file::write_private_file(&config_path,serde_yaml::to_string(&loaded).unwrap().as_bytes()).unwrap();
            let state=crate::HttpServerState::build_for_listener(loaded).await.unwrap();
            let app=crate::router(state.clone());let path=f.home.join("skills").join(CREATE_NAME).join("SKILL.md");
            let page=wait(&app,"owned","name=\"context_ticket\"").await;
            assert!(!page.contains("name=\"create_skill\""));assert_eq!(f.calls(),0);
            let context=token(&page,"context_ticket");
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/default-context",&format!("context_ticket={context}")).await.0,StatusCode::SEE_OTHER);
            let ready=wait(&app,"owned","name=\"create_skill\"").await;let id=token(&ready,"agent_id");
            let compose=format!("agent_id={id}&action=review&context=scope%3Aproject-k&skill_id=review%2Fadvisory&question={}&create_skill={CREATE_NAME}",question.replace(' ',"+"));
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/compose",&format!("{compose}&memory_write=memory")).await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/compose",&compose).await.0,StatusCode::SEE_OTHER);
            let scope=wait(&app,"owned","approve_skill_create_scope").await;
            assert!(scope.contains(CREATE_NAME));assert!(!scope.contains("Full proposed SKILL.md"));assert_eq!(f.calls(),0);assert!(!path.exists());
            let id=token(&scope,"agent_id");
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-decision",&format!("agent_id={id}&decision=approve_scoped")).await.0,StatusCode::CONFLICT);
            let start=format!("agent_id={id}&decision=approve_skill_create_scope");
            assert_eq!(call(&app,"POST","/native/chat/other/agent/skill-create-scope-decision",&start).await.0,StatusCode::CONFLICT);
            wrong_origin(&app,"/native/chat/owned/agent/skill-create-scope-decision",&start).await;
            assert_eq!(f.calls(),0);assert!(!path.exists()&&!state.native_skill_receipts.blocked());
            if stale_scope{
                // Navigation cancels/revokes the exact pre-dispatch scope.
                let _=call(&app,"GET","/native/chat/other","").await;
                assert_eq!(call(&app,"POST","/native/chat/owned/agent/skill-create-scope-decision",&start).await.0,StatusCode::CONFLICT);
                assert_eq!(f.calls(),0);assert!(!path.exists()&&!state.native_skill_receipts.blocked());
                continue;
            }

            assert_eq!(call(&app,"POST","/native/chat/owned/agent/skill-create-scope-decision",&start).await.0,StatusCode::SEE_OTHER);
            assert!(state.native_skill_receipts.blocked());
            assert_eq!(call(&app,"POST","/native/chat/new","title=Blocked+active+skill").await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/other/rename",&format!("rename_ticket={}&title=Blocked",uuid::Uuid::new_v4())).await.0,StatusCode::CONFLICT);
            assert_eq!(snapshot_http_session(&f.home,"other").unwrap().title.as_deref(),Some("Other"));
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/skill-create-scope-decision",&start).await.0,StatusCode::CONFLICT);
            if question.ends_with("full"){
                for expected in ["skill_view","read_file"]{
                    let html=wait(&app,"owned","approve_scoped_content").await;assert!(html.contains(expected));
                    let ri=token(&html,"review_id");
                    assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-tool-decision",&format!("agent_id={id}&review_id={ri}&decision=approve_scoped_content")).await.0,StatusCode::SEE_OTHER);
                }
            }
            let proposal=wait(&app,"owned","Full proposed SKILL.md").await;
            assert!(proposal.contains(CREATE_NAME)&&proposal.contains("approve_skill_create"));assert!(!path.exists());
            let ri=token(&proposal,"review_id");
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-tool-decision",&format!("agent_id={id}&review_id={ri}&decision=approve_scoped_content")).await.0,StatusCode::CONFLICT);
            let decision=if approve_create{"approve_skill_create"}else{"deny_skill_create"};
            let form=format!("agent_id={id}&review_id={ri}&decision={decision}");
            assert_eq!(call(&app,"POST","/native/chat/other/agent/scoped-skill-create-decision",&form).await.0,StatusCode::CONFLICT);
            wrong_origin(&app,"/native/chat/owned/agent/scoped-skill-create-decision",&form).await;
            assert!(!path.exists());assert_eq!(f.calls(),if question.ends_with("full"){3}else{1});
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-skill-create-decision",&form).await.0,StatusCode::SEE_OTHER);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-skill-create-decision",&form).await.0,StatusCode::CONFLICT);
            let receipt=wait(&app,"owned","Acknowledge skill outcome").await;
            assert!(receipt.contains(CREATE_NAME));assert!(receipt.contains(if question.ends_with("full"){"Chat completion confirmed."}else{"Chat completion not confirmed."}));assert!(state.native_skill_receipts.blocked());assert_eq!(path.exists(),approve_create);
            assert_eq!(f.calls(),expected_calls);
            let historical=wait(&app,"other","Acknowledge skill outcome").await;
            let ri=token(&historical,"receipt_id");assert!(historical.contains(CREATE_NAME));assert!(!historical.contains("name=\"default_ticket\""));
            assert_eq!(call(&app,"POST","/native/chat/new","title=Blocked+joined+skill").await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/other/rename",&format!("rename_ticket={}&title=Blocked",uuid::Uuid::new_v4())).await.0,StatusCode::CONFLICT);
            assert_eq!(snapshot_http_session(&f.home,"other").unwrap().title.as_deref(),Some("Other"));
            wrong_origin(&app,"/native/chat/other/agent/skill-receipt-ack",&format!("receipt_id={ri}")).await;
            assert!(state.native_skill_receipts.blocked());
            assert_eq!(call(&app,"POST","/native/chat/other/agent/skill-receipt-ack",&format!("receipt_id={ri}")).await.0,StatusCode::SEE_OTHER);
            assert_eq!(call(&app,"POST","/native/chat/other/agent/skill-receipt-ack",&format!("receipt_id={ri}")).await.0,StatusCode::CONFLICT);
            assert!(!state.native_skill_receipts.blocked());
        }
    }

    const PATCH_NAME:&str="patch-review-guide";
    const PATCH_BEFORE:&str="Confirm observed evidence.";
    const PATCH_AFTER:&str="Verify observed evidence.";
    const PATCH_DOC:&str="---\nname: patch-review-guide\ndescription: Reviewed local method.\nversion: v1\n---\n\n# Review\nConfirm observed evidence.\nKeep the source unchanged.";
    fn prepare_patch_fixture(f:&Fixture)->PathBuf{
        prepare_scoped_fixture(f);
        let dir=f.home.join("skills").join(PATCH_NAME);
        std::fs::create_dir(&dir).unwrap();std::fs::set_permissions(&dir,std::fs::Permissions::from_mode(0o700)).unwrap();
        let path=dir.join("SKILL.md");nero_config::private_file::write_private_file(&path,PATCH_DOC.as_bytes()).unwrap();
        path
    }
    async fn patch_review(host:&NativeReviewedAgentHost,id:&str)->ScopedSkillPatchReview{
        let deadline=Instant::now()+Duration::from_secs(7);
        loop{
            if let Some(review)=host.scoped_skill_patch_review("owned",id){return review;}
            assert!(Instant::now()<deadline,"patch review timeout");
            assert!(!matches!(host.poll("owned",id).unwrap_or_else(|_|panic!("poll")),ReviewedAgentStatus::Failed(_)));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_scoped_skill_patch_actual_read_then_exact_approval_saved_partial_and_refusals(){
        for (mode,question) in [(0,"Skill patch fixture success"),(1,"Skill patch fixture deny"),(2,"Skill patch fixture stale"),(3,"Skill patch fixture wrong-target"),(4,"Skill patch fixture wrong-revision"),(5,"Skill patch fixture early"),(6,"Skill patch fixture cancel") ]{
            let f=Fixture::new().await;let path=prepare_patch_fixture(&f);let host=f.open();
            let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
            let intent=host.issue_scoped_with_skill_patch("owned","project-k",vec![PATCH_NAME.into()],question.into(),false,None,PATCH_NAME.into()).unwrap_or_else(|_|panic!("held exact patch scope"));
            assert_eq!(intent.patch_skill.as_deref(),Some(PATCH_NAME));assert!(intent.patch_revision.is_some()&&intent.create_skill.is_none()&&intent.write_target.is_none());
            assert!(!host.decide_scoped("owned",&intent.id,ReviewDecision::Approve).is_ok());
            assert!(!host.decide_scoped_skill_create_scope("owned",&intent.id,ReviewDecision::Approve).is_ok());
            assert_eq!(f.calls(),0);assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_DOC);
            assert!(host.decide_scoped_skill_patch_scope("owned",&intent.id,ReviewDecision::Approve).is_ok());
            assert!(host.decide_scoped_skill_patch_scope("owned",&intent.id,ReviewDecision::Approve).is_err());
            if mode!=5{
                let read=scoped_review(&host,&intent.id).await;
                assert_eq!(read.name,PATCH_NAME);assert!(read.body.contains(PATCH_BEFORE));assert_eq!(Some(read.revision.as_str()),intent.patch_revision.as_deref());
                assert_eq!(f.calls(),1);assert!(!host.decide_scoped_skill_patch("owned",&intent.id,&read.id,ReviewDecision::Approve));
                assert!(host.decide_scoped_tool("owned",&intent.id,&read.id,ReviewDecision::Approve));
            }
            if matches!(mode,0|1|2|6){
                let review=patch_review(&host,&intent.id).await;
                assert_eq!(review.before,PATCH_DOC);assert_eq!(review.after,PATCH_DOC.replace(PATCH_BEFORE,PATCH_AFTER));
                assert_eq!(review.old_literal,PATCH_BEFORE);assert_eq!(review.new_literal,PATCH_AFTER);
                assert_eq!(f.calls(),2);assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_DOC);
                assert!(host.scoped_skill_patch_review_current("owned",&intent.id,&review.id,Some(&snapshot)));
                assert!(!host.decide_scoped_skill_create("owned",&intent.id,&review.id,ReviewDecision::Approve));
                assert!(!host.decide_scoped_tool("owned",&intent.id,&review.id,ReviewDecision::Approve));
                assert!(!host.decide_scoped_skill_patch("other",&intent.id,&review.id,ReviewDecision::Approve));
                match mode{
                    0=>{assert!(host.decide_scoped_skill_patch("owned",&intent.id,&review.id,ReviewDecision::Approve));assert!(!host.decide_scoped_skill_patch("owned",&intent.id,&review.id,ReviewDecision::Approve));},
                    1=>assert!(host.decide_scoped_skill_patch("owned",&intent.id,&review.id,ReviewDecision::Deny)),
                    2=>{nero_config::private_file::write_private_file(&path,PATCH_DOC.as_bytes()).unwrap();assert!(!host.decide_scoped_skill_patch("owned",&intent.id,&review.id,ReviewDecision::Approve));},
                    _=>{assert!(host.cancel("owned",&intent.id));assert!(!host.decide_scoped_skill_patch("owned",&intent.id,&review.id,ReviewDecision::Approve));},
                }
            }
            let terminal=finish(&host,&intent.id).await;
            assert!(matches!(terminal,ReviewedAgentStatus::Failed(_)));
            assert!(host.take_scoped_skill_receipt("owned",&intent.id).is_none());
            let receipt=host.take_scoped_skill_patch_receipt("owned",&intent.id).expect("joined exact patch outcome");
            let projection=receipt.for_profile(&f.home).unwrap();
            assert!(projection.publication==if mode==0{SkillTerminalPublication::Saved}else{SkillTerminalPublication::NotPublished});
            assert!(!projection.chat_saved);assert_eq!(projection.name,PATCH_NAME);
            assert_eq!(std::fs::read_to_string(&path).unwrap(),if mode==0{PATCH_DOC.replace(PATCH_BEFORE,PATCH_AFTER)}else{PATCH_DOC.into()});
            assert_eq!(f.calls(),if mode==5{1}else{2});
            assert!(!path.parent().unwrap().join(".catalog").exists());
            assert!(host.take_scoped_skill_patch_receipt("owned",&intent.id).is_none());
            assert_eq!(snapshot_http_session(&f.home,"owned").unwrap().revision,snapshot.revision,"no raw patch or claimed chat completion persisted");
        }
    }

    fn held_patch_controller_scope(ui:&mut crate::reviewed_agent_ui::ReviewedAgentUi,f:&Fixture)->Arc<ReviewedScopedIntent>{
        use crate::reviewed_agent_ui::{AgentView,HeldSkillPatchView};
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let details=ui.default_context_entry("owned",&snapshot).expect("explicit Details");
        assert!(ui.open_default_context_entry("owned",&details,&snapshot));
        let Some(AgentView::Ready{id,..})=ui.view("owned")else{panic!("Ready");};
        let scope=ui.review_scoped_with_skill_patch("owned",&id,"project-k",vec![PATCH_NAME.into()],"Skill patch fixture success".into(),false,None,PATCH_NAME.into()).expect("held scope");
        assert!(matches!(ui.view("owned"),Some(AgentView::ScopedSkillPatchScopeReview{review,..}) if review.id==scope.id),"distinct typed patch card only");
        assert!(matches!(ui.skill_patch_view("owned"),Some(HeldSkillPatchView::Scope{review,..}) if review.id==scope.id));
        assert!(ui.skill_patch_scope_review("owned",&scope.id,Some(&snapshot)).is_some());
        assert!(!ui.scoped_review_current("owned",&scope.id,Some(&snapshot)));
        assert!(ui.skill_create_scope_review("owned",&scope.id,Some(&snapshot)).is_none());
        scope
    }
    async fn held_ui_patch_proposal(ui:&mut crate::reviewed_agent_ui::ReviewedAgentUi,id:&str)->ScopedSkillPatchReview{
        use crate::reviewed_agent_ui::HeldSkillPatchView;
        let deadline=Instant::now()+Duration::from_secs(7);
        loop{
            if let Some(HeldSkillPatchView::Proposal{id:actual,review,..})=ui.skill_patch_view("owned"){
                assert_eq!(actual,id);return review;
            }
            assert!(Instant::now()<deadline,"held patch proposal timeout");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_skill_patch_controller_shared_inbox_typed_partial_drop_and_profile_ack(){
        use crate::reviewed_agent_ui::{ReviewedAgentUi,SkillCreateReceiptInbox,AgentView};
        for mode in 0..4{
            let f=Fixture::new().await;let path=prepare_patch_fixture(&f);let other=f.prepare_memory();enable_default(&f.home);
            let inbox=SkillCreateReceiptInbox::default();
            let mut legacy=ReviewedAgentUi::open(f.home.clone()).unwrap();
            let snap=snapshot_http_session(&f.home,"owned").unwrap();
            let details=legacy.default_context_entry("owned",&snap).unwrap();assert!(legacy.open_default_context_entry("owned",&details,&snap));
            let Some(AgentView::Ready{id,..})=legacy.view("owned")else{panic!("legacy Ready");};
            assert!(legacy.review_scoped_with_skill_patch("owned",&id,"project-k",vec![PATCH_NAME.into()],"Legacy must refuse".into(),false,None,PATCH_NAME.into()).is_none());
            drop(legacy);
            let mut ui=ReviewedAgentUi::open_with_skill_receipts(f.home.clone(),inbox.clone()).unwrap();
            let scope=held_patch_controller_scope(&mut ui,&f);
            let mut create=ReviewedAgentUi::open_with_skill_receipts(f.home.clone(),inbox.clone()).unwrap();
            let create_scope=held_ui_skill_scope(&mut create,&f,"Skill create fixture",true);
            assert!(!inbox.blocked());assert_eq!(f.calls(),0);
            assert!(!ui.decide_skill_create_scope("owned",&scope.id,ReviewDecision::Approve));
            assert!(!ui.decide_scoped("owned",&scope.id,ReviewDecision::Approve));
            if mode==2{
                assert!(create.decide_skill_create_scope("owned",&create_scope.id,ReviewDecision::Approve));
                let _=held_ui_skill_proposal(&mut create,&create_scope.id).await;
                assert!(inbox.blocked());assert!(!ui.decide_skill_patch_scope("owned",&scope.id,ReviewDecision::Approve));
                drop(ui);drop(create);
                let receipt=inbox.projection(&f.home).unwrap();
                assert!(receipt.publication==SkillTerminalPublication::NotPublished&&!receipt.chat_saved);
                assert!(inbox.patch_projection(&f.home).is_none());assert!(!inbox.acknowledge_patch(&f.home,&receipt.id));
                assert!(inbox.acknowledge(&f.home,&receipt.id));assert!(!inbox.blocked());assert_eq!(f.calls(),1);
                assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_DOC);continue;
            }
            assert!(ui.decide_skill_patch_scope("owned",&scope.id,ReviewDecision::Approve));
            assert!(ui.owns_active_skill_patch("owned",&scope.id));assert!(!ui.owns_active_skill_create("owned",&scope.id));assert!(inbox.blocked());
            assert!(!create.decide_skill_create_scope("owned",&create_scope.id,ReviewDecision::Approve));drop(create);
            let (id,read)=held_ui_skill_read(&mut ui,"skill_view").await;assert_eq!(id,scope.id);assert_eq!(read.name,PATCH_NAME);
            assert!(!ui.decide_scoped_skill_patch("owned",&id,&read.id,ReviewDecision::Approve));
            assert!(ui.decide_scoped_tool("owned",&id,&read.id,ReviewDecision::Approve));
            let proposal=held_ui_patch_proposal(&mut ui,&scope.id).await;
            assert_eq!(proposal.before,PATCH_DOC);assert_eq!(proposal.after,PATCH_DOC.replace(PATCH_BEFORE,PATCH_AFTER));
            assert_eq!(f.calls(),2);assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_DOC);
            assert!(!ui.decide_scoped_skill_create("owned",&id,&proposal.id,ReviewDecision::Approve));
            assert!(!ui.decide_scoped_tool("owned",&id,&proposal.id,ReviewDecision::Approve));
            assert!(!ui.decide_scoped_skill_patch("owned",&id,"wrong-review",ReviewDecision::Approve));
            assert!(ui.scoped_skill_patch_review_current("owned",&id,&proposal.id,Some(&snap)));
            if mode==3{
                // Direct retirement while the broker is awaiting the
                // exact patch decision must cancel, join and transfer.
                drop(ui);let receipt=inbox.patch_projection(&f.home).expect("joined patch receipt on Drop");
                assert!(receipt.publication==SkillTerminalPublication::NotPublished&&!receipt.chat_saved);
                assert!(inbox.projection(&f.home).is_none());assert!(!inbox.acknowledge(&f.home,&receipt.id));
                assert!(inbox.acknowledge_patch(&f.home,&receipt.id));assert!(!inbox.blocked());
                assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_DOC);assert_eq!(f.calls(),2);continue;
            }
            if mode==0{
                assert!(ui.decide_scoped_skill_patch("owned",&id,&proposal.id,ReviewDecision::Approve));
                let deadline=Instant::now()+Duration::from_secs(7);
                loop{if ui.skill_patch_receipt().is_some(){break;}assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;}
            }else{
                // Same-byte physical replacement invalidates the review and
                // wakes the pending worker; do not wait for approval TTL.
                nero_config::private_file::write_private_file(&path,PATCH_DOC.as_bytes()).unwrap();
                assert!(!ui.decide_scoped_skill_patch("owned",&id,&proposal.id,ReviewDecision::Approve));
                let deadline=Instant::now()+Duration::from_secs(7);
                loop{if ui.skill_patch_receipt().is_some(){break;}assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;}
            }
            assert!(ui.skill_receipt().is_none());assert!(ui.has_pending_write_receipt());
            let receipt=ui.skill_patch_receipt().unwrap();
            assert!(!receipt.chat_saved&&receipt.publication==if mode==0{SkillTerminalPublication::Saved}else{SkillTerminalPublication::NotPublished});
            assert!(!ui.acknowledge_skill_receipt(&receipt.id));
            assert!(!ui.decide_scoped_skill_patch("owned",&id,&proposal.id,ReviewDecision::Approve));
            ui.leave_view();drop(ui);
            let foreign=ReviewedAgentUi::open_with_skill_receipts(other.clone(),inbox.clone()).unwrap();
            assert!(foreign.has_mode());drop(foreign);
            assert!(inbox.patch_projection(&other).is_none());assert!(!inbox.acknowledge_patch(&other,&receipt.id));
            let archived=f.home.with_file_name("archived-profile");
            std::fs::rename(&f.home,&archived).unwrap();std::fs::create_dir(&f.home).unwrap();std::fs::set_permissions(&f.home,std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(inbox.patch_projection(&f.home).is_none()&&!inbox.acknowledge_patch(&f.home,&receipt.id));assert!(inbox.blocked());
            std::fs::remove_dir(&f.home).unwrap();std::fs::rename(&archived,&f.home).unwrap();
            let mut reopened=ReviewedAgentUi::open_with_skill_receipts(f.home.clone(),inbox.clone()).unwrap();
            assert_eq!(reopened.skill_patch_receipt().unwrap().id,receipt.id);assert!(reopened.acknowledge_skill_patch_receipt(&receipt.id));
            assert!(!reopened.acknowledge_skill_patch_receipt(&receipt.id)&&!inbox.blocked());
            assert_eq!(f.calls(),2);assert_eq!(std::fs::read_to_string(&path).unwrap(),if mode==0{PATCH_DOC.replace(PATCH_BEFORE,PATCH_AFTER)}else{PATCH_DOC.into()});
        }
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn active_skill_patch_browser_exact_read_review_partial_stale_and_origin_ack(){
        use axum::{body::Body,extract::ConnectInfo,http::{Request,StatusCode}};
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        async fn call_origin(app:&Router,method:&str,path:&str,form:&str,origin:&str)->(StatusCode,String){
            let req=Request::builder().method(method).uri(path).header("Host","127.0.0.1:8080")
                .header("Origin",origin).header("content-type","application/x-www-form-urlencoded")
                .extension(ConnectInfo("127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap()))
                .body(Body::from(form.to_owned())).unwrap();
            let res=app.clone().oneshot(req).await.unwrap();
            let status=res.status();let body=res.into_body().collect().await.unwrap().to_bytes();
            (status,String::from_utf8(body.to_vec()).unwrap())
        }
        async fn call(app:&Router,method:&str,path:&str,form:&str)->(StatusCode,String){
            call_origin(app,method,path,form,"http://127.0.0.1:8080").await
        }
        async fn wrong_origin(app:&Router,path:&str,form:&str){
            let (status,html)=call_origin(app,"POST",path,form,"http://127.0.0.1:9876").await;
            assert_eq!(status,StatusCode::FORBIDDEN);assert!(!html.contains(PATCH_NAME)&&!html.contains(PATCH_BEFORE)&&!html.contains(PATCH_AFTER));
        }
        fn token(html:&str,field:&str)->String{
            html.split_once(&format!("name=\"{field}\" value=\"")).expect("typed owner form").1.split('"').next().unwrap().into()
        }
        async fn wait(app:&Router,session:&str,marker:&str)->String{
            let path=format!("/native/chat/{session}");let deadline=Instant::now()+Duration::from_secs(10);
            loop{
                let (status,html)=call(app,"GET",&path,"").await;
                if status==StatusCode::OK&&html.contains(marker){return html;}
                assert!(Instant::now()<deadline,"waiting for {marker}; HTTP {status}");tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }
        for mode in 0..5{
            let f=Fixture::new().await;let path=prepare_patch_fixture(&f);enable_default(&f.home);
            let config_path=f.home.join("config.yaml");
            let mut loaded:GatewayConfig=serde_yaml::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
            loaded.home_dir=Some(f.home.to_string_lossy().into());
            nero_config::private_file::write_private_file(&config_path,serde_yaml::to_string(&loaded).unwrap().as_bytes()).unwrap();
            let state=crate::HttpServerState::build_for_listener(loaded).await.unwrap();let app=crate::router(state.clone());
            let initial=snapshot_http_session(&f.home,"owned").unwrap();
            let page=wait(&app,"owned","name=\"context_ticket\"").await;assert!(!page.contains("name=\"improve_skill\""));
            let context=token(&page,"context_ticket");
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/default-context",&format!("context_ticket={context}")).await.0,StatusCode::SEE_OTHER);
            let ready=wait(&app,"owned","name=\"improve_skill\"").await;let id=token(&ready,"agent_id");
            let question=if mode==4{"Skill+patch+fixture+no-proposal"}else{"Skill+patch+fixture+success"};
            let compose=format!("agent_id={id}&action=review&context=scope%3Aproject-k&skill_id={PATCH_NAME}&question={question}&improve_skill=selected");
            for extra in ["&create_skill=new-review-guide","&memory_write=memory"]{
                assert_eq!(call(&app,"POST","/native/chat/owned/agent/compose",&format!("{compose}{extra}")).await.0,StatusCode::CONFLICT);
            }
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/compose",&compose).await.0,StatusCode::SEE_OTHER);
            let scope=wait(&app,"owned","approve_skill_patch_scope").await;
            assert!(scope.contains(PATCH_NAME));assert!(!scope.contains(PATCH_BEFORE)&&!scope.contains(PATCH_AFTER));assert_eq!(f.calls(),0);
            assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_DOC);
            let id=token(&scope,"agent_id");
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-decision",&format!("agent_id={id}&decision=approve_scoped")).await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/skill-create-scope-decision",&format!("agent_id={id}&decision=approve_skill_create_scope")).await.0,StatusCode::CONFLICT);
            let start=format!("agent_id={id}&decision=approve_skill_patch_scope");
            wrong_origin(&app,"/native/chat/owned/agent/skill-patch-scope-decision",&start).await;
            assert_eq!(f.calls(),0);
            if mode==3{
                let _=call(&app,"GET","/native/chat/other","").await;
                assert_eq!(call(&app,"POST","/native/chat/owned/agent/skill-patch-scope-decision",&start).await.0,StatusCode::CONFLICT);
                assert_eq!(f.calls(),0);assert!(!state.native_skill_receipts.blocked());continue;
            }
            assert_eq!(call(&app,"POST","/native/chat/other/agent/skill-patch-scope-decision",&start).await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/skill-patch-scope-decision",&start).await.0,StatusCode::SEE_OTHER);
            assert!(state.native_skill_receipts.blocked());
            if mode==4{
                let joined=wait(&app,"owned","Acknowledge skill enhancement outcome").await;
                assert!(joined.contains("No skill enhancement was published.")&&joined.contains("Chat completion confirmed."));
                assert!(joined.contains("No enhancement needed; reviewed task only."));
                assert!(!joined.contains("Chat not completed.")&&!joined.contains("name=\"default_ticket\""));
                let rows=snapshot_http_session(&f.home,"owned").unwrap().messages;
                assert_eq!(rows.len(),initial.messages.len()+2);
                assert_eq!(rows[rows.len()-2].content.as_deref(),Some("Skill patch fixture no-proposal"));
                assert_eq!(rows[rows.len()-1].content.as_deref(),Some("No enhancement needed; reviewed task only."));
                assert_eq!(f.calls(),1);assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_DOC);
                let receipt=state.native_skill_receipts.patch_projection(&f.home).unwrap();
                assert!(receipt.chat_saved&&receipt.publication==SkillTerminalPublication::NotPublished);
                assert!(state.native_skill_receipts.projection(&f.home).is_none());
                let historical=wait(&app,"other","Acknowledge skill enhancement outcome").await;
                let ri=token(&historical,"receipt_id");assert_eq!(ri,receipt.id);
                let ack=format!("receipt_id={ri}");
                assert_eq!(call(&app,"POST","/native/chat/other/agent/skill-receipt-ack",&ack).await.0,StatusCode::CONFLICT);
                wrong_origin(&app,"/native/chat/other/agent/skill-patch-receipt-ack",&ack).await;
                assert!(state.native_skill_receipts.blocked());
                assert_eq!(call(&app,"POST","/native/chat/other/agent/skill-patch-receipt-ack",&ack).await.0,StatusCode::SEE_OTHER);
                assert_eq!(call(&app,"POST","/native/chat/other/agent/skill-patch-receipt-ack",&ack).await.0,StatusCode::CONFLICT);
                assert!(!state.native_skill_receipts.blocked());assert_eq!(f.calls(),1);
                assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_DOC);continue;
            }
            let read=wait(&app,"owned","approve_scoped_content").await;assert!(read.contains(PATCH_BEFORE));assert!(!read.contains(PATCH_AFTER));assert_eq!(f.calls(),1);
            let ri=token(&read,"review_id");
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-skill-patch-decision",&format!("agent_id={id}&review_id={ri}&decision=approve_skill_patch")).await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-tool-decision",&format!("agent_id={id}&review_id={ri}&decision=approve_scoped_content")).await.0,StatusCode::SEE_OTHER);
            let proposal=wait(&app,"owned","Full candidate SKILL.md").await;
            assert!(proposal.contains("Full original SKILL.md")&&proposal.contains(PATCH_BEFORE)&&proposal.contains(PATCH_AFTER)&&proposal.contains("Candidate revision"));
            assert_eq!(f.calls(),2);assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_DOC);
            let ri=token(&proposal,"review_id");
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-skill-create-decision",&format!("agent_id={id}&review_id={ri}&decision=approve_skill_create")).await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-tool-decision",&format!("agent_id={id}&review_id={ri}&decision=approve_scoped_content")).await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/new","title=Blocked+active+patch").await.0,StatusCode::CONFLICT);
            let decision=if mode==1{"deny_skill_patch"}else{"approve_skill_patch"};
            let form=format!("agent_id={id}&review_id={ri}&decision={decision}");
            wrong_origin(&app,"/native/chat/owned/agent/scoped-skill-patch-decision",&form).await;assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_DOC);
            if mode==2{nero_config::private_file::write_private_file(&path,PATCH_DOC.as_bytes()).unwrap();}
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-skill-patch-decision",&form).await.0,if mode==2{StatusCode::CONFLICT}else{StatusCode::SEE_OTHER});
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-skill-patch-decision",&form).await.0,StatusCode::CONFLICT);
            let _joined=wait(&app,"owned","Acknowledge skill enhancement outcome").await;
            let historical=wait(&app,"other","Acknowledge skill enhancement outcome").await;
            assert!(historical.contains(if mode==0{"Skill enhancement saved."}else{"No skill enhancement was published."}));assert!(historical.contains("Chat not completed."));
            assert!(!historical.contains(PATCH_BEFORE)&&!historical.contains(PATCH_AFTER)&&!historical.contains("name=\"default_ticket\""));
            assert!(state.native_skill_receipts.blocked());assert!(state.native_skill_receipts.projection(&f.home).is_none());
            assert_eq!(call(&app,"POST","/native/chat/new","title=Blocked+joined+patch").await.0,StatusCode::CONFLICT);
            let ri=token(&historical,"receipt_id");let ack=format!("receipt_id={ri}");
            assert_eq!(call(&app,"POST","/native/chat/other/agent/skill-receipt-ack",&ack).await.0,StatusCode::CONFLICT);
            wrong_origin(&app,"/native/chat/other/agent/skill-patch-receipt-ack",&ack).await;
            // Same-path profile replacement cannot acknowledge original.
            let archived=f.home.with_file_name("archived-patch-profile");std::fs::rename(&f.home,&archived).unwrap();
            std::fs::create_dir(&f.home).unwrap();std::fs::set_permissions(&f.home,std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(state.native_skill_receipts.patch_projection(&f.home).is_none());assert!(!state.native_skill_receipts.acknowledge_patch(&f.home,&ri));assert!(state.native_skill_receipts.blocked());
            std::fs::remove_dir(&f.home).unwrap();std::fs::rename(&archived,&f.home).unwrap();
            assert_eq!(call(&app,"POST","/native/chat/other/agent/skill-patch-receipt-ack",&ack).await.0,StatusCode::SEE_OTHER);
            assert_eq!(call(&app,"POST","/native/chat/other/agent/skill-patch-receipt-ack",&ack).await.0,StatusCode::CONFLICT);
            assert!(!state.native_skill_receipts.blocked());assert_eq!(f.calls(),2);
            assert_eq!(snapshot_http_session(&f.home,"owned").unwrap().revision,initial.revision);
            assert_eq!(std::fs::read_to_string(&path).unwrap(),if mode==0{PATCH_DOC.replace(PATCH_BEFORE,PATCH_AFTER)}else{PATCH_DOC.into()});
        }
    }

    const WRITE_ENTRY:&str="Use verified owner access evidence in future.";
    async fn memory_write_review(host:&NativeReviewedAgentHost,id:&str)->ScopedMemoryWriteReview{
        let until=Instant::now()+Duration::from_secs(7);
        loop{
            if let Some(review)=host.scoped_memory_write_review("owned",id){return review;}
            assert!(Instant::now()<until,"memory write review timed out");
            assert!(!matches!(host.poll("owned",id).unwrap_or_else(|_|panic!("poll")),ReviewedAgentStatus::Failed(_)));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    fn begin_memory_write(host:&NativeReviewedAgentHost,question:&str,read:Option<nero_config::curated_memory::Target>)->ReviewedScopedIntent{
        use nero_config::curated_memory::Target;
        let i=host.issue_scoped_with_memory_add("owned","project-k",vec!["review/advisory".into()],question.into(),false,read,Target::Memory)
            .unwrap_or_else(|_|panic!("memory proposal intent"));
        assert_eq!(i.write_target,Some(Target::Memory));
        assert!(i.write_revision.is_some());
        assert!(host.decide_scoped("owned",&i.id,ReviewDecision::Approve).is_ok());
        i
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn actual_scoped_agent_adds_memory_only_after_distinct_owner_decision_with_real_read_tools(){
        use nero_config::curated_memory::{CuratedMemory,Target};
        let f=Fixture::new().await;prepare_scoped_fixture(&f);let other=f.prepare_memory();
        let host=f.open();
        assert!(host.issue_scoped_with_memory_add("owned","project-k",vec!["review/advisory".into()],"Refuse same read and write".into(),false,Some(Target::Memory),Target::Memory).is_err());
        let baseline=CuratedMemory::new(f.home.clone()).reviewed_snapshot(Target::Memory).unwrap();
        let i=begin_memory_write(&host,"Memory write fixture full",Some(Target::User));
        assert_eq!(i.memory.as_ref().unwrap().body,USER_CONTEXT);
        for expected in ["skill_view","read_file"]{
            let read=scoped_review(&host,&i.id).await;assert_eq!(read.tool,expected);
            assert!(!host.decide_scoped_memory_write("owned",&i.id,&read.id,ReviewDecision::Approve));
            assert!(host.decide_scoped_tool("owned",&i.id,&read.id,ReviewDecision::Approve));
        }
        let write=memory_write_review(&host,&i.id).await;
        let owned=snapshot_http_session(&f.home,"owned").unwrap();
        let other_scope=snapshot_http_session(&f.home,"other").unwrap();
        assert!(host.scoped_memory_write_review_current("owned",&i.id,&write.id,Some(&owned)));
        assert!(!host.scoped_memory_write_review_current("owned",&i.id,&write.id,Some(&other_scope)));
        assert!(!host.scoped_memory_write_review_current("owned",&i.id,"wrong-review",Some(&owned)));
        assert!(!host.decide_scoped_memory_write("owned",&i.id,"wrong-review",ReviewDecision::Approve));
        assert!(host.scoped_memory_write_review_current("owned",&i.id,&write.id,Some(&owned)));
        assert!(host.take_scoped_memory_receipt("owned",&i.id).is_none());
        assert_eq!(f.calls(),3);
        assert!(baseline==CuratedMemory::new(f.home.clone()).reviewed_snapshot(Target::Memory).unwrap());
        assert_eq!(write.target,Target::Memory);assert_eq!(write.entry,WRITE_ENTRY);
        assert!(host.scoped_memory_outcome("owned",&i.id).is_none());
        assert!(!host.decide("owned",&i.id,&write.id,ReviewDecision::Approve));
        assert!(!host.decide_scoped_tool("owned",&i.id,&write.id,ReviewDecision::Approve));
        assert!(!host.decide_scoped_memory_write("other",&i.id,&write.id,ReviewDecision::Approve));
        assert!(host.decide_scoped_memory_write("owned",&i.id,&write.id,ReviewDecision::Approve));
        assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Saved{message_count:8}));
        assert_eq!(f.calls(),4);
        let outcome=host.scoped_memory_outcome("owned",&i.id).unwrap();
        assert!(outcome.target==Target::Memory&&outcome.publication==MemoryWritePublication::Saved&&outcome.chat_saved);
        assert!(host.issue("owned").is_err(),"undrained terminal receipt cannot be discarded");
        assert!(host.take_scoped_memory_receipt("other",&i.id).is_none());
        let receipt=host.take_scoped_memory_receipt("owned",&i.id).expect("joined saved receipt");
        let projection=receipt.for_profile(&f.home).expect("original physical profile");
        assert!(projection.target==Target::Memory&&projection.publication==MemoryTerminalPublication::Saved&&projection.chat_saved);
        assert!(receipt.for_profile(&other).is_none());
        assert!(host.take_scoped_memory_receipt("owned",&i.id).is_none());
        assert!(!host.decide_scoped_memory_write("owned",&i.id,&write.id,ReviewDecision::Approve));
        let reopened=CuratedMemory::new(f.home.clone());
        assert!(reopened.reviewed_snapshot(Target::Memory).unwrap().body().contains(WRITE_ENTRY));
        assert_eq!(reopened.reviewed_snapshot(Target::User).unwrap().body(),USER_CONTEXT);
        assert_eq!(CuratedMemory::new(other).reviewed_snapshot(Target::Memory).unwrap().body(),"OTHER_PROFILE_MEMORY");
        let rows=snapshot_http_session(&f.home,"owned").unwrap().messages;
        assert_eq!(rows.len(),8);
        assert!(rows.iter().all(|m|!m.content.as_deref().unwrap_or("").contains(WRITE_ENTRY)&&!m.tool_calls.as_deref().unwrap_or("").contains(WRITE_ENTRY)&&!m.content.as_deref().unwrap_or("").contains(USER_CONTEXT)));
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn scoped_memory_write_denial_stale_cancel_invalid_and_replay_do_not_publish(){
        use nero_config::curated_memory::{CuratedMemory,Target,Edit};
        for mode in 0..6{
            let f=Fixture::new().await;prepare_scoped_fixture(&f);let _other=f.prepare_memory();
            let host=f.open();let store=CuratedMemory::new(f.home.clone());
            let q=match mode{3=>"Memory write fixture wrong-target",4=>"Memory write fixture unsafe",5=>"Memory write fixture replace",_=>"Memory write fixture"};
            let i=begin_memory_write(&host,q,None);
            if mode<3{
                let write=memory_write_review(&host,&i.id).await;
                assert!(!store.reviewed_snapshot(Target::Memory).unwrap().body().contains(WRITE_ENTRY));
                match mode{
                    0=>{assert!(host.decide_scoped_memory_write("owned",&i.id,&write.id,ReviewDecision::Deny));},
                    1=>{assert!(host.cancel("owned",&i.id));},
                    _=>{store.edit(Target::Memory,Edit::Add("Changed before owner decision")).unwrap();
                        assert!(!host.decide_scoped_memory_write("owned",&i.id,&write.id,ReviewDecision::Approve));}
                }
                assert!(!host.decide_scoped_memory_write("owned",&i.id,&write.id,ReviewDecision::Approve));
            }
            assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Failed(_)));
            assert_eq!(f.calls(),1);
            assert!(!store.reviewed_snapshot(Target::Memory).unwrap().body().contains(WRITE_ENTRY));
            assert!(host.scoped_memory_outcome("owned",&i.id).is_none());
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn scoped_memory_write_durable_partial_outcome_when_chat_fails_or_cancelled_after_publication(){
        use nero_config::curated_memory::{CuratedMemory,Target};
        for cancel in [false,true]{
            let f=Fixture::new().await;prepare_scoped_fixture(&f);let _other=f.prepare_memory();
            let host=f.open();let q=if cancel{"Memory write fixture cancel-after-write"}else{"Memory write fixture partial"};
            let i=begin_memory_write(&host,q,None);
            let write=memory_write_review(&host,&i.id).await;
            assert!(host.decide_scoped_memory_write("owned",&i.id,&write.id,ReviewDecision::Approve));
            if cancel{
                let until=Instant::now()+Duration::from_secs(7);
                while f.calls()<2{assert!(Instant::now()<until);tokio::time::sleep(Duration::from_millis(10)).await;}
                assert!(host.cancel("owned",&i.id));
            }
            assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Failed(_)));
            assert_eq!(f.calls(),2);
            let outcome=host.scoped_memory_outcome("owned",&i.id).unwrap();
            assert!(outcome.publication==MemoryWritePublication::Saved&&!outcome.chat_saved);
            let receipt=host.take_scoped_memory_receipt("owned",&i.id).expect("joined partial receipt");
            let status=receipt.for_profile(&f.home).unwrap();
            assert!(status.publication==MemoryTerminalPublication::Saved&&!status.chat_saved);
            assert!(CuratedMemory::new(f.home.clone()).reviewed_snapshot(Target::Memory).unwrap().body().contains(WRITE_ENTRY));
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
            assert!(!host.decide_scoped_memory_write("owned",&i.id,&write.id,ReviewDecision::Approve));
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn scoped_memory_terminal_receipt_survives_hidden_cancel_and_shutdown_binds_profile(){
        use nero_config::curated_memory::{CuratedMemory,Target};
        let f=Fixture::new().await;prepare_scoped_fixture(&f);let other=f.prepare_memory();
        let host=f.open();let i=begin_memory_write(&host,"Memory write fixture",None);
        let pending=memory_write_review(&host,&i.id).await;
        assert!(host.scoped_memory_write_review_current("owned",&i.id,&pending.id,None));
        assert!(host.take_scoped_memory_receipt("owned",&i.id).is_none());
        host.leave_view();host.shutdown();
        assert!(matches!(finish(&host,&i.id).await,ReviewedAgentStatus::Failed(_)));
        assert_eq!(f.calls(),1);
        let receipt=host.take_scoped_memory_receipt("owned",&i.id).expect("hidden joined receipt");
        assert!(host.take_scoped_memory_receipt("owned",&i.id).is_none());
        let status=receipt.for_profile(&f.home).unwrap();
        assert!(status.target==Target::Memory&&status.publication==MemoryTerminalPublication::NotPublished&&!status.chat_saved);
        assert!(receipt.for_profile(&other).is_none());
        assert!(!CuratedMemory::new(f.home.clone()).reviewed_snapshot(Target::Memory).unwrap().body().contains(WRITE_ENTRY));
        // Same physical owner profile with changed config still sees a
        // historical operation; new root at the same path cannot.
        f.write_config();
        assert!(receipt.for_profile(&f.home).is_some());
        let archived=f.home.parent().unwrap().join("former-profile");
        std::fs::rename(&f.home,&archived).unwrap();
        std::fs::create_dir(&f.home).unwrap();
        std::fs::set_permissions(&f.home,std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(receipt.for_profile(&f.home).is_none());
        assert!(receipt.for_profile(&archived).is_none());
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn scoped_memory_terminal_receipt_conservatively_classifies_attempted_worker_panic(){
        use nero_config::curated_memory::Target;
        let f=Fixture::new().await;
        let commit=Arc::new(Mutex::new(CommitState{cancelled:false,committed:false,memory:None,memory_attempt:WriteAttempt::NotAttempted,skill:None,skill_attempt:WriteAttempt::NotAttempted}));
        let worker_commit=commit.clone();
        // Synthetic worker failure after marking attempt, not an actual
        // publication or fsync failure. No memory data is written by this test.
        let worker=std::thread::spawn(move||->Result<CommittedHttpAgentResult,ChatFailure>{
            let mut state=worker_commit.lock().unwrap();state.memory_attempt=WriteAttempt::Entered;
            panic!("synthetic post-attempt worker failure");
        });
        let mut active=Active{id:"synthetic".into(),session:"owned".into(),interrupt:InterruptController::new(),broker:Arc::new(ApprovalBroker::default()),
            scoped:None,commit,write_target:Some(Target::Memory),create_skill:None,patch_skill:None,origin_profile:profile_stamp(&f.home).unwrap_or_else(|_|panic!("private profile")),
            profile_pending:None,profile_skill:None,receipt_taken:false,worker:Some(worker),result:None};
        let until=Instant::now()+Duration::from_secs(2);
        while active.worker.as_ref().is_some_and(|w|!w.is_finished()){assert!(Instant::now()<until);tokio::time::sleep(Duration::from_millis(5)).await;}
        let receipt=active.terminal_memory_receipt(&f.home).unwrap();
        let status=receipt.for_profile(&f.home).unwrap();
        assert!(status.publication==MemoryTerminalPublication::Uncertain&&!status.chat_saved);
        assert!(active.terminal_memory_receipt(&f.home).is_none());
    }
    fn prepare_scoped_fixture(f:&Fixture){
        f.write_skill("# SCOPED_SKILL_BODY: review observed access.");
        let fixture_skill=nero_skills::FileSkillStore::new(f.home.join("skills"))
            .reviewed_prompt_at("review/advisory",&f.config.skills)
            .unwrap_or_else(|_|panic!("fixture must satisfy portable skill guard"));
        assert_eq!(fixture_skill.body(),"# SCOPED_SKILL_BODY: review observed access.");
        std::fs::write(f.project_root().join("fixture.rs"),"// SCOPED_SOURCE_BODY: synthetic owner guard").unwrap();
        let sibling=f.home.parent().unwrap().join("unselected");
        std::fs::create_dir(&sibling).unwrap();
        std::fs::write(sibling.join("fixture.rs"),"UNSELECTED_PROJECT_FIXTURE").unwrap();
        let store=ProjectStore::open(&f.home).unwrap();
        store.register_reviewed(store.review("unselected","Unselected",&sibling).unwrap()).unwrap();
    }
    async fn scoped_review(host:&NativeReviewedAgentHost,id:&str)->ScopedReadReview{
        let until=Instant::now()+Duration::from_secs(7);
        loop{
            if let Some(review)=host.scoped_tool_review("owned",id){return review;}
            assert!(Instant::now()<until,"scoped review timed out");
            assert!(!matches!(host.poll("owned",id).unwrap_or_else(|_|panic!("poll")),ReviewedAgentStatus::Failed(_)),"scoped turn failed before review");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    const SELECTED_NAMES:[&str;3]=["fixture.rs","src/other.rs","src/lib/helper.rs"];
    const SELECTED_BODIES:[&str;3]=["// Selected source A.","// Selected source B.","// Selected source C."];
    fn prepare_selected_files_fixture(f:&Fixture){
        prepare_scoped_fixture(f);
        let root=f.project_root();
        std::fs::create_dir(root.join("src")).unwrap();std::fs::create_dir(root.join("src/lib")).unwrap();
        for (name,body) in SELECTED_NAMES.iter().zip(SELECTED_BODIES){std::fs::write(root.join(name),body).unwrap();}
        std::fs::write(root.join("other.rs"),"UNSELECTED_SELECTED_FIXTURE").unwrap();
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_selected_files_actual_loopback_all_distinct_approved_and_no_raw_rows(){
        let f=Fixture::new().await;prepare_selected_files_fixture(&f);
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let host=f.open();let question="Selected files fixture full";
        let scope=host.issue_scoped_selected_files("owned","project-k",vec!["review/advisory".into()],question.into(),false,None,SELECTED_NAMES.iter().map(|x|x.to_string()).collect()).unwrap_or_else(|_|panic!("held selected scope"));
        assert_eq!(scope.selected_files.as_ref().unwrap().iter().map(|m|m.path()).collect::<Vec<_>>(),SELECTED_NAMES);
        assert!(scope.write_target.is_none()&&scope.create_skill.is_none()&&scope.patch_skill.is_none());assert_eq!(f.calls(),0);
        assert!(host.scoped_intent_current("owned",&scope.id,Some(&snapshot)));
        assert!(host.decide_scoped("owned",&scope.id,ReviewDecision::Approve).is_err());
        assert!(host.decide_scoped_skill_create_scope("owned",&scope.id,ReviewDecision::Approve).is_err());
        assert!(host.decide_scoped_skill_patch_scope("owned",&scope.id,ReviewDecision::Approve).is_err());
        assert!(host.decide_scoped_selected_files("other",&scope.id,ReviewDecision::Approve).is_err());
        assert_eq!(f.calls(),0);
        assert!(host.decide_scoped_selected_files("owned",&scope.id,ReviewDecision::Approve).is_ok());
        let mut prior:Option<String>=None;
        for (step,index) in [1,0,2].into_iter().enumerate(){
            let review=scoped_review(&host,&scope.id).await;
            assert_eq!(review.name,SELECTED_NAMES[index]);assert_eq!(review.body,SELECTED_BODIES[index]);assert!(review.revision.starts_with("sha256:"));
            assert_eq!(f.calls(),step+1);
            assert!(host.scoped_tool_review_current("owned",&scope.id,&review.id,Some(&snapshot)));
            assert!(!host.decide("owned",&scope.id,&review.id,ReviewDecision::Approve));
            assert!(!host.decide_scoped_tool("other",&scope.id,&review.id,ReviewDecision::Approve));
            if let Some(old)=prior.take(){assert!(!host.decide_scoped_tool("owned",&scope.id,&old,ReviewDecision::Approve));}
            assert!(host.decide_scoped_tool("owned",&scope.id,&review.id,ReviewDecision::Approve));prior=Some(review.id);
        }
        assert!(matches!(finish(&host,&scope.id).await,ReviewedAgentStatus::Saved{message_count:8}));
        assert_eq!(f.calls(),4);
        let rows=snapshot_http_session(&f.home,"owned").unwrap().messages;
        assert_eq!(rows.len(),snapshot.messages.len()+8);
        assert_eq!(rows.last().unwrap().content.as_deref(),Some("Selected files reviewed; no code changed or tests run."));
        for row in &rows[snapshot.messages.len()..]{
            for text in SELECTED_NAMES.iter().chain(SELECTED_BODIES.iter()){
                assert!(!row.content.as_deref().unwrap_or("").contains(*text)&&!row.tool_calls.as_deref().unwrap_or("").contains(*text));
            }
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_selected_files_actual_loopback_denial_stale_early_repeat_wrong_cancel_no_partial_chat(){
        for (mode,q) in [(0,"deny"),(1,"stale"),(2,"early"),(3,"early-after-one"),(4,"repeat"),(5,"duplicate-id"),(6,"wrong"),(7,"extra"),(8,"cancel")]{
            let f=Fixture::new().await;prepare_selected_files_fixture(&f);
            let initial=snapshot_http_session(&f.home,"owned").unwrap();let host=f.open();
            let scope=host.issue_scoped_selected_files("owned","project-k",vec!["review/advisory".into()],format!("Selected files fixture {q}"),false,None,SELECTED_NAMES.iter().map(|x|x.to_string()).collect()).unwrap_or_else(|_|panic!("held selected scope"));
            assert_eq!(f.calls(),0);assert!(host.decide_scoped_selected_files("owned",&scope.id,ReviewDecision::Approve).is_ok());
            if !matches!(mode,2|6|7){
                let read=scoped_review(&host,&scope.id).await;
                assert_eq!(read.name,SELECTED_NAMES[1]);assert_eq!(f.calls(),1);
                assert!(host.decide_scoped_tool("owned",&scope.id,&read.id,ReviewDecision::Approve));
                if matches!(mode,0|1|8){
                    let second=scoped_review(&host,&scope.id).await;
                    assert_eq!(second.name,SELECTED_NAMES[0]);assert_eq!(f.calls(),2);
                    match mode{
                        0=>assert!(host.decide_scoped_tool("owned",&scope.id,&second.id,ReviewDecision::Deny)),
                        1=>{
                            std::fs::write(f.project_root().join(SELECTED_NAMES[2]),"Changed future selected source").unwrap();
                            assert!(!host.scoped_tool_review_current("owned",&scope.id,&second.id,Some(&initial)));
                            assert!(!host.decide_scoped_tool("owned",&scope.id,&second.id,ReviewDecision::Approve));
                        },
                        _=>{assert!(host.cancel("owned",&scope.id));assert!(!host.decide_scoped_tool("owned",&scope.id,&second.id,ReviewDecision::Approve));}
                    }
                }
            }
            assert!(matches!(finish(&host,&scope.id).await,ReviewedAgentStatus::Failed(_)),"mode {mode}");
            assert_eq!(f.calls(),if matches!(mode,2|6|7){1}else{2});
            assert_eq!(snapshot_http_session(&f.home,"owned").unwrap().revision,initial.revision,"no partial chat in mode {mode}");
        }
    }
    fn held_selected_files_controller_scope(ui:&mut crate::reviewed_agent_ui::ReviewedAgentUi,f:&Fixture)->Arc<ReviewedScopedIntent>{
        use crate::reviewed_agent_ui::{AgentView,HeldSelectedFilesView};
        let snapshot=snapshot_http_session(&f.home,"owned").unwrap();
        let details=ui.default_context_entry("owned",&snapshot).expect("explicit current Details");
        assert!(ui.open_default_context_entry("owned",&details,&snapshot));
        let Some(AgentView::Ready{id,..})=ui.view("owned")else{panic!("Ready");};
        let scope=ui.review_scoped_selected_files("owned",&id,"project-k",vec!["review/advisory".into()],"Selected files fixture full".into(),
            false,None,SELECTED_NAMES.iter().map(|s|s.to_string()).collect()).expect("held selected scope");
        assert_eq!(scope.selected_files.as_ref().unwrap().iter().map(|m|m.path()).collect::<Vec<_>>(),SELECTED_NAMES);
        assert!(matches!(ui.view("owned"),Some(AgentView::SelectedFilesScopeReview{review,..}) if review.id==scope.id),"distinct selected-files scope");
        assert!(matches!(ui.selected_files_view("owned"),Some(HeldSelectedFilesView::Scope{review,..}) if review.id==scope.id));
        assert!(ui.selected_files_scope_review("owned",&scope.id,Some(&snapshot)).is_some());
        assert!(!ui.scoped_review_current("owned",&scope.id,Some(&snapshot)));
        assert!(ui.skill_create_scope_review("owned",&scope.id,Some(&snapshot)).is_none()&&ui.skill_patch_scope_review("owned",&scope.id,Some(&snapshot)).is_none());
        scope
    }
    async fn held_ui_selected_files_read(ui:&mut crate::reviewed_agent_ui::ReviewedAgentUi,id:&str,index:usize)->ScopedReadReview{
        use crate::reviewed_agent_ui::{AgentView,HeldSelectedFilesView};
        let deadline=Instant::now()+Duration::from_secs(7);
        loop{
            if let Some(HeldSelectedFilesView::Read{id:actual,review,files,..})=ui.selected_files_view("owned"){
                assert_eq!(actual,id);assert_eq!(review.name,SELECTED_NAMES[index]);
                assert_eq!(review.body,SELECTED_BODIES[index]);assert_eq!(files.iter().map(|m|m.path()).collect::<Vec<_>>(),SELECTED_NAMES);
                assert!(matches!(ui.view("owned"),Some(AgentView::SelectedFilesToolReview{id:actual,..}) if actual==id));
                return review;
            }
            assert!(Instant::now()<deadline,"held selected-file controller read timed out");
            assert!(!matches!(ui.view("owned"),Some(AgentView::Failed{..})));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_selected_files_controller_distinct_scope_per_read_saved_and_release(){
        use crate::reviewed_agent_ui::{ReviewedAgentUi,SkillCreateReceiptInbox,AgentView};
        for mode in 0..7{
            let f=Fixture::new().await;prepare_selected_files_fixture(&f);enable_default(&f.home);
            let initial=snapshot_http_session(&f.home,"owned").unwrap();
            nero_agent::session_scope::append_http_agent_result(&f.home,"owned",&initial,"Earlier question.",&[Message::user("Earlier question."),Message::assistant("Earlier answer.")],"fixture").unwrap();
            let before=snapshot_http_session(&f.home,"owned").unwrap();let inbox=SkillCreateReceiptInbox::default();
            let mut legacy=ReviewedAgentUi::open(f.home.clone()).unwrap();
            let details=legacy.default_context_entry("owned",&before).unwrap();assert!(legacy.open_default_context_entry("owned",&details,&before));
            let Some(AgentView::Ready{id,..})=legacy.view("owned")else{panic!("legacy Ready");};
            assert!(legacy.review_scoped_selected_files("owned",&id,"project-k",vec!["review/advisory".into()],"Legacy refusal".into(),false,None,
                SELECTED_NAMES.iter().map(|s|s.to_string()).collect()).is_none());drop(legacy);
            let mut ui=ReviewedAgentUi::open_with_skill_receipts(f.home.clone(),inbox.clone()).unwrap();
            let scope=held_selected_files_controller_scope(&mut ui,&f);let id=scope.id.clone();
            assert_eq!(f.calls(),0);assert!(!inbox.blocked());
            assert!(!ui.decide_scoped("owned",&id,ReviewDecision::Approve));assert!(!ui.decide_skill_create_scope("owned",&id,ReviewDecision::Approve));
            assert!(!ui.decide_skill_patch_scope("owned",&id,ReviewDecision::Approve));assert!(!ui.decide_selected_files_scope("other",&id,ReviewDecision::Approve));
            if mode==1{
                assert!(ui.decide_selected_files_scope("owned",&id,ReviewDecision::Deny));
                assert!(!ui.decide_selected_files_scope("owned",&id,ReviewDecision::Approve));assert_eq!(f.calls(),0);continue;
            }
            if mode==2{
                std::fs::write(f.project_root().join(SELECTED_NAMES[1]),"Changed selected source").unwrap();
                assert!(ui.selected_files_scope_review("owned",&id,Some(&before)).is_none());
                assert!(!ui.decide_selected_files_scope("owned",&id,ReviewDecision::Approve));assert_eq!(f.calls(),0);continue;
            }
            assert!(ui.decide_selected_files_scope("owned",&id,ReviewDecision::Approve));
            assert!(!ui.decide_selected_files_scope("owned",&id,ReviewDecision::Approve));
            let first=held_ui_selected_files_read(&mut ui,&id,1).await;
            assert!(ui.selected_files_tool_review_current("owned",&id,&first.id,Some(&before)));
            assert!(!ui.decide_scoped_tool("owned",&id,&first.id,ReviewDecision::Approve));
            assert!(!ui.decide("owned",&id,&first.id,ReviewDecision::Approve));
            assert!(!ui.decide_selected_files_tool("owned",&id,"wrong-review-id",ReviewDecision::Approve));
            assert!(!ui.decide_selected_files_tool("other",&id,&first.id,ReviewDecision::Approve));assert_eq!(f.calls(),1);
            assert!(ui.decide_selected_files_tool("owned",&id,&first.id,ReviewDecision::Approve));
            let second=held_ui_selected_files_read(&mut ui,&id,0).await;
            assert_eq!(f.calls(),2);
            assert!(!ui.decide_selected_files_tool("owned",&id,&first.id,ReviewDecision::Approve));
            if mode==4{
                // Actual host Drop must cancel and join a pending read;
                // another controller can acquire the original claim later.
                drop(ui);
                let next=ReviewedAgentUi::open_with_skill_receipts(f.home.clone(),inbox.clone()).unwrap();
                assert!(!inbox.blocked());drop(next);
            }else{
                match mode{
                    0=>{
                        assert!(ui.decide_selected_files_tool("owned",&id,&second.id,ReviewDecision::Approve));
                        let third=held_ui_selected_files_read(&mut ui,&id,2).await;assert_eq!(f.calls(),3);
                        assert!(ui.decide_selected_files_tool("owned",&id,&third.id,ReviewDecision::Approve));
                    },
                    3=>assert!(ui.decide_selected_files_tool("owned",&id,&second.id,ReviewDecision::Deny)),
                    6=>{std::fs::write(f.project_root().join(SELECTED_NAMES[2]),"Changed pending selected source").unwrap();assert!(!ui.selected_files_tool_review_current("owned",&id,&second.id,Some(&before)));assert!(!ui.decide_selected_files_tool("owned",&id,&second.id,ReviewDecision::Approve));},
                    _=>{let _=ui.view("other");assert!(!ui.decide_selected_files_tool("owned",&id,&second.id,ReviewDecision::Approve));},
                }
                let deadline=Instant::now()+Duration::from_secs(7);
                while ui.busy(){assert!(Instant::now()<deadline,"selected controller did not join");tokio::time::sleep(Duration::from_millis(10)).await;}
                if mode==0{assert!(matches!(ui.view("owned"),Some(AgentView::Saved{message_count:10,..})));}
                assert!(!ui.has_pending_write_receipt());drop(ui);
            }
            let (conn,_)=open_existing_http_db(&f.home,false).unwrap();
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get::<_,i64>(0)).unwrap(),0);
            assert!(!inbox.blocked());
            let after=snapshot_http_session(&f.home,"owned").unwrap();
            if mode==0{
                assert_eq!(f.calls(),4);assert_eq!(after.messages.len(),before.messages.len()+8);
                assert_eq!(after.messages[0].content,before.messages[0].content);assert_eq!(after.messages[1].content,before.messages[1].content);
                for row in &after.messages[before.messages.len()..]{
                    for text in SELECTED_NAMES.iter().chain(SELECTED_BODIES.iter()){
                        assert!(!row.content.as_deref().unwrap_or("").contains(*text)&&!row.tool_calls.as_deref().unwrap_or("").contains(*text));
                    }
                }
            }else{assert_eq!(f.calls(),2);assert_eq!(after.revision,before.revision);}
        }
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn active_selected_files_browser_exact_bac_denial_stale_origin_and_no_partial(){
        use axum::{body::Body,extract::ConnectInfo,http::{Request,StatusCode}};
        use http_body_util::BodyExt;use tower::ServiceExt;
        async fn call_origin(app:&Router,method:&str,path:&str,form:&str,origin:&str)->(StatusCode,String){
            let req=Request::builder().method(method).uri(path).header("Host","127.0.0.1:8080")
                .header("Origin",origin).header("content-type","application/x-www-form-urlencoded")
                .extension(ConnectInfo("127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap()))
                .body(Body::from(form.to_owned())).unwrap();
            let res=app.clone().oneshot(req).await.unwrap();let status=res.status();
            let html=res.into_body().collect().await.unwrap().to_bytes();(status,String::from_utf8(html.to_vec()).unwrap())
        }
        async fn call(app:&Router,method:&str,path:&str,form:&str)->(StatusCode,String){call_origin(app,method,path,form,"http://127.0.0.1:8080").await}
        async fn wrong_origin(app:&Router,path:&str,form:&str){
            let(status,html)=call_origin(app,"POST",path,form,"http://127.0.0.1:9876").await;
            assert_eq!(status,StatusCode::FORBIDDEN);
            for marker in SELECTED_NAMES.iter().chain(SELECTED_BODIES.iter()){assert!(!html.contains(marker));}
        }
        fn token(html:&str,field:&str)->String{html.split_once(&format!("name=\"{field}\" value=\"")).expect("typed owner form").1.split('"').next().unwrap().into()}
        async fn wait(app:&Router,session:&str,marker:&str)->String{
            let deadline=Instant::now()+Duration::from_secs(10);let path=format!("/native/chat/{session}");
            loop{
                let(status,html)=call(app,"GET",&path,"").await;
                if status==StatusCode::OK&&html.contains(marker){return html;}
                assert!(Instant::now()<deadline,"waiting for {marker}; status={status}");tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }
        for (mode,question) in [(0,"full"),(1,"deny"),(2,"stale"),(3,"early"),(4,"scope-navigate"),(5,"repeat")]{
            let f=Fixture::new().await;prepare_selected_files_fixture(&f);enable_default(&f.home);
            let config=f.home.join("config.yaml");
            let mut loaded:GatewayConfig=serde_yaml::from_slice(&std::fs::read(&config).unwrap()).unwrap();
            loaded.home_dir=Some(f.home.to_string_lossy().into());
            nero_config::private_file::write_private_file(&config,serde_yaml::to_string(&loaded).unwrap().as_bytes()).unwrap();
            let before=snapshot_http_session(&f.home,"owned").unwrap();
            let state=crate::HttpServerState::build_for_listener(loaded).await.unwrap();let app=crate::router(state.clone());
            let page=wait(&app,"owned","name=\"context_ticket\"").await;assert!(!page.contains("name=\"selected_file_a\""));
            let details=token(&page,"context_ticket");
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/default-context",&format!("context_ticket={details}")).await.0,StatusCode::SEE_OTHER);
            let ready=wait(&app,"owned","name=\"selected_file_a\"").await;let id=token(&ready,"agent_id");
            let compose=format!("agent_id={id}&action=review&context=scope%3Aproject-k&skill_id=review%2Fadvisory&question=Selected+files+fixture+{question}&selected_file_a=fixture.rs&selected_file_b=src%2Fother.rs&selected_file_c=src%2Flib%2Fhelper.rs");
            for extra in ["&memory_write=memory","&create_skill=new-review-guide","&improve_skill=selected"]{
                assert_eq!(call(&app,"POST","/native/chat/owned/agent/compose",&format!("{compose}{extra}")).await.0,StatusCode::CONFLICT);
            }
            assert_eq!(f.calls(),0);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/compose",&compose).await.0,StatusCode::SEE_OTHER);
            let scope=wait(&app,"owned","approve_selected_files_scope").await;
            assert!(scope.contains("Exact selected project files")&&scope.contains("16 KiB")&&scope.contains("32 KiB"));
            for name in SELECTED_NAMES{assert!(scope.contains(name));}
            for marker in SELECTED_BODIES{assert!(!scope.contains(marker));}
            let id=token(&scope,"agent_id");assert_eq!(f.calls(),0);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-decision",&format!("agent_id={id}&decision=approve_scoped")).await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/skill-create-scope-decision",&format!("agent_id={id}&decision=approve_skill_create_scope")).await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/skill-patch-scope-decision",&format!("agent_id={id}&decision=approve_skill_patch_scope")).await.0,StatusCode::CONFLICT);
            let start=format!("agent_id={id}&decision=approve_selected_files_scope");
            wrong_origin(&app,"/native/chat/owned/agent/selected-files-scope-decision",&start).await;
            assert_eq!(f.calls(),0);
            if mode==4{
                let _=call(&app,"GET","/native/chat/other","").await;
                assert_eq!(call(&app,"POST","/native/chat/owned/agent/selected-files-scope-decision",&start).await.0,StatusCode::CONFLICT);assert_eq!(f.calls(),0);continue;
            }
            assert_eq!(call(&app,"POST","/native/chat/other/agent/selected-files-scope-decision",&start).await.0,StatusCode::CONFLICT);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/selected-files-scope-decision",&start).await.0,StatusCode::SEE_OTHER);
            assert_eq!(call(&app,"POST","/native/chat/owned/agent/selected-files-scope-decision",&start).await.0,StatusCode::CONFLICT);
            if mode!=3{
                let mut prior:Option<String>=None;
                for (step,index) in [1,0,2].into_iter().enumerate(){
                    let html=wait(&app,"owned","approve_selected_file_content").await;
                    assert!(html.contains(SELECTED_NAMES[index])&&html.contains(SELECTED_BODIES[index]));
                    for (i,marker) in SELECTED_BODIES.iter().enumerate(){if i!=index{assert!(!html.contains(marker));}}
                    assert_eq!(f.calls(),step+1);
                    let ri=token(&html,"review_id");
                    assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-tool-decision",&format!("agent_id={id}&review_id={ri}&decision=approve_scoped_content")).await.0,StatusCode::CONFLICT);
                    assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-memory-write-decision",&format!("agent_id={id}&review_id={ri}&decision=approve_memory_add")).await.0,StatusCode::CONFLICT);
                    assert_eq!(call(&app,"POST","/native/chat/owned/agent/scoped-skill-patch-decision",&format!("agent_id={id}&review_id={ri}&decision=approve_skill_patch")).await.0,StatusCode::CONFLICT);
                    if let Some(old)=prior.take(){assert_eq!(call(&app,"POST","/native/chat/owned/agent/selected-files-tool-decision",&format!("agent_id={id}&review_id={old}&decision=approve_selected_file_content")).await.0,StatusCode::CONFLICT);}
                    let decision=if mode==1&&step==1{"deny_selected_file_content"}else{"approve_selected_file_content"};
                    let form=format!("agent_id={id}&review_id={ri}&decision={decision}");
                    wrong_origin(&app,"/native/chat/owned/agent/selected-files-tool-decision",&form).await;
                    if mode==2&&step==1{std::fs::write(f.project_root().join(SELECTED_NAMES[2]),"Changed remaining source").unwrap();}
                    assert_eq!(call(&app,"POST","/native/chat/owned/agent/selected-files-tool-decision",&form).await.0,if mode==2&&step==1{StatusCode::CONFLICT}else{StatusCode::SEE_OTHER});
                    prior=Some(ri);
                    if mode==5||matches!(mode,1|2)&&step==1{break;}
                }
            }
            if mode==0{
                let saved=wait(&app,"owned","Selected files reviewed; no code changed or tests run.").await;
                assert!(!saved.contains("approve_selected_file_content"));assert_eq!(f.calls(),4);
                let rows=snapshot_http_session(&f.home,"owned").unwrap().messages;assert_eq!(rows.len(),before.messages.len()+8);
                for row in &rows[before.messages.len()..]{
                    for marker in SELECTED_NAMES.iter().chain(SELECTED_BODIES.iter()){
                        assert!(!row.content.as_deref().unwrap_or("").contains(*marker)&&!row.tool_calls.as_deref().unwrap_or("").contains(*marker));
                    }
                }
            }else{
                let failed=wait(&app,"owned","Agent turn did not report a completed save").await;
                assert!(!failed.contains("approve_selected_file_content"));
                assert_eq!(snapshot_http_session(&f.home,"owned").unwrap().revision,before.revision);
                assert_eq!(f.calls(),if mode==3{1}else{2});
            }
            assert!(!state.native_skill_receipts.blocked());
        }
    }

    fn scoped_begin(host:&NativeReviewedAgentHost,q:&str,history:bool)->ReviewedScopedIntent{
        host.issue_scoped("owned","project-k",vec!["review/advisory".into()],q.into(),history,None).unwrap_or_else(|_|panic!("scoped intent"))
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn actual_scoped_agent_skill_then_file_requires_two_reviews_no_raw_body_saved(){
        let f=Fixture::new().await;
        prepare_scoped_fixture(&f);
        let snap=snapshot_http_session(&f.home,"owned").unwrap();
        nero_agent::session_scope::append_http_agent_result(&f.home,"owned",&snap,"Earlier objective.",&[Message::user("Earlier objective."),Message::assistant("Carry prior note.")],"fixture").unwrap();
        let other=f.prepare_memory();
        let snap=snapshot_http_session(&other,"owned").unwrap();
        nero_agent::session_scope::append_http_agent_result(&other,"owned",&snap,"Other objective.",&[Message::user("Other objective."),Message::assistant("UNSELECTED_PROFILE_FIXTURE")],"fixture").unwrap();
        let host=f.open();
        let intent=scoped_begin(&host,"Scoped reviewer fixture with history",true);
        assert_eq!(intent.history.as_ref().unwrap().len(),2);
        assert_eq!(f.calls(),0);
        assert!(host.decide_scoped("owned",&intent.id,ReviewDecision::Approve).is_ok());
        let skill=scoped_review(&host,&intent.id).await;
        assert_eq!((skill.tool,skill.name.as_str(),skill.body.as_str()),("skill_view","review/advisory","# SCOPED_SKILL_BODY: review observed access."));
        assert_eq!(f.calls(),1);
        assert!(!host.decide("owned",&intent.id,&skill.id,ReviewDecision::Approve));
        assert!(!host.decide_scoped_tool("other",&intent.id,&skill.id,ReviewDecision::Approve));
        assert!(host.decide_scoped_tool("owned",&intent.id,&skill.id,ReviewDecision::Approve));
        let file=scoped_review(&host,&intent.id).await;
        assert_eq!((file.tool,file.name.as_str(),file.body.as_str()),("read_file","fixture.rs","// SCOPED_SOURCE_BODY: synthetic owner guard"));
        assert_eq!(f.calls(),2);
        assert!(!host.decide_scoped_tool("owned",&intent.id,&skill.id,ReviewDecision::Approve));
        assert!(host.decide_scoped_tool("owned",&intent.id,&file.id,ReviewDecision::Approve));
        assert!(matches!(finish(&host,&intent.id).await,ReviewedAgentStatus::Saved{message_count:8}));
        assert_eq!(f.calls(),3);
        let snap=snapshot_http_session(&f.home,"owned").unwrap();
        assert_eq!(snap.messages.len(),8);
        assert_eq!(snap.messages[7].content.as_deref(),Some("Advisory: verify owner guard; tests not run."));
        for row in &snap.messages[2..]{
            assert!(!row.content.as_deref().unwrap_or("").contains("SCOPED_SKILL_BODY"));
            assert!(!row.content.as_deref().unwrap_or("").contains("SCOPED_SOURCE_BODY"));
            assert!(!row.tool_calls.as_deref().unwrap_or("").contains("fixture.rs"));
        }
        // A new host can claim the same session and review visible prior pairs.
        let next=f.open();
        let replay=next.issue_history("owned","Next question?".into()).unwrap_or_else(|_|panic!("resumed visible history"));
        assert_eq!(replay.history.len(),4);
        assert!(next.cancel("owned",&replay.id));
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn scoped_agent_wrong_selection_and_fields_never_relay(){
        for suffix in ["traversal","unselected","extra"]{
            let f=Fixture::new().await;prepare_scoped_fixture(&f);
            let host=f.open();let intent=scoped_begin(&host,&format!("Scoped reviewer fixture {suffix}"),false);
            assert!(host.decide_scoped("owned",&intent.id,ReviewDecision::Approve).is_ok());
            assert!(matches!(finish(&host,&intent.id).await,ReviewedAgentStatus::Failed(_)));
            assert_eq!(f.calls(),1);
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
        }
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn scoped_agent_denied_stale_or_cancelled_content_never_continues(){
        for mode in 0..4{
            let f=Fixture::new().await;prepare_scoped_fixture(&f);
            let host=f.open();let intent=scoped_begin(&host,"Scoped reviewer fixture",false);
            assert!(host.decide_scoped("owned",&intent.id,ReviewDecision::Approve).is_ok());
            let first=scoped_review(&host,&intent.id).await;
            match mode{
                0=>{assert!(host.decide_scoped_tool("owned",&intent.id,&first.id,ReviewDecision::Deny));},
                1=>{assert!(host.cancel("owned",&intent.id));},
                2=>{f.write_skill("# Changed skill body");assert!(!host.decide_scoped_tool("owned",&intent.id,&first.id,ReviewDecision::Approve));},
                _=>{
                    assert!(host.decide_scoped_tool("owned",&intent.id,&first.id,ReviewDecision::Approve));
                    let second=scoped_review(&host,&intent.id).await;
                    std::fs::write(f.project_root().join("fixture.rs"),"changed source").unwrap();
                    assert!(!host.decide_scoped_tool("owned",&intent.id,&second.id,ReviewDecision::Approve));
                }
            }
            assert!(matches!(finish(&host,&intent.id).await,ReviewedAgentStatus::Failed(_)));
            assert_eq!(f.calls(),if mode==3{2}else{1});
            assert!(snapshot_http_session(&f.home,"owned").unwrap().messages.is_empty());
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

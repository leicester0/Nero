//! Bounded text-only in-process delegation. A registered worktree is only a
//! planning proposal, not a verified isolated execution environment. Until
//! worker runtime containment is attested, a child may analyze explicitly
//! supplied task/context with the already selected provider, but receives no
//! host tools, approvals, memory, plugins, ACP command, or alternate routes.
//! The provider future is owned by the current call: timeout/cancellation
//! drops it rather than detaching a Tokio child task. No spawned watcher is
//! left behind. This is not a sandbox or independent employee worker.
//! Any explicit monetary cap refuses a child request before dispatch; the
//! provider interface has no authoritative reservation contract. This is a
//! child-only guard, not a hard monetary cap for ordinary parent inference.
//! Child usage is provider reported and does not form part of parent totals.
//! Missing or interrupted usage does not establish that no charge occurred.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use nero_core::{LlmProvider, Message};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agent_loop::{AgentConfig, AgentLoop, ToolRegistry};
use crate::interrupt::InterruptController;

/// Boxed `Send` future type alias used to short-circuit async-recursion
/// between parent and child [`AgentLoop::execute_tool_calls`] futures.
type BoxSendFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Default wall-clock cap for a single child agent turn-chain.
pub const DEFAULT_SUB_AGENT_TIMEOUT_SECS: u64 = 300;
/// One text-only completion; no agent/tool loop is started.
pub const SUB_AGENT_MIN_TURNS: u32 = 1;
pub const SUB_AGENT_MAX_TURNS_CAP: u32 = 1;
const MAX_TASK_BYTES: usize = 32 * 1024;
const MAX_CONTEXT_BYTES: usize = 64 * 1024;
const MAX_RESULT_BYTES: usize = 64 * 1024;
const MAX_COMPLETION_TOKENS: u32 = 2048;
pub(crate) const DELEGATE_BUDGET_REFUSAL: &str =
    "Text-only delegation is unavailable when a monetary cap is set: the provider cannot reserve an authoritative maximum cost before dispatch.";

/// Lineage record persisted to disk for each spawned sub-agent.
///
/// One record is written at `started` and rewritten at terminal state. The file
/// layout stays intentionally flat so it can also be inspected / tailed by
/// other tooling (Python baseline uses a similar per-sub-agent JSON file).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubAgentLineage {
    pub sub_agent_id: String,
    #[serde(default, skip_serializing)]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing)]
    pub task: String,
    #[serde(default, skip_serializing)]
    pub context: Option<String>,
    #[serde(default, skip_serializing)]
    pub toolset: Option<String>,
    #[serde(default, skip_serializing)]
    pub model: Option<String>,
    pub depth: u32,
    pub max_depth: u32,
    #[serde(default, skip_serializing)]
    pub parent_budget_remaining_usd: Option<f64>,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub execution_authorized: bool,
    pub status: SubAgentStatus,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub total_turns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<u64>,
    #[serde(default, skip_serializing)]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Terminal state vocabulary for sub-agent lineage records.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubAgentStatus {
    Started,
    Completed,
    Failed,
    Cancelled,
    Timeout,
}

/// Parameters forwarded by the `delegate_task` tool invocation.
#[derive(Debug, Clone, Default)]
pub struct SubAgentRequest {
    pub task: String,
    pub context: Option<String>,
    pub toolset: Option<String>,
    pub model: Option<String>,
    /// Child depth injected by parent agent loop (parent_depth + 1).
    pub child_depth: u32,
    /// Propagated max depth for lineage / bookkeeping.
    pub max_depth: u32,
    /// Host-provided remaining monetary cap; any value refuses delegation
    /// until authoritative provider cost reservations are supported.
    pub parent_budget_remaining_usd: Option<f64>,
}

/// Configuration for [`SubAgentOrchestrator`].
#[derive(Clone)]
pub struct SubAgentOrchestratorConfig {
    pub parent_config: AgentConfig,
    /// Retained for API compatibility; never exposed or invoked by a child.
    pub tool_registry: Arc<ToolRegistry>,
    pub llm_provider: Arc<dyn LlmProvider>,
    pub parent_interrupt: InterruptController,
    pub nero_home: PathBuf,
    pub parent_session_id: Option<String>,
    pub timeout: Duration,
}

/// In-process text-only delegate; not a worker executor.
pub struct SubAgentOrchestrator {
    cfg: SubAgentOrchestratorConfig,
}

impl SubAgentOrchestrator {
    pub fn new(mut cfg: SubAgentOrchestratorConfig) -> Self {
        // Retain only scalar limits and the already selected model. Never
        // retain parent approval, credential routing, prompts or registry as
        // a child capability. Keep a non-secret process marker for refusal.
        let p = &cfg.parent_config;
        cfg.parent_config = AgentConfig {
            model: p.model.clone(),
            provider: p.provider.clone(),
            max_turns: p.max_turns,
            max_tokens: p.max_tokens,
            temperature: p.temperature,
            max_cost_usd: p.max_cost_usd,
            acp_command: p
                .acp_command
                .as_ref()
                .map(|_| "unverified-process-route".into()),
            acp_args: if p.acp_args.is_empty() {
                Vec::new()
            } else {
                vec!["unverified-process-route".into()]
            },
            ..Default::default()
        };
        cfg.tool_registry = Arc::new(ToolRegistry::new());
        cfg.timeout = cfg
            .timeout
            .min(Duration::from_secs(DEFAULT_SUB_AGENT_TIMEOUT_SECS));
        Self { cfg }
    }

    /// Default orchestrator that mirrors the current `AgentLoop`'s wiring.
    ///
    /// Retains the parent provider and interrupt handle. The registry is
    /// deliberately empty: registered host tools are not child capabilities.
    pub fn from_parent(parent: &AgentLoop, nero_home: PathBuf) -> Self {
        Self::new(SubAgentOrchestratorConfig {
            parent_config: parent.config.clone(),
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: parent.llm_provider.clone(),
            parent_interrupt: parent.interrupt.clone(),
            nero_home,
            parent_session_id: parent.config.session_id.clone(),
            timeout: Duration::from_secs(DEFAULT_SUB_AGENT_TIMEOUT_SECS),
        })
    }

    /// Execute a `delegate_task` request synchronously from the perspective of
    /// the caller, returning a JSON string suitable for use as the tool result.
    ///
    /// The returned JSON always contains `sub_agent_id` at the top level so
    /// existing delegation-event wiring in [`AgentLoop`] continues to work.
    ///
    /// Returning a boxed future preserves the caller API. The child no longer
    /// runs a recursive AgentLoop: only a bounded text completion is allowed.
    pub fn execute(self: &Arc<Self>, req: SubAgentRequest) -> BoxSendFuture<String> {
        let this = self.clone();
        Box::pin(async move { this.execute_inner(req).await })
    }

    async fn execute_inner(self: Arc<Self>, req: SubAgentRequest) -> String {
        let sub_agent_id = format!("subagent-{}", uuid::Uuid::new_v4());
        let started_at = Utc::now();
        if let Err(error) = self.validate_request(&req) {
            return json!({
                "sub_agent_id": sub_agent_id,
                "status": "failed",
                "mode": "text_only",
                "execution_authorized": false,
                "error": error.to_string(),
            })
            .to_string();
        }

        let mut lineage = SubAgentLineage {
            sub_agent_id: sub_agent_id.clone(),
            // Retain compatibility fields for decoding older metadata, but never
            // retain or serialize task/context, provider names or session identifiers.
            parent_session_id: None,
            task: String::new(),
            context: None,
            toolset: None,
            model: None,
            depth: req.child_depth,
            max_depth: req.max_depth,
            parent_budget_remaining_usd: None,
            mode: "text_only".into(),
            execution_authorized: false,
            status: SubAgentStatus::Started,
            started_at,
            ended_at: None,
            total_turns: 0,
            prompt_tokens: None,
            completion_tokens: None,
            estimated_cost_usd: None,
            error: None,
        };

        // The audit receipt must be safely established before inference. No
        // insecure fallback, silent chmod, or provider call if receipt fails.
        if !self.persist_lineage(&lineage) {
            return lineage_unavailable(&sub_agent_id);
        }

        // Build and run the child.
        let outcome = self.run_child(&req).await;

        match outcome {
            Ok(result) => {
                lineage.status = SubAgentStatus::Completed;
                lineage.total_turns = result.total_turns;
                if let Some(usage) = result.usage.as_ref() {
                    lineage.prompt_tokens = Some(usage.prompt_tokens);
                    lineage.completion_tokens = Some(usage.completion_tokens);
                    lineage.estimated_cost_usd = None;
                }
                lineage.ended_at = Some(Utc::now());
                if !self.persist_lineage(&lineage) {
                    return lineage_unavailable(&sub_agent_id);
                }

                let final_text = extract_final_assistant_text(&result.messages);
                json!({
                    "sub_agent_id": sub_agent_id,
                    "status": "completed",
                    "mode": "text_only",
                    "execution_authorized": false,
                    "total_turns": result.total_turns,
                    "finished_naturally": result.finished_naturally,
                    "result": final_text,
                    // No authoritative billing or aggregate parent accounting.
                    // Missing provider usage remains unknown, never zero.
                    "usage_scope": "provider_reported_child_only",
                    "parent_session_usage_includes_child": false,
                    "usage": result.usage.as_ref().map(|u| json!({
                        "prompt_tokens": u.prompt_tokens,
                        "completion_tokens": u.completion_tokens,
                        "total_tokens": u.total_tokens,
                        "estimated_cost": u.estimated_cost,
                    })),
                    "depth": req.child_depth,
                    "max_depth": req.max_depth,
                })
                .to_string()
            }
            Err(e) => {
                let status = match &e {
                    SubAgentError::Timeout => SubAgentStatus::Timeout,
                    SubAgentError::Cancelled => SubAgentStatus::Cancelled,
                    SubAgentError::Provider
                    | SubAgentError::Restricted
                    | SubAgentError::BudgetRestricted => SubAgentStatus::Failed,
                };
                lineage.status = status;
                lineage.error = Some(e.to_string());
                lineage.ended_at = Some(Utc::now());
                if !self.persist_lineage(&lineage) {
                    return lineage_unavailable(&sub_agent_id);
                }

                json!({
                    "sub_agent_id": sub_agent_id,
                    "status": match status {
                        SubAgentStatus::Timeout => "timeout",
                        SubAgentStatus::Cancelled => "cancelled",
                        SubAgentStatus::Failed => "failed",
                        _ => "failed",
                    },
                    "mode": "text_only",
                    "execution_authorized": false,
                    "error": e.to_string(),
                    "usage": null,
                    "usage_scope": "provider_reported_child_only",
                    "parent_session_usage_includes_child": false,
                    "depth": req.child_depth,
                    "max_depth": req.max_depth,
                })
                .to_string()
            }
        }
    }

    fn validate_request(&self, req: &SubAgentRequest) -> Result<(), SubAgentError> {
        let parent = &self.cfg.parent_config;
        // LlmProvider has no preflight quote/reservation contract. Refuse any
        // explicit cap, including positive, exhausted, or invalid values.
        // Protect direct invocation as well as the parent AgentLoop gate.
        if parent.max_cost_usd.is_some() || req.parent_budget_remaining_usd.is_some() {
            return Err(SubAgentError::BudgetRestricted);
        }
        // No process-capable route and no model-directed provider/model swap.
        let process_route = parent.acp_command.is_some()
            || !parent.acp_args.is_empty()
            || parent
                .provider
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case("copilot-acp"))
            || parent
                .model
                .split_once(':')
                .is_some_and(|(p, _)| p.eq_ignore_ascii_case("copilot-acp"));
        if process_route
            || req.child_depth == 0
            || req.child_depth > req.max_depth
            || req.task.trim().is_empty()
            || req.task.len() > MAX_TASK_BYTES
            || req
                .context
                .as_ref()
                .is_some_and(|c| c.len() > MAX_CONTEXT_BYTES)
            || req.model.as_ref().is_some_and(|m| m != &parent.model)
            || req
                .toolset
                .as_deref()
                .is_some_and(|t| !matches!(t, "" | "analysis" | "text_only"))
            || parent.model.trim().is_empty()
            || parent.max_turns == 0
            || parent.max_tokens == Some(0)
        {
            return Err(SubAgentError::Restricted);
        }
        Ok(())
    }

    async fn run_child(
        &self,
        req: &SubAgentRequest,
    ) -> Result<nero_core::AgentResult, SubAgentError> {
        // Do not clone AgentConfig or construct an AgentLoop: even an empty
        // registry would let that loop load host SOUL/context/personality or
        // invoke alternate provider routes. The exact selected parent provider
        // receives only task/context and a fixed text-only instruction.
        let ctrl = &self.cfg.parent_interrupt;
        if ctrl.is_interrupted() {
            return Err(SubAgentError::Cancelled);
        }

        let parent = &self.cfg.parent_config;
        let request_model = parent
            .model
            .split_once(':')
            .map(|(_, model)| model)
            .unwrap_or(parent.model.as_str());
        let mut messages = initial_messages(&req.task, req.context.as_deref());
        messages.insert(0, Message::system("Analyze only the supplied task and context. You have no tools, file access, execution ability, or independent workspace. Return text findings, not claims that work was executed."));
        let response = {
            let completion = self.cfg.llm_provider.chat_completion(
                &messages,
                &[],
                Some(
                    parent
                        .max_tokens
                        .unwrap_or(MAX_COMPLETION_TOKENS)
                        .min(MAX_COMPLETION_TOKENS),
                ),
                parent.temperature,
                Some(request_model),
                None,
            );
            tokio::pin!(completion);
            let cancelled = async {
                while !ctrl.is_interrupted() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            // No tokio::spawn: the owned future is dropped before returning,
            // including when caller cancels/drops the whole delegation. This
            // prevents a detached child or watcher from surviving the result.
            tokio::select! {
                biased;
                _ = cancelled => return Err(SubAgentError::Cancelled),
                _ = tokio::time::sleep(self.cfg.timeout) => return Err(SubAgentError::Timeout),
                result = &mut completion => result.map_err(|_| SubAgentError::Provider)?,
            }
        };
        if ctrl.is_interrupted() {
            return Err(SubAgentError::Cancelled);
        }
        if response.message.role != nero_core::MessageRole::Assistant
            || response
                .message
                .tool_calls
                .as_ref()
                .is_some_and(|calls| !calls.is_empty())
            || response
                .message
                .content
                .as_ref()
                .is_none_or(|c| c.trim().is_empty() || c.len() > MAX_RESULT_BYTES)
            || response
                .finish_reason
                .as_deref()
                .is_some_and(|reason| matches!(reason, "length" | "tool_calls" | "function_call"))
        {
            return Err(SubAgentError::Restricted);
        }
        let usage = response.usage;
        let cost = usage.as_ref().and_then(|u| u.estimated_cost);
        messages.push(response.message);
        Ok(nero_core::AgentResult {
            messages,
            finished_naturally: true,
            total_turns: 1,
            usage,
            session_cost_usd: cost,
            ..Default::default()
        })
    }

    fn persist_lineage(&self, lineage: &SubAgentLineage) -> bool {
        use nero_config::private_file::{ensure_private_directory, write_private_file};
        // Check the selected profile and child directory independently; the
        // existing writer walks every component without following symlinks.
        let dir = self.cfg.nero_home.join("subagents");
        let path = dir.join(format!("{}.json", lineage.sub_agent_id));
        let write = || -> std::io::Result<()> {
            ensure_private_directory(&self.cfg.nero_home)?;
            let body = serde_json::to_vec_pretty(lineage).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Invalid delegation metadata",
                )
            })?;
            write_private_file(&path, &body)
        };
        if write().is_err() {
            // No path, prompt, provider error, or credential-bearing content.
            tracing::debug!("Private sub-agent receipt unavailable");
            return false;
        }
        true
    }
}

fn lineage_unavailable(id: &str) -> String {
    json!({
        "sub_agent_id": id,
        "status": "failed",
        "mode": "text_only",
        "execution_authorized": false,
        "error": "Private delegation receipt unavailable. Review profile directory permissions (0700) and receipt files (0600); no unsafe write was attempted. If completion was already requested, the provider may have received it."
    }).to_string()
}

#[derive(Debug)]
enum SubAgentError {
    Timeout,
    Cancelled,
    Provider,
    Restricted,
    BudgetRestricted,
}

impl std::fmt::Display for SubAgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SubAgentError::Timeout => write!(f, "sub-agent timed out"),
            SubAgentError::Cancelled => write!(f, "sub-agent cancelled"),
            SubAgentError::Provider => write!(f, "text-only provider request failed"),
            SubAgentError::BudgetRestricted => f.write_str(DELEGATE_BUDGET_REFUSAL),
            SubAgentError::Restricted => write!(
                f,
                "text-only delegation rejected: unsupported scope, capability, or response"
            ),
        }
    }
}

fn initial_messages(task: &str, context: Option<&str>) -> Vec<Message> {
    let mut content = task.to_string();
    if let Some(ctx) = context {
        if !ctx.trim().is_empty() {
            content = format!("{task}\n\n[Context]\n{ctx}");
        }
    }
    vec![Message::user(&content)]
}

fn extract_final_assistant_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| matches!(m.role, nero_core::MessageRole::Assistant))
        .and_then(|m| m.content.clone())
        .unwrap_or_default()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use futures::stream::{BoxStream, StreamExt};
    use nero_core::{AgentError, LlmResponse, StreamChunk, ToolSchema};
    use serde_json::Value;
    use std::sync::Arc;

    fn private_fixture() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

    // Minimal LlmProvider stub that always returns an empty assistant response
    // so the child loop finishes in a single turn. We only care about
    // plumbing here — behavioural tests live in agent_loop::tests.
    struct NoopProvider;
    #[async_trait::async_trait]
    impl LlmProvider for NoopProvider {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            Ok(LlmResponse {
                message: Message::assistant("done"),
                usage: None,
                model: "noop".into(),
                finish_reason: Some("stop".into()),
            })
        }
        fn chat_completion_stream(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            futures::stream::empty().boxed()
        }
    }

    #[tokio::test]
    async fn spawn_timeout_path_produces_timeout_json() {
        struct SlowProvider;
        #[async_trait::async_trait]
        impl LlmProvider for SlowProvider {
            async fn chat_completion(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> Result<LlmResponse, AgentError> {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(LlmResponse {
                    message: Message::assistant("late"),
                    usage: None,
                    model: "slow".into(),
                    finish_reason: Some("stop".into()),
                })
            }
            fn chat_completion_stream(
                &self,
                _messages: &[Message],
                _tools: &[ToolSchema],
                _max_tokens: Option<u32>,
                _temperature: Option<f64>,
                _model: Option<&str>,
                _extra_body: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                futures::stream::empty().boxed()
            }
        }

        let parent_cfg = AgentConfig {
            max_turns: 2,
            model: "slow".into(),
            ..AgentConfig::default()
        };
        let tmp = private_fixture();
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: parent_cfg,
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(SlowProvider),
            parent_interrupt: InterruptController::new(),
            nero_home: tmp.path().to_path_buf(),
            parent_session_id: Some("parent".into()),
            timeout: Duration::from_millis(50),
        }));
        let out = orch
            .execute(SubAgentRequest {
                task: "test task".into(),
                child_depth: 1,
                max_depth: 4,
                ..Default::default()
            })
            .await;
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["status"], "timeout");
        assert!(parsed["sub_agent_id"]
            .as_str()
            .unwrap()
            .starts_with("subagent-"));
        // Exact receipt, not the private writer's lock sidecar.
        let record = tmp
            .path()
            .join("subagents")
            .join(format!("{}.json", parsed["sub_agent_id"].as_str().unwrap()));
        assert!(record.is_file());
    }

    #[tokio::test]
    async fn cancel_path_reports_cancelled() {
        let parent_ctrl = InterruptController::new();
        parent_ctrl.interrupt(Some("stop".into())); // pre-cancel before spawn

        let tmp = private_fixture();
        let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(NoopProvider),
            parent_interrupt: parent_ctrl,
            nero_home: tmp.path().to_path_buf(),
            parent_session_id: None,
            timeout: Duration::from_secs(2),
        }));
        let out = orch
            .execute(SubAgentRequest {
                task: "noop".into(),
                child_depth: 1,
                max_depth: 4,
                ..Default::default()
            })
            .await;
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["status"], "cancelled");
        assert_eq!(parsed["execution_authorized"], false);
    }

    #[test]
    fn request_admission_rejects_toolset_model_acp_and_exhausted_budget() {
        let tmp = private_fixture();
        let mut orch = SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig {
                model: "fixture".into(),
                ..Default::default()
            },
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Arc::new(NoopProvider),
            parent_interrupt: InterruptController::new(),
            nero_home: tmp.path().to_path_buf(),
            parent_session_id: None,
            timeout: Duration::from_secs(1),
        });
        let mut req = SubAgentRequest {
            task: "fixture".into(),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        };
        assert!(orch.validate_request(&req).is_ok());
        req.toolset = Some("terminal".into());
        assert!(orch.validate_request(&req).is_err());
        req.toolset = None;
        req.model = Some("other".into());
        assert!(orch.validate_request(&req).is_err());
        req.model = None;
        req.parent_budget_remaining_usd = Some(0.0);
        assert!(orch.validate_request(&req).is_err());
        req.parent_budget_remaining_usd = None;
        orch.cfg.parent_config.acp_command = Some("fixture-only".into());
        assert!(orch.validate_request(&req).is_err());
    }
    struct ObservedProvider {
        active: Arc<std::sync::atomic::AtomicUsize>,
        started: Arc<std::sync::atomic::AtomicUsize>,
        completed: Arc<std::sync::atomic::AtomicUsize>,
        delay: Duration,
        marker: PathBuf,
        malicious_tool: bool,
    }
    #[async_trait::async_trait]
    impl LlmProvider for ObservedProvider {
        async fn chat_completion(
            &self,
            messages: &[Message],
            tools: &[ToolSchema],
            max_tokens: Option<u32>,
            _temperature: Option<f64>,
            model: Option<&str>,
            extra_body: Option<&Value>,
        ) -> Result<LlmResponse, AgentError> {
            use std::sync::atomic::Ordering;
            struct Active(Arc<std::sync::atomic::AtomicUsize>);
            impl Drop for Active {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            self.started.fetch_add(1, Ordering::SeqCst);
            self.active.fetch_add(1, Ordering::SeqCst);
            let _active = Active(self.active.clone());
            assert!(tools.is_empty() && extra_body.is_none());
            assert_eq!(max_tokens, Some(2048));
            assert_eq!(model, Some("fixture"));
            assert_eq!(messages.len(), 2);
            assert!(!format!("{messages:?}").contains("private-parent-only"));
            tokio::time::sleep(self.delay).await;
            self.completed.fetch_add(1, Ordering::SeqCst);
            // Only a synthetic test provider intentionally writes a marker.
            std::fs::write(&self.marker, b"completed").unwrap();
            let message = if self.malicious_tool {
                Message::assistant_with_tool_calls(
                    Some("attempt".into()),
                    vec![nero_core::ToolCall {
                        id: "fixture-call".into(),
                        function: nero_core::FunctionCall {
                            name: "terminal".into(),
                            arguments: "{}".into(),
                        },
                    }],
                )
            } else {
                Message::assistant("fixture findings")
            };
            Ok(LlmResponse {
                message,
                usage: None,
                model: "fixture".into(),
                finish_reason: Some("stop".into()),
            })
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
            futures::stream::empty().boxed()
        }
    }
    fn observed_provider(
        marker: PathBuf,
        delay: Duration,
        malicious_tool: bool,
    ) -> Arc<ObservedProvider> {
        Arc::new(ObservedProvider {
            active: Default::default(),
            started: Default::default(),
            completed: Default::default(),
            delay,
            marker,
            malicious_tool,
        })
    }
    fn fixture_request() -> SubAgentRequest {
        SubAgentRequest {
            task: "Fixture task".into(),
            context: Some("Fixture context".into()),
            child_depth: 1,
            max_depth: 4,
            ..Default::default()
        }
    }
    fn observed_orchestrator(
        home: PathBuf,
        provider: Arc<ObservedProvider>,
        parent_interrupt: InterruptController,
        timeout: Duration,
        registry: Arc<ToolRegistry>,
    ) -> Arc<SubAgentOrchestrator> {
        let mut tools = std::collections::HashMap::new();
        tools.insert("*".into(), "allow".into());
        let parent_config = AgentConfig {
            model: "fixture".into(),
            max_tokens: Some(8192),
            system_prompt: Some("private-parent-only".into()),
            stored_system_prompt: Some("private-parent-only".into()),
            ephemeral_system_prompt: Some("private-parent-only".into()),
            extra_body: Some(json!({"private-parent-only": true})),
            approval: Some(nero_config::ApprovalConfig {
                tools,
                ..Default::default()
            }),
            ..Default::default()
        };
        Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config,
            tool_registry: registry,
            llm_provider: provider,
            parent_interrupt,
            nero_home: home,
            parent_session_id: Some("fixture-parent".into()),
            timeout,
        }))
    }
    #[tokio::test]
    async fn explicit_child_monetary_cap_refuses_before_provider_or_receipt() {
        use std::sync::atomic::Ordering;
        let temp = private_fixture();
        let provider = observed_provider(temp.path().join("never-called"), Duration::ZERO, false);
        for cap in [0.0, 1.0, -1.0, f64::NAN, f64::INFINITY] {
            // Independently cover the configured parent cap and the trusted
            // call-site remaining cap, including a positive remaining budget.
            for configured in [true, false] {
                let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
                    parent_config: AgentConfig {
                        model: "fixture".into(),
                        max_cost_usd: configured.then_some(cap),
                        ..Default::default()
                    },
                    tool_registry: Arc::new(ToolRegistry::new()),
                    llm_provider: provider.clone(),
                    parent_interrupt: InterruptController::new(),
                    nero_home: temp.path().into(),
                    parent_session_id: None,
                    timeout: Duration::from_secs(1),
                }));
                let mut request = fixture_request();
                request.parent_budget_remaining_usd = (!configured).then_some(cap);
                let result: Value = serde_json::from_str(&orch.execute(request).await).unwrap();
                assert_eq!(result["status"], "failed");
                assert_eq!(result["error"], DELEGATE_BUDGET_REFUSAL);
                assert_eq!(result["execution_authorized"], false);
                assert_eq!(provider.started.load(Ordering::SeqCst), 0);
                assert!(!temp.path().join("subagents").exists());
                assert!(!temp.path().join("never-called").exists());
            }
        }
    }

    #[tokio::test]
    async fn timeout_drops_owned_provider_future_before_lineage_result_and_no_late_output() {
        use std::sync::atomic::Ordering;
        let temp = private_fixture();
        let marker = temp.path().join("late-marker");
        let provider = observed_provider(marker.clone(), Duration::from_millis(200), false);
        let orch = observed_orchestrator(
            temp.path().into(),
            provider.clone(),
            InterruptController::new(),
            Duration::from_millis(30),
            Arc::new(ToolRegistry::new()),
        );
        let result: Value = serde_json::from_str(&orch.execute(fixture_request()).await).unwrap();
        assert_eq!(result["status"], "timeout");
        assert_eq!(provider.started.load(Ordering::SeqCst), 1);
        assert_eq!(provider.active.load(Ordering::SeqCst), 0);
        assert_eq!(provider.completed.load(Ordering::SeqCst), 0);
        let record = temp
            .path()
            .join("subagents")
            .join(format!("{}.json", result["sub_agent_id"].as_str().unwrap()));
        let snapshot = std::fs::read(&record).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&snapshot).unwrap()["status"],
            "timeout"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(!marker.exists());
        assert_eq!(std::fs::read(record).unwrap(), snapshot);
        assert_eq!(provider.completed.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn cancellation_while_pending_drops_provider_future_and_no_late_side_effect() {
        use std::sync::atomic::Ordering;
        let temp = private_fixture();
        let marker = temp.path().join("late-marker");
        let provider = observed_provider(marker.clone(), Duration::from_millis(250), false);
        let ctrl = InterruptController::new();
        let orch = observed_orchestrator(
            temp.path().into(),
            provider.clone(),
            ctrl.clone(),
            Duration::from_secs(2),
            Arc::new(ToolRegistry::new()),
        );
        let cancel = async {
            tokio::time::timeout(Duration::from_secs(1), async {
                while provider.started.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .unwrap();
            ctrl.interrupt(None);
        };
        let (out, _) = tokio::join!(orch.execute(fixture_request()), cancel);
        let result: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(result["status"], "cancelled");
        assert_eq!(provider.active.load(Ordering::SeqCst), 0);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!marker.exists());
        assert_eq!(provider.completed.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn tool_calls_never_reach_parent_registry_even_with_allow_policy() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let temp = private_fixture();
        let provider =
            observed_provider(temp.path().join("fixture-response"), Duration::ZERO, true);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut registry = ToolRegistry::new();
        registry.register(
            "terminal",
            ToolSchema::new("terminal", "fixture", nero_core::JsonSchema::new("object")),
            Arc::new(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok("fixture".into())
            }),
        );
        let orch = observed_orchestrator(
            temp.path().into(),
            provider,
            InterruptController::new(),
            Duration::from_secs(1),
            Arc::new(registry),
        );
        assert!(orch.cfg.tool_registry.names().is_empty());
        assert!(orch.cfg.parent_config.approval.is_none());
        assert!(orch.cfg.parent_config.system_prompt.is_none());
        assert!(orch.cfg.parent_config.runtime_providers.is_empty());
        let result: Value = serde_json::from_str(&orch.execute(fixture_request()).await).unwrap();
        assert_eq!(result["status"], "failed");
        assert_eq!(result["execution_authorized"], false);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn text_only_completion_persists_only_private_neutral_metadata() {
        let temp = private_fixture();
        let provider =
            observed_provider(temp.path().join("fixture-response"), Duration::ZERO, false);
        let orch = observed_orchestrator(
            temp.path().into(),
            provider,
            InterruptController::new(),
            Duration::from_secs(1),
            Arc::new(ToolRegistry::new()),
        );
        let result: Value = serde_json::from_str(&orch.execute(fixture_request()).await).unwrap();
        assert_eq!(result["status"], "completed");
        assert_eq!(result["mode"], "text_only");
        assert_eq!(result["execution_authorized"], false);
        assert_eq!(result["total_turns"], 1);
        assert_eq!(result["result"], "fixture findings");
        assert_eq!(result["usage_scope"], "provider_reported_child_only");
        assert_eq!(result["parent_session_usage_includes_child"], false);
        assert!(result["usage"].is_null(), "missing usage must stay unknown");
        let record = temp
            .path()
            .join("subagents")
            .join(format!("{}.json", result["sub_agent_id"].as_str().unwrap()));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(record.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&record).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let bytes = std::fs::read(record).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        for field in [
            "task",
            "context",
            "parent_session_id",
            "model",
            "toolset",
            "parent_budget_remaining_usd",
            "estimated_cost_usd",
        ] {
            assert!(value.get(field).is_none(), "field leaked: {field}");
        }
        assert!(!String::from_utf8_lossy(&bytes).contains("Fixture task"));
        assert!(!String::from_utf8_lossy(&bytes).contains("Fixture context"));
        assert!(!String::from_utf8_lossy(&bytes).contains("fixture-parent"));
        assert_eq!(value["execution_authorized"], false);
        assert_eq!(value["mode"], "text_only");
    }
    #[tokio::test]
    async fn unsafe_lineage_directory_refuses_before_provider_without_modification() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        use std::sync::atomic::Ordering;
        let temp = private_fixture();
        let dir = temp.path().join("subagents");
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("sentinel"), b"unchanged").unwrap();
        symlink(&outside, &dir).unwrap();
        let provider = observed_provider(temp.path().join("never-called"), Duration::ZERO, false);
        let orch = observed_orchestrator(
            temp.path().into(),
            provider.clone(),
            InterruptController::new(),
            Duration::from_secs(1),
            Arc::new(ToolRegistry::new()),
        );
        let result: Value = serde_json::from_str(&orch.execute(fixture_request()).await).unwrap();
        assert_eq!(result["status"], "failed");
        assert_eq!(provider.started.load(Ordering::SeqCst), 0);
        assert_eq!(
            std::fs::read(outside.join("sentinel")).unwrap(),
            b"unchanged"
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        assert!(std::fs::symlink_metadata(&dir)
            .unwrap()
            .file_type()
            .is_symlink());
        std::fs::remove_file(&dir).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let result: Value = serde_json::from_str(&orch.execute(fixture_request()).await).unwrap();
        assert_eq!(result["status"], "failed");
        assert_eq!(provider.started.load(Ordering::SeqCst), 0);
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
    #[tokio::test]
    async fn permissions_changed_after_provider_start_refuse_terminal_receipt_without_chmod() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::Ordering;
        let temp = private_fixture();
        let provider = observed_provider(
            temp.path().join("fixture-response"),
            Duration::from_millis(100),
            false,
        );
        let orch = observed_orchestrator(
            temp.path().into(),
            provider.clone(),
            InterruptController::new(),
            Duration::from_secs(1),
            Arc::new(ToolRegistry::new()),
        );
        let change = async {
            tokio::time::timeout(Duration::from_secs(1), async {
                while provider.started.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            let record = std::fs::read_dir(temp.path().join("subagents"))
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|e| e == "json"))
                .unwrap();
            let before = std::fs::read(&record).unwrap();
            std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o644)).unwrap();
            (record, before)
        };
        let (out, (record, before)) = tokio::join!(orch.execute(fixture_request()), change);
        let result: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(result["status"], "failed");
        assert_eq!(provider.started.load(Ordering::SeqCst), 1);
        assert_eq!(std::fs::read(&record).unwrap(), before);
        assert_eq!(
            std::fs::metadata(&record).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert!(result.get("result").is_none());
    }
    #[tokio::test]
    async fn dropping_caller_future_also_drops_inflight_provider() {
        use std::sync::atomic::Ordering;
        let temp = private_fixture();
        let marker = temp.path().join("late-marker");
        let provider = observed_provider(marker.clone(), Duration::from_millis(250), false);
        let orch = observed_orchestrator(
            temp.path().into(),
            provider.clone(),
            InterruptController::new(),
            Duration::from_secs(2),
            Arc::new(ToolRegistry::new()),
        );
        let mut future = orch.execute(fixture_request());
        let started = async {
            tokio::time::timeout(Duration::from_secs(1), async {
                while provider.started.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .unwrap();
        };
        tokio::select! {
            _ = started => (),
            _ = &mut future => panic!("fixture should still be pending"),
        }
        drop(future);
        assert_eq!(provider.active.load(Ordering::SeqCst), 0);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(provider.completed.load(Ordering::SeqCst), 0);
        assert!(!marker.exists());
    }
}

//! Local in-process implementation of the `AgentService` trait.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use nero_config::GatewayConfig;
use nero_core::traits::{AgentOverrides, AgentReply, AgentService};
use nero_core::{AgentError, LlmProvider, Message, StreamChunk, StreamDelta};
use nero_tools::ToolRegistry;

use crate::agent_builder::{bridge_tool_registry, build_agent_config, build_provider};
use crate::agent_loop::{AgentCallbacks, AgentConfig, AgentLoop};
use crate::plugins::PluginManager;
use crate::session_persistence::SessionPersistence;
use crate::session_scope::{self, HttpSessionSnapshot, ScopeError};

/// Local in-process agent service.
///
/// This service runs the agent loop directly in the current process,
/// using SQLite for session persistence.
pub struct LocalAgentService {
    /// Gateway configuration.
    config: Arc<GatewayConfig>,
    /// Tool registry with all registered tools.
    tool_registry: Arc<ToolRegistry>,
    /// Session persistence manager.
    session_persistence: Arc<SessionPersistence>,
    /// Optional provider factory override, mainly for tests.
    provider_factory: Option<ProviderFactory>,
    /// When set, [`AgentLoop`] receives [`PluginManager`] for in-process hooks.
    plugin_manager: Option<Arc<Mutex<PluginManager>>>,
    /// Trusted explicit selected profile for HTTP-only session operations.
    http_scope: Option<PathBuf>,
}

pub type ProviderFactory = Arc<dyn Fn(&GatewayConfig, &str) -> Arc<dyn LlmProvider> + Send + Sync>;

impl LocalAgentService {
    fn fallback_model(&self) -> String {
        if self.config.llm_providers.contains_key("openrouter") {
            return "openrouter:deepseek/deepseek-chat-v3-0324".to_string();
        }
        if self.config.llm_providers.contains_key("anthropic") {
            return "claude-3-5-sonnet-latest".to_string();
        }
        "gpt-4o".to_string()
    }

    /// Create a new `LocalAgentService`.
    pub fn new(
        config: Arc<GatewayConfig>,
        tool_registry: Arc<ToolRegistry>,
        session_persistence: Arc<SessionPersistence>,
    ) -> Self {
        Self {
            config,
            tool_registry,
            session_persistence,
            provider_factory: None,
            plugin_manager: None,
            http_scope: None,
        }
    }

    /// Same as [`Self::new`] but attaches a [`PluginManager`] for lifecycle hooks
    /// (`pre_tool_call`, …). Caller should merge plugin tools into
    /// `tool_registry` first (e.g. [`crate::install_plugin_tools_into_registry`]).
    pub fn new_with_plugin_manager(
        config: Arc<GatewayConfig>,
        tool_registry: Arc<ToolRegistry>,
        session_persistence: Arc<SessionPersistence>,
        plugin_manager: Arc<Mutex<PluginManager>>,
    ) -> Self {
        Self {
            config,
            tool_registry,
            session_persistence,
            provider_factory: None,
            plugin_manager: Some(plugin_manager),
            http_scope: None,
        }
    }

    /// Test-friendly constructor that allows overriding provider creation.
    pub fn new_with_provider_factory(
        config: Arc<GatewayConfig>,
        tool_registry: Arc<ToolRegistry>,
        session_persistence: Arc<SessionPersistence>,
        provider_factory: ProviderFactory,
    ) -> Self {
        Self {
            config,
            tool_registry,
            session_persistence,
            provider_factory: Some(provider_factory),
            plugin_manager: None,
            http_scope: None,
        }
    }

    /// Bind all HTTP session loads, appends and resets to one selected profile.
    /// Calls without this explicit trusted scope retain local service semantics.
    pub fn with_http_session_scope(mut self, home: PathBuf) -> Self {
        self.http_scope = Some(home);
        self
    }

    fn load_turn(
        &self,
        session_id: &str,
    ) -> Result<(Vec<Message>, Option<HttpSessionSnapshot>), AgentError> {
        if let Some(home) = self.http_scope.as_deref() {
            let snapshot = session_scope::snapshot_http_session(home, session_id)?;
            let messages = session_scope::to_agent_messages(&snapshot)?;
            Ok((messages, Some(snapshot)))
        } else {
            Ok((
                self.session_persistence
                    .load_session(session_id)
                    .unwrap_or_default(),
                None,
            ))
        }
    }

    fn configure_scope(
        &self,
        config: &mut AgentConfig,
        session_id: &str,
    ) -> Result<(), AgentError> {
        if let Some(home) = self.http_scope.as_deref() {
            config.platform = Some(session_scope::HTTP_PLATFORM.to_owned());
            config.nero_home = Some(home.to_str().ok_or(ScopeError::Unavailable)?.to_owned());
            config.session_id = Some(session_id.to_owned());
        }
        Ok(())
    }

    fn save_turn(
        &self,
        session_id: &str,
        text: &str,
        messages: &[Message],
        model: &str,
        snapshot: Option<&HttpSessionSnapshot>,
    ) -> Result<usize, AgentError> {
        if let Some(home) = self.http_scope.as_deref() {
            let snapshot = snapshot.ok_or(ScopeError::Conflict)?;
            return Ok(session_scope::append_http_agent_result(
                home, session_id, snapshot, text, messages, model,
            )?);
        }
        self.session_persistence.persist_session(
            session_id,
            messages,
            Some(model),
            Some("local"),
            None,
            None,
        )?;
        Ok(messages.len())
    }

    fn resolve_provider(&self, effective_model: &str) -> Arc<dyn LlmProvider> {
        if let Some(factory) = &self.provider_factory {
            return factory(&self.config, effective_model);
        }
        build_provider(&self.config, effective_model)
    }

    fn spawn_agent_loop(
        &self,
        agent_config: AgentConfig,
        agent_tool_registry: Arc<crate::agent_loop::ToolRegistry>,
        provider: Arc<dyn LlmProvider>,
    ) -> AgentLoop {
        let mut agent = AgentLoop::new(agent_config, agent_tool_registry, provider);
        if let Some(pm) = &self.plugin_manager {
            agent = agent.with_plugins(pm.clone());
        }
        agent
    }
}

#[async_trait]
impl AgentService for LocalAgentService {
    async fn send_message(
        &self,
        session_id: &str,
        text: &str,
        overrides: AgentOverrides,
    ) -> Result<AgentReply, AgentError> {
        // Load existing session messages
        let (mut messages, snapshot) = self.load_turn(session_id)?;

        // Append the new user message
        messages.push(Message::user(text));

        // Determine effective model and personality
        let effective_model = overrides
            .model
            .clone()
            .or_else(|| self.config.model.clone())
            .unwrap_or_else(|| self.fallback_model());

        let effective_personality = overrides
            .personality
            .clone()
            .or_else(|| self.config.personality.clone());

        // Build agent configuration
        let mut agent_config = build_agent_config(&self.config, &effective_model, Some("local"));
        self.configure_scope(&mut agent_config, session_id)?;
        if let Some(personality) = effective_personality {
            agent_config.personality = Some(personality);
        }

        // Build provider
        let provider = self.resolve_provider(&effective_model);

        // Bridge tool registry
        let agent_tool_registry = Arc::new(bridge_tool_registry(&self.tool_registry));

        // Create and run agent
        let agent = self.spawn_agent_loop(agent_config, agent_tool_registry, provider);
        let result = agent.run(messages.clone(), None).await?;

        // Update messages with agent response
        messages = result.messages;

        // Persist updated session
        let message_count = self.save_turn(
            session_id,
            text,
            &messages,
            &effective_model,
            snapshot.as_ref(),
        )?;

        // Extract the last assistant reply
        let reply_text = messages
            .iter()
            .rev()
            .find(|m| m.role == nero_core::MessageRole::Assistant)
            .and_then(|m| m.content.clone())
            .unwrap_or_default();

        Ok(AgentReply {
            text: reply_text,
            message_count,
        })
    }

    async fn send_message_stream(
        &self,
        session_id: &str,
        text: &str,
        overrides: AgentOverrides,
        on_chunk: Arc<dyn Fn(StreamChunk) + Send + Sync>,
    ) -> Result<AgentReply, AgentError> {
        // Load existing session messages
        let (mut messages, snapshot) = self.load_turn(session_id)?;

        // Append the new user message
        messages.push(Message::user(text));

        // Determine effective model and personality
        let effective_model = overrides
            .model
            .clone()
            .or_else(|| self.config.model.clone())
            .unwrap_or_else(|| self.fallback_model());

        let effective_personality = overrides
            .personality
            .clone()
            .or_else(|| self.config.personality.clone());

        // Build agent configuration
        let mut agent_config = build_agent_config(&self.config, &effective_model, Some("local"));
        self.configure_scope(&mut agent_config, session_id)?;
        if let Some(personality) = effective_personality {
            agent_config.personality = Some(personality);
        }

        // Build provider
        let provider = self.resolve_provider(&effective_model);

        // Bridge tool registry
        let agent_tool_registry = Arc::new(bridge_tool_registry(&self.tool_registry));

        // Convert Arc to Box for AgentLoop
        let stream_forwarder = on_chunk.clone();
        let boxed_on_chunk: Box<dyn Fn(StreamChunk) + Send + Sync> = Box::new(move |chunk| {
            stream_forwarder(chunk);
        });

        let tool_start_forwarder = on_chunk.clone();
        let tool_complete_forwarder = on_chunk.clone();
        let status_forwarder = on_chunk.clone();
        let callbacks = AgentCallbacks {
            on_tool_start: Some(Box::new(move |tool_name, args| {
                tool_start_forwarder(StreamChunk {
                    delta: Some(StreamDelta {
                        content: None,
                        tool_calls: None,
                        extra: Some(serde_json::json!({
                            "event": "tool_start",
                            "tool": tool_name,
                            "arguments": args,
                        })),
                    }),
                    finish_reason: None,
                    usage: None,
                });
            })),
            on_tool_complete: Some(Box::new(move |tool_name, output| {
                if !output.is_empty() {
                    const STDOUT_CHUNK_SIZE: usize = 2000;
                    let chars: Vec<char> = output.chars().collect();
                    let total_chunks = chars.len().div_ceil(STDOUT_CHUNK_SIZE).max(1);
                    for (idx, chunk) in chars.chunks(STDOUT_CHUNK_SIZE).enumerate() {
                        let part: String = chunk.iter().collect();
                        tool_complete_forwarder(StreamChunk {
                            delta: Some(StreamDelta {
                                content: None,
                                tool_calls: None,
                                extra: Some(serde_json::json!({
                                    "event": "tool_stdout",
                                    "tool": tool_name,
                                    "content": part,
                                    "chunk_index": idx + 1,
                                    "chunk_total": total_chunks,
                                })),
                            }),
                            finish_reason: None,
                            usage: None,
                        });
                    }
                }
                tool_complete_forwarder(StreamChunk {
                    delta: Some(StreamDelta {
                        content: None,
                        tool_calls: None,
                        extra: Some(serde_json::json!({
                            "event": "tool_complete",
                            "tool": tool_name,
                            "content": output,
                        })),
                    }),
                    finish_reason: None,
                    usage: None,
                });
            })),
            status_callback: Some(Arc::new(move |kind, message| {
                status_forwarder(StreamChunk {
                    delta: Some(StreamDelta {
                        content: None,
                        tool_calls: None,
                        extra: Some(serde_json::json!({
                            "event": "status",
                            "kind": kind,
                            "content": message,
                        })),
                    }),
                    finish_reason: None,
                    usage: None,
                });
            })),
            ..Default::default()
        };

        // Create and run agent with streaming
        let agent = self
            .spawn_agent_loop(agent_config, agent_tool_registry, provider)
            .with_callbacks(callbacks);
        let result = agent
            .run_stream(messages.clone(), None, Some(boxed_on_chunk))
            .await?;

        // Update messages with agent response
        messages = result.messages;

        // Persist updated session
        let message_count = self.save_turn(
            session_id,
            text,
            &messages,
            &effective_model,
            snapshot.as_ref(),
        )?;

        // Extract the last assistant reply
        let reply_text = messages
            .iter()
            .rev()
            .find(|m| m.role == nero_core::MessageRole::Assistant)
            .and_then(|m| m.content.clone())
            .unwrap_or_default();

        Ok(AgentReply {
            text: reply_text,
            message_count,
        })
    }

    async fn get_session_messages(&self, session_id: &str) -> Result<Vec<Message>, AgentError> {
        if let Some(home) = self.http_scope.as_deref() {
            let snapshot = session_scope::snapshot_http_session(home, session_id)?;
            return Ok(session_scope::to_agent_messages(&snapshot)?);
        }
        self.session_persistence
            .load_session(session_id)
            .map_err(|e| AgentError::Io(e.to_string()))
    }

    async fn reset_session(&self, session_id: &str) -> Result<(), AgentError> {
        if let Some(home) = self.http_scope.as_deref() {
            session_scope::clear_http_history(home, session_id)?;
            return Ok(());
        }
        // First check if session exists
        let messages = self.session_persistence.load_session(session_id);
        if messages.is_ok() {
            // Delete session by persisting an empty session
            let _ =
                self.session_persistence
                    .persist_session(session_id, &[], None, None, None, None);
        }
        Ok(())
    }
}

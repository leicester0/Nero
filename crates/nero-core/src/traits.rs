use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::{AgentError, GatewayError, ToolError};
use crate::tool_schema::ToolSchema;
use crate::types::{CommandOutput, LlmResponse, Message, Skill, SkillMeta, SupportingText, StreamChunk};

// ---------------------------------------------------------------------------
// LlmProvider
// ---------------------------------------------------------------------------

/// Trait for LLM provider backends.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Trusted host implementation's actual immutable reviewed local route
    /// and full endpoint. Default unbound; no model input can assert this.
    /// Ordinary provider adapters must leave this absent. Implementations
    /// that opt in must derive it from their actual guarded transport.
    fn reviewed_local_destination(&self) -> Option<(String, String)> {
        None
    }

    /// Perform a single chat completion request.
    async fn chat_completion(
        &self,
        messages: &[crate::types::Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError>;

    /// Perform a streaming chat completion, returning a stream of chunks.
    fn chat_completion_stream(
        &self,
        messages: &[crate::types::Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>>;
}

// ---------------------------------------------------------------------------
// ToolHandler
// ---------------------------------------------------------------------------

/// Trait for tool execution handlers.
#[async_trait]
pub trait ToolHandler: Send + Sync {
    /// Execute the tool with the given parameters.
    async fn execute(&self, params: Value) -> Result<String, ToolError>;

    /// Return the schema describing this tool's parameters.
    fn schema(&self) -> ToolSchema;
}

// ---------------------------------------------------------------------------
// PlatformAdapter
// ---------------------------------------------------------------------------

/// Parse mode for platform messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseMode {
    Plain,
    Markdown,
    Html,
}

/// Trait for platform communication adapters (Telegram, Discord, etc.).
#[async_trait]
pub trait PlatformAdapter: Send + Sync {
    /// Start the platform adapter (connect, begin listening).
    async fn start(&self) -> Result<(), GatewayError>;

    /// Stop the platform adapter gracefully.
    async fn stop(&self) -> Result<(), GatewayError>;

    /// Send a text message to a chat.
    async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError>;

    /// Edit an existing message.
    async fn edit_message(
        &self,
        chat_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), GatewayError>;

    /// Send a file to a chat with an optional caption.
    async fn send_file(
        &self,
        chat_id: &str,
        file_path: &str,
        caption: Option<&str>,
    ) -> Result<(), GatewayError>;

    /// Check whether the adapter is currently running.
    fn is_running(&self) -> bool;

    /// Return the name of this platform (e.g. "telegram", "discord").
    fn platform_name(&self) -> &str;

    /// Periodic maintenance: prune token caches, dedup maps, etc.
    ///
    /// Default is a no-op. Adapters with long-lived in-memory caches should
    /// override this so gateway cleanup watchers can reclaim memory.
    async fn maintenance_prune(&self) {}
}

// ---------------------------------------------------------------------------
// TerminalBackend
// ---------------------------------------------------------------------------

/// Trait for terminal / shell backend implementations.
#[async_trait]
pub trait TerminalBackend: Send + Sync {
    /// Execute a command in the terminal.
    async fn execute_command(
        &self,
        command: &str,
        timeout: Option<u64>,
        workdir: Option<&str>,
        background: bool,
        pty: bool,
    ) -> Result<CommandOutput, AgentError>;

    /// Read a file's contents (with optional offset and line limit).
    async fn read_file(
        &self,
        path: &str,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, AgentError>;

    /// Write content to a file.
    async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError>;

    /// Check whether a file exists at the given path.
    async fn file_exists(&self, path: &str) -> Result<bool, AgentError>;
}

// ---------------------------------------------------------------------------
// MemoryProvider
// ---------------------------------------------------------------------------

/// Trait for key-value memory storage backends.
#[async_trait]
pub trait MemoryProvider: Send + Sync {
    /// Save a value under a namespace + key.
    async fn save(&self, namespace: &str, key: &str, value: &str) -> Result<(), AgentError>;

    /// Load a value from a namespace + key.
    async fn load(&self, namespace: &str, key: &str) -> Result<Option<String>, AgentError>;

    /// List all namespaces.
    async fn list_namespaces(&self) -> Result<Vec<String>, AgentError>;

    /// Delete a value from a namespace + key.
    async fn delete(&self, namespace: &str, key: &str) -> Result<(), AgentError>;
}

// ---------------------------------------------------------------------------
// SkillProvider
// ---------------------------------------------------------------------------

/// Trait for skill management backends.
#[async_trait]
pub trait SkillProvider: Send + Sync {
    /// Create a new skill.
    async fn create_skill(
        &self,
        name: &str,
        content: &str,
        category: Option<&str>,
    ) -> Result<Skill, AgentError>;

    /// Explicit reviewed text-only import into a selected local profile.
    async fn review_text_skill_import(&self,_name:&str,_raw:&str)->Result<serde_json::Value,AgentError>{
        Err(AgentError::Config("Reviewed text skill import unavailable".into()))
    }
    async fn import_text_skill(&self,_name:&str,_raw:&str,_token:&str)->Result<(),AgentError>{
        Err(AgentError::Config("Reviewed text skill import unavailable".into()))
    }

    /// Explicit bounded supplied reference-only bundle import; unsupported
    /// or direct dispatch providers must refuse.
    async fn review_skill_bundle_import(&self,_name:&str,_raw:&str,_refs:&[(String,String)])->Result<serde_json::Value,AgentError>{
        Err(AgentError::Config("Reviewed text bundle unavailable".into()))
    }
    async fn import_skill_bundle(&self,_name:&str,_raw:&str,_refs:&[(String,String)],_token:&str)->Result<(),AgentError>{
        Err(AgentError::Config("Reviewed text bundle unavailable".into()))
    }

    /// Get a skill by name.
    async fn get_skill(&self, name: &str) -> Result<Option<Skill>, AgentError>;

    /// View a skill with an opaque, provider-issued exact revision for a
    /// host-reviewed targeted patch. Providers without CAS support return no revision.
    async fn get_skill_with_revision(&self, name: &str) -> Result<Option<(Skill, Option<String>)>, AgentError> {
        Ok(self.get_skill(name).await?.map(|skill| (skill,None)))
    }

    /// Apply a unique targeted body edit only against the exact reviewed revision.
    /// The default fails closed; never emulate CAS via get/update.
    /// Explicit reviewed description view/update. Unsupported providers refuse.
    async fn review_skill_description(&self,_name:&str)->Result<serde_json::Value,AgentError>{
        Err(AgentError::Config("Reviewed skill description unavailable".into()))
    }
    async fn preview_skill_description_patch(&self,_name:&str,_revision:&str,_old:&str,_new:&str)->Result<serde_json::Value,AgentError>{
        Err(AgentError::Config("Reviewed description patch preview unavailable".into()))
    }
    async fn patch_skill_description(&self,_name:&str,_revision:&str,_old:&str,_new:&str)->Result<(),AgentError>{
        Err(AgentError::Config("Reviewed skill description patch unavailable".into()))
    }
    async fn patch_skill(&self, _name: &str, _expected_revision: &str, _old: &str, _new: &str) -> Result<Skill, AgentError> {
        Err(AgentError::Config("Reviewed targeted skill patch unsupported by this provider".into()))
    }

    /// Explicit host-reviewed local text attachments. Unsupported providers
    /// refuse; do not emulate with arbitrary filesystem tools.
    /// Reviewed metadata-only local portability assessment. No activation, installation or runtime verification.
    async fn skill_compatibility_summary(&self,_name:&str)->Result<serde_json::Value,AgentError>{
        Err(AgentError::Config("Reviewed skill compatibility summary unavailable".into()))
    }
    async fn list_supporting_text(&self,_name:&str)->Result<Vec<String>,AgentError>{
        Err(AgentError::Config("Reviewed skill supporting text unavailable".into()))
    }
    async fn read_supporting_text(&self,_name:&str,_file_path:&str)->Result<SupportingText,AgentError>{
        Err(AgentError::Config("Reviewed skill supporting text unavailable".into()))
    }
    async fn review_absent_supporting_text(&self,_name:&str,_file_path:&str)->Result<String,AgentError>{
        Err(AgentError::Config("Reviewed supporting text creation unavailable".into()))
    }
    async fn create_supporting_text(&self,_name:&str,_file_path:&str,_token:&str,_content:&str)->Result<(),AgentError>{
        Err(AgentError::Config("Reviewed supporting text creation unavailable".into()))
    }
    async fn review_supporting_quarantine(&self,_name:&str,_file_path:&str)->Result<String,AgentError>{
        Err(AgentError::Config("Reviewed supporting text quarantine unavailable".into()))
    }
    /// Quarantine one exact reviewed text file without deleting its bytes.
    async fn quarantine_supporting_text(&self,_name:&str,_file_path:&str,_revision:&str)->Result<String,AgentError>{
        Err(AgentError::Config("Reviewed supporting text quarantine unavailable".into()))
    }
    async fn replace_supporting_text(&self,_name:&str,_file_path:&str,_revision:&str,_content:&str)->Result<(),AgentError>{
        Err(AgentError::Config("Reviewed skill supporting text unavailable".into()))
    }

    /// List all skills with metadata.
    async fn list_skills(&self) -> Result<Vec<SkillMeta>, AgentError>;

    /// Update an existing skill's content.
    async fn update_skill(&self, name: &str, content: &str) -> Result<Skill, AgentError>;

    /// Delete a skill by name.
    async fn delete_skill(&self, name: &str) -> Result<(), AgentError>;
}

// ---------------------------------------------------------------------------
// AgentOverrides / AgentReply
// ---------------------------------------------------------------------------

/// Optional overrides for a single agent request.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentOverrides {
    pub model: Option<String>,
    pub personality: Option<String>,
}

/// Reply from an agent execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentReply {
    /// The assistant's text response.
    pub text: String,
    /// Total message count in the session after this exchange.
    pub message_count: usize,
}

// ---------------------------------------------------------------------------
// AgentService
// ---------------------------------------------------------------------------

/// Abstraction for agent execution — callers are agnostic about
/// whether the agent runs in-process or remotely.
#[async_trait]
pub trait AgentService: Send + Sync {
    /// Trusted host integration contract for sharing an existing native HTTP
    /// session store. Implementations may opt in only if the exact selected
    /// profile's pre-dispatch durable claim covers all provider/tool execution
    /// (including cancellation and detached work), and writes compare that
    /// claim + session generation atomically. Remote/unverified adapters are
    /// denied native legacy dispatch by default, not silently treated as safe.
    fn owns_native_http_turn_claims(&self, _home: &std::path::Path) -> bool { false }

    /// Send a message to a session and get the reply.
    async fn send_message(
        &self,
        session_id: &str,
        text: &str,
        overrides: AgentOverrides,
    ) -> Result<AgentReply, AgentError>;

    /// Send a message and stream back chunks followed by a final reply.
    async fn send_message_stream(
        &self,
        session_id: &str,
        text: &str,
        overrides: AgentOverrides,
        on_chunk: Arc<dyn Fn(StreamChunk) + Send + Sync>,
    ) -> Result<AgentReply, AgentError>;

    /// Get all messages for a session.
    async fn get_session_messages(&self, session_id: &str) -> Result<Vec<Message>, AgentError>;

    /// Clear a session's message history.
    async fn reset_session(&self, session_id: &str) -> Result<(), AgentError>;
}

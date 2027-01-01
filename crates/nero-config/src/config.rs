//! Gateway configuration: the top-level config struct and its sub-types.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use nero_core::BudgetConfig;

use crate::platform::PlatformConfig;
use crate::session::SessionConfig;
use crate::streaming::StreamingConfig;

// ---------------------------------------------------------------------------
// GatewayConfig
// ---------------------------------------------------------------------------

/// Top-level configuration for the nero gateway.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayConfig {
    /// Default LLM model identifier (e.g. "gpt-4o", "claude-3-opus").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    /// Personality / persona name to load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personality: Option<String>,

    /// Maximum agent conversation turns before forced stop.
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,

    /// Custom system prompt override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,

    /// List of enabled tool names. Defaults to all core tools.
    #[serde(default = "default_tools")]
    pub tools: Vec<String>,

    /// Budget limits for tool output.
    #[serde(default)]
    pub budget: BudgetConfig,

    /// Per-platform configuration (keyed by platform name, e.g. "discord").
    #[serde(default)]
    pub platforms: HashMap<String, PlatformConfig>,

    /// Session management settings.
    #[serde(default)]
    pub session: SessionConfig,

    /// Streaming / progressive-output settings.
    #[serde(default)]
    pub streaming: StreamingConfig,

    /// Explicit selected-private-profile opt-in for the separate local-only
    /// native UTC read pilot. Off by default; never enables ordinary tools.
    #[serde(default)]
    pub native_utc_pilot: bool,

    /// Separate selected-profile opt-in for an optional second, explicitly
    /// reviewed local model response after the UTC read. Default off.
    #[serde(default)]
    pub native_utc_reply_pilot: bool,

    /// Separate opt-in for the reviewed native AgentLoop host. Only explicitly
    /// selected unauthenticated local routes are eligible; ordinary text and
    /// other tools are unaffected.
    #[serde(default)]
    pub native_reviewed_agent: bool,
    /// UI preference only: review selected conversation history for this
    /// exact local route. Never grants a model request or tools by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_reviewed_history: Option<ReviewedHistoryPreference>,
    /// Held exact owner-reviewed normal profile context preference. The
    /// presence is checked against raw private YAML, not Option alone.
    #[serde(default,skip_serializing_if="Option::is_none",deserialize_with="crate::profile_context_policy::deserialize_preference")]
    pub native_reviewed_profile_context:Option<crate::profile_context_policy::ReviewedProfileContextPreference>,
    /// Explicit conversation default for the selected private profile and
    /// reviewed local route. Absent on older profiles; never an implicit
    /// migration from on-demand Agent capability or a tool permission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_conversation_default: Option<ReviewedConversationPreference>,

    /// Held timing metadata only. Absent is the legacy five-second bound.
    /// Never changes provider selection, approval or mutation authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_reviewed_timing: Option<ReviewedAgentTimingPreference>,

    /// Terminal / command-execution backend settings.
    #[serde(default)]
    pub terminal: TerminalConfig,

    /// Web-tool backend selection (`backend`, `use_gateway`, ...).
    #[serde(default)]
    pub web: ToolCapabilityConfig,

    /// Image-generation backend selection (`provider`, `use_gateway`, ...).
    #[serde(default)]
    pub image_gen: ToolCapabilityConfig,

    /// Text-to-speech backend selection (`provider`, `use_gateway`, ...).
    #[serde(default)]
    pub tts: ToolCapabilityConfig,

    /// Browser automation backend selection (`cloud_provider`, `use_gateway`, ...).
    #[serde(default)]
    pub browser: ToolCapabilityConfig,

    /// Named LLM provider configurations.
    #[serde(default)]
    pub llm_providers: HashMap<String, LlmProviderConfig>,
    /// Owner-reviewed managed local model catalog, not an authorization.
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub native_provider_catalog:Option<crate::provider_model_setup::NativeProviderCatalog>,
    /// Held inactive HTTPS metadata only; never an executable provider.
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub native_https_provider_catalog:Option<crate::reviewed_https::NativeHttpsCatalog>,
    /// Held explicit HTTPS ChatOnly preference; not the selected local model or authorization.
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub native_https_chat_choice:Option<crate::reviewed_https::ReviewedHttpsChatChoice>,

    /// Optional per-turn smart model routing (cheap-vs-strong).
    #[serde(default)]
    pub smart_model_routing: SmartModelRoutingConfig,

    /// Optional HTTP/SOCKS proxy settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyConfig>,

    /// Approval / safety-gate settings.
    #[serde(default)]
    pub approval: ApprovalConfig,

    /// Skills enable/disable configuration.
    #[serde(default)]
    pub skills: SkillsSettings,

    /// Tools enable/disable and per-tool configuration.
    #[serde(default)]
    pub tools_config: ToolsSettings,

    /// MCP server connection configuration.
    #[serde(default)]
    pub mcp_servers: Vec<McpServerEntry>,

    /// Profile system: selected profile and named profile files.
    #[serde(default)]
    pub profile: ProfileConfig,

    /// Agent loop nudges + background review (parity with Python `memory` / `skills` cadence).
    #[serde(default)]
    pub agent: AgentLoopBehaviorConfig,

    /// Override for the nero home directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_dir: Option<String>,
}

#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedHistoryPreference{
    pub route:String,
    pub model:String,
    pub endpoint:String,
}

#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="snake_case")]
pub enum ConversationChoice{AgentDefault,ChatOnly}

#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedConversationPreference{
    pub choice:ConversationChoice,
    pub route:String,
    pub model:String,
    pub endpoint:String,
    /// Domain-separated physical profile binding; not a credential or
    /// authorization token, and never used to admit a provider on its own.
    pub profile_binding:String,
}

#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="snake_case")]
pub enum AgentTimingChoice{Standard,ReadOnlySlow}

#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedAgentTimingPreference{
    pub choice:AgentTimingChoice,
    pub route:String,
    pub model:String,
    pub endpoint:String,
    pub profile_binding:String,
    /// Private complete configuration binding, excluding only this field.
    /// Not a credential, grant or public model metadata.
    pub config_binding:String,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            model: None,
            personality: None,
            max_turns: default_max_turns(),
            system_prompt: None,
            tools: default_tools(),
            budget: BudgetConfig::default(),
            platforms: HashMap::new(),
            session: SessionConfig::default(),
            streaming: StreamingConfig::default(),
            native_utc_pilot: false,
            native_utc_reply_pilot: false,
            native_reviewed_agent: false,
            native_reviewed_history: None,
            native_reviewed_profile_context:None,
            native_conversation_default: None,
            native_reviewed_timing:None,
            terminal: TerminalConfig::default(),
            web: ToolCapabilityConfig::default(),
            image_gen: ToolCapabilityConfig::default(),
            tts: ToolCapabilityConfig::default(),
            browser: ToolCapabilityConfig::default(),
            llm_providers: HashMap::new(),
            native_provider_catalog:None,
            native_https_provider_catalog:None,
            native_https_chat_choice:None,
            smart_model_routing: SmartModelRoutingConfig::default(),
            proxy: None,
            approval: ApprovalConfig::default(),
            skills: SkillsSettings::default(),
            tools_config: ToolsSettings::default(),
            mcp_servers: Vec::new(),
            profile: ProfileConfig::default(),
            agent: AgentLoopBehaviorConfig::default(),
            home_dir: None,
        }
    }
}

// ---------------------------------------------------------------------------
// AgentLoopBehaviorConfig (Python-shaped nudge + background review)
// ---------------------------------------------------------------------------

/// Mirrors Python defaults: `memory.nudge_interval` / `skills.creation_nudge_interval`,
/// and implicit background memory/skill review when those intervals fire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentLoopBehaviorConfig {
    #[serde(default = "default_agent_memory_nudge_interval")]
    pub memory_nudge_interval: u32,
    #[serde(default = "default_agent_skill_nudge_interval")]
    pub skill_creation_nudge_interval: u32,
    /// When true (default), spawn the extra LLM pass for memory/skill review — Python has no master off-switch.
    #[serde(default = "default_agent_background_review_enabled")]
    pub background_review_enabled: bool,
}

fn default_agent_memory_nudge_interval() -> u32 {
    10
}

fn default_agent_skill_nudge_interval() -> u32 {
    10
}

fn default_agent_background_review_enabled() -> bool {
    true
}

impl Default for AgentLoopBehaviorConfig {
    fn default() -> Self {
        Self {
            memory_nudge_interval: default_agent_memory_nudge_interval(),
            skill_creation_nudge_interval: default_agent_skill_nudge_interval(),
            background_review_enabled: default_agent_background_review_enabled(),
        }
    }
}

fn default_max_turns() -> u32 {
    30
}

fn default_tools() -> Vec<String> {
    vec![
        "bash".into(),
        "read".into(),
        "write".into(),
        "edit".into(),
        "glob".into(),
        "grep".into(),
        "web_search".into(),
        "web_fetch".into(),
    ]
}

// ---------------------------------------------------------------------------
// LlmProviderConfig
// ---------------------------------------------------------------------------

/// Configuration for a named LLM provider endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LlmProviderConfig {
    /// API key (or env-var reference like "${MY_API_KEY}").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,

    /// Base URL for the provider API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,

    /// Optional external-process command used by runtime-provider resolvers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,

    /// Optional external-process argv tail.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,

    /// Default model to use for this provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    /// Maximum tokens in the completion response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,

    /// Sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,

    /// Extra JSON body fields forwarded to the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Value>,

    /// Requests-per-minute rate limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<u32>,

    /// Pool of credential identifiers for rotation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_pool: Vec<String>,

    /// OAuth2 token endpoint used for refresh flows (e.g. openai-codex, qwen-oauth).
    /// When unset, falls back to provider-specific `NERO_<PROVIDER>_OAUTH_TOKEN_URL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_token_url: Option<String>,

    /// OAuth2 client_id used for refresh flows.
    /// When unset, falls back to provider-specific `NERO_<PROVIDER>_OAUTH_CLIENT_ID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,

    /// Preferred upstream provider order (OpenRouter-specific).
    /// e.g. ["DeepInfra", "Together"]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_order: Vec<String>,
}

// ---------------------------------------------------------------------------
// SmartModelRoutingConfig
// ---------------------------------------------------------------------------

/// Route short/simple turns to a cheaper model while preserving the primary model
/// for complex prompts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmartModelRoutingConfig {
    /// Master switch.
    #[serde(default)]
    pub enabled: bool,
    /// Max chars for a message to be considered "simple".
    #[serde(default = "default_max_simple_chars")]
    pub max_simple_chars: usize,
    /// Max words for a message to be considered "simple".
    #[serde(default = "default_max_simple_words")]
    pub max_simple_words: usize,
    /// Optional cheap route target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cheap_model: Option<CheapModelRouteConfig>,
}

impl Default for SmartModelRoutingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_simple_chars: default_max_simple_chars(),
            max_simple_words: default_max_simple_words(),
            cheap_model: None,
        }
    }
}

/// Cheap route target details.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CheapModelRouteConfig {
    /// Optional provider; when set and `model` lacks provider prefix, runtime
    /// can compose `<provider>:<model>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Model slug (required for routing to activate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional endpoint override (reserved for parity with Python config shape).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Optional env var name for api key (reserved for parity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}

fn default_max_simple_chars() -> usize {
    160
}

fn default_max_simple_words() -> usize {
    28
}

// ---------------------------------------------------------------------------
// TerminalConfig / TerminalBackendType
// ---------------------------------------------------------------------------

/// Which backend to use for terminal/command execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum TerminalBackendType {
    #[default]
    Local,
    Docker,
    Ssh,
    Daytona,
    Modal,
    Singularity,
}

/// Configuration for terminal/command-execution backends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalConfig {
    /// Which backend type to use.
    #[serde(default)]
    pub backend: TerminalBackendType,

    /// Timeout in seconds for a single command.
    #[serde(default = "default_terminal_timeout")]
    pub timeout: u64,

    /// Maximum output size in bytes.
    #[serde(default = "default_max_output_size")]
    pub max_output_size: usize,

    /// Direct-vs-managed preference when `backend = modal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal_mode: Option<String>,

    /// Working directory override for command execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            backend: TerminalBackendType::default(),
            timeout: default_terminal_timeout(),
            max_output_size: default_max_output_size(),
            modal_mode: None,
            workdir: None,
        }
    }
}

fn default_terminal_timeout() -> u64 {
    120
}

fn default_max_output_size() -> usize {
    1_048_576 // 1 MiB
}

// ---------------------------------------------------------------------------
// ApprovalConfig
// ---------------------------------------------------------------------------

/// Approval / safety-gate settings for dangerous operations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ApprovalConfig {
    /// Whether the approval gate is enabled.
    #[serde(default)]
    pub enabled: bool,

    /// List of command patterns that are considered dangerous.
    #[serde(default)]
    pub dangerous_commands: Vec<String>,

    /// Whether to require explicit approval for all tool calls.
    #[serde(default)]
    pub require_approval: bool,

    /// Commands matching whitelist bypass confirmation.
    #[serde(default)]
    pub whitelist_commands: Vec<String>,

    /// Per-tool policy. Exact names and "*" are supported. Values are
    /// "deny", "ask", or "allow". Deny wins over all other rules; allow
    /// never bypasses the mandatory approval floor for consequential tools.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub tools: HashMap<String, String>,
}

/// Shared shape for tool-capability routing config copied from Python's
/// `config.yaml` sections such as `web`, `tts`, `image_gen`, and `browser`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToolCapabilityConfig {
    /// Generic backend selector (`web.backend`, etc).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Generic provider selector (`tts.provider`, `image_gen.provider`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Browser-specific cloud provider selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_provider: Option<String>,
    /// When true, prefer the operator-configured Tool Gateway over direct credentials.
    #[serde(default)]
    pub use_gateway: bool,
}

/// Skills configuration for an owner-selected profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillsSettings {
    // Kept for existing config compatibility. Disabled entries always win;
    // an enabled name cannot override a global or per-platform disabled name.
    #[serde(default, deserialize_with = "deserialize_skill_names")]
    pub enabled: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_skill_names")]
    pub disabled: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_platform_skill_names")]
    pub platform_disabled: HashMap<String, Vec<String>>,
    /// Host-only failure marker. Never accepted from or written to config.
    #[serde(skip, default = "skill_policy_available")]
    pub policy_available: bool,
}

fn skill_policy_available() -> bool { true }

impl Default for SkillsSettings {
    fn default() -> Self {
        Self { enabled: Vec::new(), disabled: Vec::new(), platform_disabled: HashMap::new(), policy_available: true }
    }
}

/// Normalize null, scalar, YAML/list and quoted list strings without
/// accidentally interpreting a scalar as individual characters. Reject
/// malformed or non-string entries rather than silently enabling skills.
fn normalized_skill_names(value: serde_json::Value) -> Result<Vec<String>, String> {
    let names = match value {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::String(s) if s.trim_start().starts_with('[') => {
            serde_yaml::from_str::<Vec<String>>(&s).map_err(|_| "Invalid skill name list".to_owned())?
        }
        serde_json::Value::String(s) => vec![s],
        serde_json::Value::Array(values) => values.into_iter().map(|v| match v {
            serde_json::Value::String(s) => Ok(s),
            _ => Err("Skill names must be strings".to_owned()),
        }).collect::<Result<Vec<_>, _>>()?,
        _ => return Err("Skills policy must name skills as strings or lists".to_owned()),
    };
    let mut seen = std::collections::HashSet::new();
    Ok(names.into_iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty() && seen.insert(s.clone())).collect())
}

fn deserialize_skill_names<'de, D>(d: D) -> Result<Vec<String>, D::Error> where D: serde::Deserializer<'de> {
    let value = serde_json::Value::deserialize(d)?;
    normalized_skill_names(value).map_err(serde::de::Error::custom)
}
fn deserialize_platform_skill_names<'de, D>(d: D) -> Result<HashMap<String, Vec<String>>, D::Error> where D: serde::Deserializer<'de> {
    let value = serde_json::Value::deserialize(d)?;
    match value {
        serde_json::Value::Null => Ok(HashMap::new()),
        serde_json::Value::Object(values) => values.into_iter().map(|(key, v)| normalized_skill_names(v).map(|items| (key, items)).map_err(serde::de::Error::custom)).collect(),
        _ => Err(serde::de::Error::custom("platform_disabled must be a mapping")),
    }
}

impl SkillsSettings {
    /// Global union platform-disabled entries. Manual names are reserved,
    /// but an unavailable policy never silently allows loading.
    pub fn is_skill_enabled(&self, name: &str, platform: Option<&str>) -> bool {
        self.is_skill_enabled_in_category(name, None, platform)
    }

    pub fn is_skill_enabled_in_category(&self, name: &str, category: Option<&str>, platform: Option<&str>) -> bool {
        if !self.policy_available { return false; }
        // A slash-command spelling does not bypass a disabled name.
        // This is policy matching only, not a filesystem path operation.
        let name = name.strip_prefix('/').unwrap_or(name);
        if name.is_empty() { return false; }
        if name == "nero-agent" && category.is_none() { return true; }
        let qualified = category.filter(|c| !c.is_empty()).map(|cat| format!("{cat}/{name}"));
        let is_disabled = |disabled: &String| {
            let disabled = disabled.strip_prefix('/').unwrap_or(disabled);
            // A disabled bare name also disables that name under a category.
            disabled == name || name.rsplit_once('/').is_some_and(|(_, tail)| disabled == tail)
                || qualified.as_deref() == Some(disabled)
        };
        !self.disabled.iter().chain(platform.and_then(|p| self.platform_disabled.get(p)).into_iter().flatten()).any(is_disabled)
    }
}

/// Tools configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToolsSettings {
    #[serde(default)]
    pub enabled: Vec<String>,
    #[serde(default)]
    pub disabled: Vec<String>,
    #[serde(default)]
    pub per_tool: HashMap<String, serde_json::Value>,
}

/// MCP server entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct McpServerEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Active profile info.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProfileConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    #[serde(default)]
    pub available: Vec<String>,
}

// ---------------------------------------------------------------------------
// ProxyConfig
// ---------------------------------------------------------------------------

/// HTTP/SOCKS proxy settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProxyConfig {
    /// HTTP proxy URL (e.g. "http://proxy:8080").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_proxy: Option<String>,

    /// SOCKS5 proxy URL (e.g. "socks5://proxy:1080").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socks_proxy: Option<String>,
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_config_default() {
        let cfg = GatewayConfig::default();
        assert_eq!(cfg.max_turns, 30);
        assert!(!cfg.tools.is_empty());
        assert!(cfg.model.is_none());
        assert!(cfg.proxy.is_none());
    }

    #[test]
    fn gateway_config_serde_roundtrip() {
        let cfg = GatewayConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let back: GatewayConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.max_turns, cfg.max_turns);
        assert_eq!(back.tools, cfg.tools);
    }

    #[test]
    fn terminal_backend_type_serde() {
        let t = TerminalBackendType::Docker;
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(json, "\"docker\"");
        let back: TerminalBackendType = serde_json::from_str(&json).unwrap();
        assert_eq!(back, TerminalBackendType::Docker);
    }

    #[test]
    fn approval_config_default() {
        let a = ApprovalConfig::default();
        assert!(!a.enabled);
        assert!(!a.require_approval);
        assert!(a.dangerous_commands.is_empty());
    }

    #[test]
    fn proxy_config_serde() {
        let p = ProxyConfig {
            http_proxy: Some("http://proxy:8080".into()),
            socks_proxy: None,
        };
        let json = serde_json::to_string(&p).unwrap();
        let back: ProxyConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.http_proxy, Some("http://proxy:8080".to_string()));
        assert_eq!(back.socks_proxy, None);
    }
}

#[cfg(test)]
mod selected_skill_policy_tests {
    use super::*;

    #[test]
    fn platform_union_scalar_and_quoted_list() {
        let settings: SkillsSettings = serde_yaml::from_str(
            "enabled: [global]\ndisabled: global\nplatform_disabled:\n  cli: \"['cli-only', 'global']\"\n  local: local-only\n",
        ).unwrap();
        assert!(!settings.is_skill_enabled("global", None));
        assert!(!settings.is_skill_enabled("global", Some("local")));
        assert!(!settings.is_skill_enabled("/cli-only", Some("cli")));
        assert!(settings.is_skill_enabled("cli-only", Some("local")));
        assert!(!settings.is_skill_enabled("local-only", Some("local")));
        assert!(settings.is_skill_enabled("local-only", Some("cli")));
        assert!(!settings.is_skill_enabled("nested/global", Some("cli")));

        let settings: SkillsSettings = serde_yaml::from_str("disabled: [devops/odd, nero-agent]\n").unwrap();
        assert!(!settings.is_skill_enabled_in_category("odd", Some("devops"), None));
        assert!(settings.is_skill_enabled_in_category("odd", Some("other"), None));
        assert!(settings.is_skill_enabled("nero-agent", None));
    }

    #[test]
    fn invalid_policy_refuses_and_private_marker_cannot_be_set_from_config() {
        assert!(serde_yaml::from_str::<SkillsSettings>("disabled: {unexpected: value}").is_err());
        assert!(serde_yaml::from_str::<SkillsSettings>("platform_disabled: [cli]").is_err());
        assert!(serde_yaml::from_str::<SkillsSettings>("disabled: ['bad', 42]").is_err());
        let mut settings: SkillsSettings = serde_yaml::from_str("policy_available: false\n").unwrap();
        assert!(settings.policy_available);
        settings.policy_available = false;
        assert!(!settings.is_skill_enabled("nero-agent", None));
        assert!(!settings.is_skill_enabled("anything", Some("cli")));
        assert!(!serde_json::to_value(&settings).unwrap().as_object().unwrap().contains_key("policy_available"));
    }
}

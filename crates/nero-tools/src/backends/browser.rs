//! Browser backends: local CDP plus provider-selected cloud sessions.
//!
//! Python 4.16 resolves browser execution in two layers:
//! 1. choose a provider (`browser-use`, `browserbase`, `camofox`, `local`)
//! 2. obtain a concrete CDP endpoint for that provider
//!
//! The Rust port keeps the existing `BrowserBackend` tool surface, but routes
//! calls through an auto-selecting backend that lazily provisions cloud
//! sessions when needed.

use std::sync::Arc;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async_with_config, tungstenite::protocol::WebSocketConfig};

use crate::tools::browser::BrowserBackend;
use nero_config::load_config;
use nero_config::managed_gateway::{prefers_gateway, resolve_managed_tool_gateway, ResolveOptions};
use nero_core::ToolError;

const DEFAULT_BROWSER_USE_BASE_URL: &str = "https://api.browser-use.com/api/v3";
const DEFAULT_BROWSERBASE_BASE_URL: &str = "https://api.browserbase.com";
const DEFAULT_FIRECRAWL_BASE_URL: &str = "https://api.firecrawl.dev";
const DEFAULT_FIRECRAWL_BROWSER_TTL_SECS: u32 = 300;
const DEFAULT_MANAGED_BROWSER_USE_TIMEOUT_MINUTES: u32 = 5;
const DEFAULT_MANAGED_PROXY_COUNTRY_CODE: &str = "us";

/// Browser backend using Chrome DevTools Protocol.
/// Connects to Chrome via WebSocket for automation.
#[derive(Clone)]
pub struct CdpBrowserBackend {
    /// CDP endpoint URL. Can be either a discovery root (`http://host:9222`)
    /// or a concrete websocket endpoint (`wss://.../devtools/browser/...`).
    endpoint: String,
    client: Option<Client>,
    discovered_page: Arc<Mutex<Option<String>>>,
}

/// CamoFox anti-detection browser backend (compat layer).
pub struct CamoFoxBrowserBackend {
    inner: CdpBrowserBackend,
    profile: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CloudBrowserSession {
    provider: &'static str,
    session_id: String,
    cdp_url: String,
    transport: &'static str,
}

#[derive(Default)]
struct CloudBackendState {
    session: Option<CloudBrowserSession>,
    backend: Option<CdpBrowserBackend>,
}

#[async_trait]
trait CloudBrowserProvider: Send + Sync {
    fn provider_key(&self) -> &'static str;
    fn is_configured(&self) -> bool;
    async fn create_session(&self, task_id: &str) -> Result<CloudBrowserSession, ToolError>;
}

#[derive(Clone)]
struct BrowserUseCloudProvider {
    client: Client,
}

#[derive(Clone)]
struct BrowserbaseCloudProvider {
    client: Client,
}

#[derive(Clone)]
struct FirecrawlCloudProvider {
    client: Client,
}

pub struct CloudBrowserBackendAdapter {
    provider: Arc<dyn CloudBrowserProvider>,
    state: Mutex<CloudBackendState>,
}

enum ResolvedBrowserBackend {
    Local(CdpBrowserBackend),
    CamoFox(CamoFoxBrowserBackend),
    Cloud(CloudBrowserBackendAdapter),
    Unsupported(String),
}

/// Runtime browser backend selector mirroring Python's provider choice logic.
pub struct AutoBrowserBackend {
    inner: ResolvedBrowserBackend,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BrowserRuntimeKind {
    Local,
    CamoFox,
    BrowserUse,
    Browserbase,
    Firecrawl,
    Unsupported(String),
}

impl CamoFoxBrowserBackend {
    pub fn new(endpoint: String, profile: String) -> Self {
        Self {
            inner: CdpBrowserBackend::new(endpoint),
            profile,
        }
    }

    pub fn from_env() -> Self {
        let endpoint = std::env::var("CAMOFOX_CDP_URL")
            .or_else(|_| std::env::var("CHROME_CDP_URL"))
            .unwrap_or_else(|_| "http://localhost:9222".to_string());
        let profile = std::env::var("CAMOFOX_PROFILE").unwrap_or_else(|_| "default".to_string());
        Self::new(endpoint, profile)
    }
}

impl CdpBrowserBackend {
    pub fn new(endpoint: String) -> Self {
        Self {
            endpoint,
            client: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .ok(),
            discovered_page: Arc::new(Mutex::new(None)),
        }
    }

    /// Create from environment variable `CHROME_CDP_URL` or default localhost.
    pub fn from_env() -> Self {
        let endpoint =
            std::env::var("CHROME_CDP_URL").unwrap_or_else(|_| "http://localhost:9222".to_string());
        Self::new(endpoint)
    }

    async fn resolve_target(&self) -> Result<String, ToolError> {
        let root = url::Url::parse(&self.endpoint)
            .map_err(|_| browser_error("Invalid browser endpoint"))?;
        if matches!(root.scheme(), "ws" | "wss") {
            return Ok(self.endpoint.clone());
        }
        if !matches!(root.scheme(), "http" | "https")
            || root.host_str().is_none()
            || !root.username().is_empty()
            || root.password().is_some()
            || root.query().is_some()
            || root.fragment().is_some()
        {
            return Err(browser_error("Invalid browser discovery endpoint"));
        }
        let mut pinned = self.discovered_page.lock().await;
        if let Some(target) = pinned.as_ref() {
            return Ok(target.clone());
        }
        let client = self
            .client
            .as_ref()
            .ok_or_else(|| browser_error("Browser discovery unavailable"))?;
        let response = client
            .get(format!("{}/json", self.endpoint.trim_end_matches('/')))
            .send()
            .await
            .map_err(|_| browser_error("Browser discovery connection failed"))?
            .error_for_status()
            .map_err(|_| browser_error("Browser discovery returned an error"))?;
        const MAX: usize = 1024 * 1024;
        if response.content_length().is_some_and(|n| n > MAX as u64) {
            return Err(browser_error("Browser discovery exceeds size limit"));
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(part) = stream.next().await {
            let part = part.map_err(|_| browser_error("Browser discovery response failed"))?;
            if body.len().saturating_add(part.len()) > MAX {
                return Err(browser_error("Browser discovery exceeds size limit"));
            }
            body.extend_from_slice(&part);
        }
        let targets: Vec<Value> = serde_json::from_slice(&body)
            .map_err(|_| browser_error("Browser discovery response invalid"))?;
        let target = unique_page_target(&root, &targets)?;
        *pinned = Some(target.clone());
        Ok(target)
    }

    /// Bound an invocation, and keep private endpoint/response details out of errors.
    async fn cdp_command(&self, method: &str, params: Value) -> Result<Value, ToolError> {
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            self.cdp_command_inner(method, params),
        )
        .await
        .map_err(|_| browser_error("Browser command timed out"))?
    }

    async fn cdp_command_inner(&self, method: &str, params: Value) -> Result<Value, ToolError> {
        let target = self.resolve_target().await?;
        const MAX_WS: usize = 8 * 1024 * 1024;
        let config = WebSocketConfig {
            max_message_size: Some(MAX_WS),
            max_frame_size: Some(MAX_WS),
            ..Default::default()
        };
        let (mut ws, _) = connect_async_with_config(&target, Some(config), false)
            .await
            .map_err(|_| browser_error("Browser socket connection failed"))?;
        static NEXT_CDP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let request_id = NEXT_CDP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let payload = json!({"id": request_id, "method": method, "params": params}).to_string();
        if payload.len() > MAX_WS {
            return Err(browser_error("Browser command exceeds size limit"));
        }
        ws.send(WsMessage::Text(payload))
            .await
            .map_err(|_| browser_error("Browser command send failed"))?;
        for _ in 0..1024 {
            let frame = ws
                .next()
                .await
                .ok_or_else(|| browser_error("Browser socket closed before response"))?
                .map_err(|_| browser_error("Browser response stream failed"))?;
            let text = match frame {
                WsMessage::Text(t) => t,
                WsMessage::Binary(bytes) => String::from_utf8(bytes)
                    .map_err(|_| browser_error("Invalid browser response"))?,
                WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Frame(_) => continue,
                WsMessage::Close(_) => {
                    return Err(browser_error("Browser socket closed before response"))
                }
            };
            let parsed: Value = serde_json::from_str(&text)
                .map_err(|_| browser_error("Browser response invalid"))?;
            if parsed.get("id").and_then(Value::as_u64) != Some(request_id) {
                continue;
            }
            if parsed.get("error").is_some() {
                return Err(browser_error("Browser command failed"));
            }
            let result = parsed
                .get("result")
                .cloned()
                .ok_or_else(|| browser_error("Browser response missing result"))?;
            if result.get("exceptionDetails").is_some() {
                return Err(browser_error("Browser page action failed"));
            }
            return Ok(result);
        }
        Err(browser_error("Browser response limit exceeded"))
    }
}

fn browser_error(message: &str) -> ToolError {
    ToolError::ExecutionFailed(message.into())
}

fn unique_page_target(root: &url::Url, targets: &[Value]) -> Result<String, ToolError> {
    let expected_scheme = if root.scheme() == "https" {
        "wss"
    } else {
        "ws"
    };
    let pages: Vec<_> = targets
        .iter()
        .filter(|t| t.get("type").and_then(Value::as_str) == Some("page"))
        .collect();
    if pages.len() != 1 {
        return Err(browser_error(
            "Browser discovery requires exactly one page target",
        ));
    }
    let raw = pages[0]
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| browser_error("Browser page target missing socket"))?;
    let page = url::Url::parse(raw).map_err(|_| browser_error("Browser page target invalid"))?;
    if page.scheme() != expected_scheme
        || page.host_str() != root.host_str()
        || page.port_or_known_default() != root.port_or_known_default()
        || !page.path().starts_with("/devtools/page/")
        || page.path().len() <= "/devtools/page/".len()
        || !page.username().is_empty()
        || page.password().is_some()
        || page.query().is_some()
        || page.fragment().is_some()
    {
        return Err(browser_error(
            "Browser page target is outside discovery scope",
        ));
    }
    Ok(raw.into())
}

fn js_literal(value: &str) -> String {
    serde_json::to_string(value)
        .expect("string serialization")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn expect_page_result(result: &Value, expected: &str) -> Result<(), ToolError> {
    if result
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_str)
        == Some(expected)
    {
        Ok(())
    } else {
        Err(browser_error(
            "Browser page did not confirm the requested action",
        ))
    }
}

fn scroll_offsets(direction: &str, amount: Option<u32>) -> Result<(i32, i32, i32), ToolError> {
    let amount = amount.unwrap_or(500);
    if amount > 100_000 {
        return Err(ToolError::InvalidParams(
            "Browser scroll amount exceeds 100000 pixels".into(),
        ));
    }
    let px = amount as i32;
    let (x, y) = match direction {
        "up" => (0, -px),
        "down" => (0, px),
        "left" => (-px, 0),
        "right" => (px, 0),
        _ => {
            return Err(ToolError::InvalidParams(
                "Unsupported browser scroll direction".into(),
            ))
        }
    };
    Ok((x, y, px))
}

#[async_trait]
impl CloudBrowserProvider for BrowserUseCloudProvider {
    fn provider_key(&self) -> &'static str {
        "browser-use"
    }

    fn is_configured(&self) -> bool {
        browser_use_config().is_some()
    }

    async fn create_session(&self, task_id: &str) -> Result<CloudBrowserSession, ToolError> {
        let config = browser_use_config().ok_or_else(|| {
            ToolError::ExecutionFailed(
                "Browser Use requires either BROWSER_USE_API_KEY or a managed browser-use gateway."
                    .into(),
            )
        })?;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("Content-Type", "application/json".parse().unwrap());
        headers.insert(
            "X-Browser-Use-API-Key",
            config.api_key.parse().map_err(|e| {
                ToolError::ExecutionFailed(format!("invalid Browser Use API key header: {e}"))
            })?,
        );
        if config.managed_mode {
            headers.insert(
                "X-Idempotency-Key",
                format!("browser-use-session-create:{}", uuid::Uuid::new_v4())
                    .parse()
                    .unwrap(),
            );
        }
        let body = if config.managed_mode {
            json!({
                "timeout": DEFAULT_MANAGED_BROWSER_USE_TIMEOUT_MINUTES,
                "proxyCountryCode": DEFAULT_MANAGED_PROXY_COUNTRY_CODE,
            })
        } else {
            json!({})
        };
        let response = self
            .client
            .post(format!("{}/browsers", config.base_url))
            .headers(headers)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                ToolError::ExecutionFailed(format!("Browser Use create session failed: {e}"))
            })?;
        let status = response.status();
        let payload: Value = response.json().await.map_err(|e| {
            ToolError::ExecutionFailed(format!("Browser Use create session json failed: {e}"))
        })?;
        if !status.is_success() {
            return Err(ToolError::ExecutionFailed(format!(
                "Failed to create Browser Use session: {} {}",
                status, payload
            )));
        }
        let session_id = payload
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let cdp_url = payload
            .get("cdpUrl")
            .or_else(|| payload.get("connectUrl"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if session_id.is_empty() || cdp_url.is_empty() {
            return Err(ToolError::ExecutionFailed(
                "Browser Use session response missing id/cdpUrl".into(),
            ));
        }
        Ok(CloudBrowserSession {
            provider: self.provider_key(),
            session_id: format!("{task_id}:{session_id}"),
            cdp_url,
            transport: if config.managed_mode {
                "managed"
            } else {
                "direct"
            },
        })
    }
}

#[async_trait]
impl CloudBrowserProvider for BrowserbaseCloudProvider {
    fn provider_key(&self) -> &'static str {
        "browserbase"
    }

    fn is_configured(&self) -> bool {
        browserbase_config().is_some()
    }

    async fn create_session(&self, task_id: &str) -> Result<CloudBrowserSession, ToolError> {
        let config = browserbase_config().ok_or_else(|| {
            ToolError::ExecutionFailed(
                "Browserbase requires BROWSERBASE_API_KEY and BROWSERBASE_PROJECT_ID.".into(),
            )
        })?;
        let response = self
            .client
            .post(format!("{}/v1/sessions", config.base_url))
            .header("Content-Type", "application/json")
            .header("X-BB-API-Key", config.api_key)
            .json(&json!({"projectId": config.project_id}))
            .send()
            .await
            .map_err(|e| {
                ToolError::ExecutionFailed(format!("Browserbase create session failed: {e}"))
            })?;
        let status = response.status();
        let payload: Value = response.json().await.map_err(|e| {
            ToolError::ExecutionFailed(format!("Browserbase create session json failed: {e}"))
        })?;
        if !status.is_success() {
            return Err(ToolError::ExecutionFailed(format!(
                "Failed to create Browserbase session: {} {}",
                status, payload
            )));
        }
        let session_id = payload
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let cdp_url = payload
            .get("connectUrl")
            .or_else(|| payload.get("cdpUrl"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if session_id.is_empty() || cdp_url.is_empty() {
            return Err(ToolError::ExecutionFailed(
                "Browserbase session response missing id/connectUrl".into(),
            ));
        }
        Ok(CloudBrowserSession {
            provider: self.provider_key(),
            session_id: format!("{task_id}:{session_id}"),
            cdp_url,
            transport: "direct",
        })
    }
}

#[async_trait]
impl CloudBrowserProvider for FirecrawlCloudProvider {
    fn provider_key(&self) -> &'static str {
        "firecrawl"
    }

    fn is_configured(&self) -> bool {
        firecrawl_config().is_some()
    }

    async fn create_session(&self, task_id: &str) -> Result<CloudBrowserSession, ToolError> {
        let config = firecrawl_config().ok_or_else(|| {
            ToolError::ExecutionFailed(
                "Firecrawl requires FIRECRAWL_API_KEY environment variable.".into(),
            )
        })?;
        let response = self
            .client
            .post(format!("{}/v2/browser", config.base_url))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", config.api_key))
            .json(&json!({"ttl": config.browser_ttl_secs}))
            .send()
            .await
            .map_err(|e| {
                ToolError::ExecutionFailed(format!("Firecrawl create session failed: {e}"))
            })?;
        let status = response.status();
        let payload: Value = response.json().await.map_err(|e| {
            ToolError::ExecutionFailed(format!("Firecrawl create session json failed: {e}"))
        })?;
        if !status.is_success() {
            return Err(ToolError::ExecutionFailed(format!(
                "Failed to create Firecrawl session: {} {}",
                status, payload
            )));
        }
        let session_id = payload
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let cdp_url = payload
            .get("cdpUrl")
            .or_else(|| payload.get("connectUrl"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if session_id.is_empty() || cdp_url.is_empty() {
            return Err(ToolError::ExecutionFailed(
                "Firecrawl session response missing id/cdpUrl".into(),
            ));
        }
        Ok(CloudBrowserSession {
            provider: self.provider_key(),
            session_id: format!("{task_id}:{session_id}"),
            cdp_url,
            transport: "direct",
        })
    }
}

impl CloudBrowserBackendAdapter {
    fn new(provider: Arc<dyn CloudBrowserProvider>) -> Self {
        Self {
            provider,
            state: Mutex::new(CloudBackendState::default()),
        }
    }

    async fn ensure_backend(
        &self,
    ) -> Result<(CdpBrowserBackend, &'static str, &'static str), ToolError> {
        let mut state = self.state.lock().await;
        if let (Some(session), Some(backend)) = (&state.session, &state.backend) {
            return Ok((backend.clone(), session.provider, session.transport));
        }
        let session = self.provider.create_session("shared").await?;
        let backend = CdpBrowserBackend::new(session.cdp_url.clone());
        let provider = session.provider;
        let transport = session.transport;
        state.session = Some(session);
        state.backend = Some(backend.clone());
        Ok((backend, provider, transport))
    }
}

impl AutoBrowserBackend {
    pub fn from_env() -> Self {
        let inner = match resolve_browser_runtime_kind() {
            BrowserRuntimeKind::Local => {
                ResolvedBrowserBackend::Local(CdpBrowserBackend::from_env())
            }
            BrowserRuntimeKind::CamoFox => {
                ResolvedBrowserBackend::CamoFox(CamoFoxBrowserBackend::from_env())
            }
            BrowserRuntimeKind::BrowserUse => ResolvedBrowserBackend::Cloud(
                CloudBrowserBackendAdapter::new(Arc::new(BrowserUseCloudProvider {
                    client: Client::new(),
                })),
            ),
            BrowserRuntimeKind::Browserbase => ResolvedBrowserBackend::Cloud(
                CloudBrowserBackendAdapter::new(Arc::new(BrowserbaseCloudProvider {
                    client: Client::new(),
                })),
            ),
            BrowserRuntimeKind::Firecrawl => ResolvedBrowserBackend::Cloud(
                CloudBrowserBackendAdapter::new(Arc::new(FirecrawlCloudProvider {
                    client: Client::new(),
                })),
            ),
            BrowserRuntimeKind::Unsupported(provider) => ResolvedBrowserBackend::Unsupported(
                format!("Browser provider '{provider}' is not implemented in nero-agent-rust yet."),
            ),
        };
        Self { inner }
    }
}

#[async_trait]
impl BrowserBackend for AutoBrowserBackend {
    async fn navigate(&self, url: &str) -> Result<String, ToolError> {
        match &self.inner {
            ResolvedBrowserBackend::Local(b) => b.navigate(url).await,
            ResolvedBrowserBackend::CamoFox(b) => b.navigate(url).await,
            ResolvedBrowserBackend::Cloud(b) => {
                let (backend, provider, transport) = b.ensure_backend().await?;
                Ok(annotate_result(
                    backend.navigate(url).await?,
                    provider,
                    transport,
                ))
            }
            ResolvedBrowserBackend::Unsupported(msg) => {
                Err(ToolError::ExecutionFailed(msg.clone()))
            }
        }
    }

    async fn snapshot(&self) -> Result<String, ToolError> {
        match &self.inner {
            ResolvedBrowserBackend::Local(b) => b.snapshot().await,
            ResolvedBrowserBackend::CamoFox(b) => b.snapshot().await,
            ResolvedBrowserBackend::Cloud(b) => {
                let (backend, provider, transport) = b.ensure_backend().await?;
                Ok(annotate_result(
                    backend.snapshot().await?,
                    provider,
                    transport,
                ))
            }
            ResolvedBrowserBackend::Unsupported(msg) => {
                Err(ToolError::ExecutionFailed(msg.clone()))
            }
        }
    }

    async fn click(&self, selector: &str) -> Result<String, ToolError> {
        match &self.inner {
            ResolvedBrowserBackend::Local(b) => b.click(selector).await,
            ResolvedBrowserBackend::CamoFox(b) => b.click(selector).await,
            ResolvedBrowserBackend::Cloud(b) => {
                let (backend, provider, transport) = b.ensure_backend().await?;
                Ok(annotate_result(
                    backend.click(selector).await?,
                    provider,
                    transport,
                ))
            }
            ResolvedBrowserBackend::Unsupported(msg) => {
                Err(ToolError::ExecutionFailed(msg.clone()))
            }
        }
    }

    async fn r#type(&self, selector: &str, text: &str) -> Result<String, ToolError> {
        match &self.inner {
            ResolvedBrowserBackend::Local(b) => b.r#type(selector, text).await,
            ResolvedBrowserBackend::CamoFox(b) => b.r#type(selector, text).await,
            ResolvedBrowserBackend::Cloud(b) => {
                let (backend, provider, transport) = b.ensure_backend().await?;
                Ok(annotate_result(
                    backend.r#type(selector, text).await?,
                    provider,
                    transport,
                ))
            }
            ResolvedBrowserBackend::Unsupported(msg) => {
                Err(ToolError::ExecutionFailed(msg.clone()))
            }
        }
    }

    async fn scroll(&self, direction: &str, amount: Option<u32>) -> Result<String, ToolError> {
        match &self.inner {
            ResolvedBrowserBackend::Local(b) => b.scroll(direction, amount).await,
            ResolvedBrowserBackend::CamoFox(b) => b.scroll(direction, amount).await,
            ResolvedBrowserBackend::Cloud(b) => {
                let (backend, provider, transport) = b.ensure_backend().await?;
                Ok(annotate_result(
                    backend.scroll(direction, amount).await?,
                    provider,
                    transport,
                ))
            }
            ResolvedBrowserBackend::Unsupported(msg) => {
                Err(ToolError::ExecutionFailed(msg.clone()))
            }
        }
    }

    async fn go_back(&self) -> Result<String, ToolError> {
        match &self.inner {
            ResolvedBrowserBackend::Local(b) => b.go_back().await,
            ResolvedBrowserBackend::CamoFox(b) => b.go_back().await,
            ResolvedBrowserBackend::Cloud(b) => {
                let (backend, provider, transport) = b.ensure_backend().await?;
                Ok(annotate_result(
                    backend.go_back().await?,
                    provider,
                    transport,
                ))
            }
            ResolvedBrowserBackend::Unsupported(msg) => {
                Err(ToolError::ExecutionFailed(msg.clone()))
            }
        }
    }

    async fn press(&self, key: &str) -> Result<String, ToolError> {
        match &self.inner {
            ResolvedBrowserBackend::Local(b) => b.press(key).await,
            ResolvedBrowserBackend::CamoFox(b) => b.press(key).await,
            ResolvedBrowserBackend::Cloud(b) => {
                let (backend, provider, transport) = b.ensure_backend().await?;
                Ok(annotate_result(
                    backend.press(key).await?,
                    provider,
                    transport,
                ))
            }
            ResolvedBrowserBackend::Unsupported(msg) => {
                Err(ToolError::ExecutionFailed(msg.clone()))
            }
        }
    }

    async fn get_images(&self, selector: Option<&str>) -> Result<String, ToolError> {
        match &self.inner {
            ResolvedBrowserBackend::Local(b) => b.get_images(selector).await,
            ResolvedBrowserBackend::CamoFox(b) => b.get_images(selector).await,
            ResolvedBrowserBackend::Cloud(b) => {
                let (backend, provider, transport) = b.ensure_backend().await?;
                Ok(annotate_result(
                    backend.get_images(selector).await?,
                    provider,
                    transport,
                ))
            }
            ResolvedBrowserBackend::Unsupported(msg) => {
                Err(ToolError::ExecutionFailed(msg.clone()))
            }
        }
    }

    async fn vision(&self, instruction: &str) -> Result<String, ToolError> {
        match &self.inner {
            ResolvedBrowserBackend::Local(b) => b.vision(instruction).await,
            ResolvedBrowserBackend::CamoFox(b) => b.vision(instruction).await,
            ResolvedBrowserBackend::Cloud(b) => {
                let (backend, provider, transport) = b.ensure_backend().await?;
                Ok(annotate_result(
                    backend.vision(instruction).await?,
                    provider,
                    transport,
                ))
            }
            ResolvedBrowserBackend::Unsupported(msg) => {
                Err(ToolError::ExecutionFailed(msg.clone()))
            }
        }
    }

    async fn console(&self, action: &str) -> Result<String, ToolError> {
        match &self.inner {
            ResolvedBrowserBackend::Local(b) => b.console(action).await,
            ResolvedBrowserBackend::CamoFox(b) => b.console(action).await,
            ResolvedBrowserBackend::Cloud(b) => {
                let (backend, provider, transport) = b.ensure_backend().await?;
                Ok(annotate_result(
                    backend.console(action).await?,
                    provider,
                    transport,
                ))
            }
            ResolvedBrowserBackend::Unsupported(msg) => {
                Err(ToolError::ExecutionFailed(msg.clone()))
            }
        }
    }
}

#[async_trait]
impl BrowserBackend for CdpBrowserBackend {
    async fn navigate(&self, url: &str) -> Result<String, ToolError> {
        let result = self
            .cdp_command("Page.navigate", json!({"url": url}))
            .await?;
        if result
            .get("frameId")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
            || result.get("errorText").is_some()
            || result.get("isDownload").and_then(Value::as_bool) == Some(true)
        {
            return Err(browser_error("Browser navigation was not confirmed"));
        }
        Ok(json!({"status":"navigated"}).to_string())
    }

    async fn snapshot(&self) -> Result<String, ToolError> {
        let result = self
            .cdp_command("Accessibility.getFullAXTree", json!({}))
            .await?;
        Ok(json!({"status": "snapshot", "cdp": result}).to_string())
    }

    async fn click(&self, selector: &str) -> Result<String, ToolError> {
        let js = format!(
            r#"(()=>{{const el=document.querySelector({});if(!el||typeof el.click!=="function")return "not_found";el.click();return "clicked";}})()"#,
            js_literal(selector)
        );
        let result = self
            .cdp_command(
                "Runtime.evaluate",
                json!({"expression":js,"returnByValue":true}),
            )
            .await?;
        expect_page_result(&result, "clicked")?;
        Ok(json!({"status":"clicked","selector":selector}).to_string())
    }

    async fn r#type(&self, selector: &str, text: &str) -> Result<String, ToolError> {
        let js = format!(
            r#"(()=>{{const el=document.querySelector({});const value={};if(!el||!("value" in el))return "not_found";const setter=Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el),"value")?.set;if(setter)setter.call(el,value);else el.value=value;el.dispatchEvent(new Event("input",{{bubbles:true}}));return el.value===value?"typed":"value_rejected";}})()"#,
            js_literal(selector),
            js_literal(text)
        );
        let result = self
            .cdp_command(
                "Runtime.evaluate",
                json!({"expression":js,"returnByValue":true}),
            )
            .await?;
        expect_page_result(&result, "typed")?;
        Ok(json!({"status":"typed","selector":selector}).to_string())
    }

    async fn scroll(&self, direction: &str, amount: Option<u32>) -> Result<String, ToolError> {
        let (x, y, px) = scroll_offsets(direction, amount)?;
        let js = format!("window.scrollBy({}, {}); 'scrolled'", x, y);
        let result = self
            .cdp_command(
                "Runtime.evaluate",
                json!({"expression":js,"returnByValue":true}),
            )
            .await?;
        expect_page_result(&result, "scrolled")?;
        Ok(json!({"status":"scrolled","direction":direction,"amount":px}).to_string())
    }

    async fn go_back(&self) -> Result<String, ToolError> {
        let result = self
            .cdp_command(
                "Runtime.evaluate",
                json!({"expression": "history.back(); 'back'"}),
            )
            .await?;
        Ok(json!({"status": "navigated_back", "cdp": result}).to_string())
    }

    async fn press(&self, key: &str) -> Result<String, ToolError> {
        let result = self
            .cdp_command(
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyDown",
                    "key": key,
                }),
            )
            .await?;
        Ok(json!({"status": "key_pressed", "key": key, "cdp": result}).to_string())
    }

    async fn get_images(&self, selector: Option<&str>) -> Result<String, ToolError> {
        let sel = selector.unwrap_or("img");
        let js = format!(
            "JSON.stringify(Array.from(document.querySelectorAll({})).map(img => ({{src: img.src, alt: img.alt, width: img.width, height: img.height}})))",
            js_literal(sel)
        );
        let result = self
            .cdp_command(
                "Runtime.evaluate",
                json!({"expression": js, "returnByValue": true}),
            )
            .await?;
        Ok(json!({"status": "images_found", "selector": sel, "cdp": result}).to_string())
    }

    async fn vision(&self, instruction: &str) -> Result<String, ToolError> {
        let result = self
            .cdp_command("Page.captureScreenshot", json!({"format": "png"}))
            .await?;
        Ok(json!({
            "status": "vision_analysis",
            "instruction": instruction,
            "screenshot": result,
            "note": "Screenshot captured; vision analysis requires LLM integration"
        })
        .to_string())
    }

    async fn console(&self, action: &str) -> Result<String, ToolError> {
        match action {
            "read" => Err(browser_error(
                "Console read is not supported without an event listener",
            )),
            "clear" => {
                let result = self
                    .cdp_command(
                        "Runtime.evaluate",
                        json!({"expression": "console.clear(); 'cleared'"}),
                    )
                    .await?;
                Ok(json!({"status": "console_cleared", "cdp": result}).to_string())
            }
            other => Err(ToolError::InvalidParams(format!(
                "Unknown console action: {}",
                other
            ))),
        }
    }
}

#[async_trait]
impl BrowserBackend for CamoFoxBrowserBackend {
    async fn navigate(&self, url: &str) -> Result<String, ToolError> {
        let result = self.inner.navigate(url).await?;
        Ok(annotate_result(result, "camofox", "direct"))
    }

    async fn snapshot(&self) -> Result<String, ToolError> {
        Ok(annotate_result(
            self.inner.snapshot().await?,
            "camofox",
            "direct",
        ))
    }
    async fn click(&self, selector: &str) -> Result<String, ToolError> {
        Ok(annotate_result(
            self.inner.click(selector).await?,
            "camofox",
            "direct",
        ))
    }
    async fn r#type(&self, selector: &str, text: &str) -> Result<String, ToolError> {
        Ok(annotate_result(
            self.inner.r#type(selector, text).await?,
            "camofox",
            "direct",
        ))
    }
    async fn scroll(&self, direction: &str, amount: Option<u32>) -> Result<String, ToolError> {
        Ok(annotate_result(
            self.inner.scroll(direction, amount).await?,
            "camofox",
            "direct",
        ))
    }
    async fn go_back(&self) -> Result<String, ToolError> {
        Ok(annotate_result(
            self.inner.go_back().await?,
            "camofox",
            "direct",
        ))
    }
    async fn press(&self, key: &str) -> Result<String, ToolError> {
        Ok(annotate_result(
            self.inner.press(key).await?,
            "camofox",
            "direct",
        ))
    }
    async fn get_images(&self, selector: Option<&str>) -> Result<String, ToolError> {
        Ok(annotate_result(
            self.inner.get_images(selector).await?,
            "camofox",
            "direct",
        ))
    }
    async fn vision(&self, instruction: &str) -> Result<String, ToolError> {
        Ok(annotate_result(
            self.inner.vision(instruction).await?,
            "camofox",
            "direct",
        ))
    }
    async fn console(&self, action: &str) -> Result<String, ToolError> {
        Ok(annotate_result(
            self.inner.console(action).await?,
            "camofox",
            "direct",
        ))
    }
}

#[derive(Debug, Clone)]
struct BrowserUseConfig {
    api_key: String,
    base_url: String,
    managed_mode: bool,
}

#[derive(Debug, Clone)]
struct BrowserbaseConfig {
    api_key: String,
    project_id: String,
    base_url: String,
}

struct FirecrawlConfig {
    api_key: String,
    base_url: String,
    browser_ttl_secs: u32,
}

fn browser_use_config() -> Option<BrowserUseConfig> {
    let direct_api_key = std::env::var("BROWSER_USE_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(api_key) = direct_api_key {
        if !prefers_gateway("browser") {
            return Some(BrowserUseConfig {
                api_key,
                base_url: DEFAULT_BROWSER_USE_BASE_URL.to_string(),
                managed_mode: false,
            });
        }
    }
    resolve_managed_tool_gateway("browser-use", ResolveOptions::default()).map(|cfg| {
        BrowserUseConfig {
            api_key: cfg.gateway_user_token,
            base_url: cfg.gateway_origin.trim_end_matches('/').to_string(),
            managed_mode: true,
        }
    })
}

fn browserbase_config() -> Option<BrowserbaseConfig> {
    let api_key = std::env::var("BROWSERBASE_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let project_id = std::env::var("BROWSERBASE_PROJECT_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let base_url = std::env::var("BROWSERBASE_BASE_URL")
        .unwrap_or_else(|_| DEFAULT_BROWSERBASE_BASE_URL.to_string())
        .trim_end_matches('/')
        .to_string();
    Some(BrowserbaseConfig {
        api_key,
        project_id,
        base_url,
    })
}

fn firecrawl_config() -> Option<FirecrawlConfig> {
    let api_key = std::env::var("FIRECRAWL_API_KEY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())?;
    let base_url = std::env::var("FIRECRAWL_API_URL")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_FIRECRAWL_BASE_URL.to_string());
    let browser_ttl_secs = std::env::var("FIRECRAWL_BROWSER_TTL")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|ttl| *ttl > 0)
        .unwrap_or(DEFAULT_FIRECRAWL_BROWSER_TTL_SECS);
    Some(FirecrawlConfig {
        api_key,
        base_url,
        browser_ttl_secs,
    })
}

fn looks_like_cdp_websocket(endpoint: &str) -> bool {
    let lower = endpoint.trim().to_ascii_lowercase();
    lower.starts_with("ws://")
        || lower.starts_with("wss://")
        || lower.contains("/devtools/browser/")
        || lower.contains("/devtools/page/")
}

fn normalize_browser_cloud_provider(value: Option<&str>) -> String {
    let provider = value.unwrap_or("local").trim().to_ascii_lowercase();
    if provider.is_empty() {
        "local".to_string()
    } else {
        provider
    }
}

fn resolve_browser_runtime_kind() -> BrowserRuntimeKind {
    let config_provider = load_config(None)
        .ok()
        .and_then(|cfg| cfg.browser.cloud_provider)
        .map(|s| normalize_browser_cloud_provider(Some(&s)));

    if std::env::var("CAMOFOX_CDP_URL")
        .ok()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
    {
        return BrowserRuntimeKind::CamoFox;
    }

    if let Some(provider) = config_provider {
        return match provider.as_str() {
            "local" => BrowserRuntimeKind::Local,
            "camofox" => BrowserRuntimeKind::CamoFox,
            "browser-use" => BrowserRuntimeKind::BrowserUse,
            "browserbase" => BrowserRuntimeKind::Browserbase,
            "firecrawl" => BrowserRuntimeKind::Firecrawl,
            _ => BrowserRuntimeKind::Local,
        };
    }

    let browser_use = BrowserUseCloudProvider {
        client: Client::new(),
    };
    if browser_use.is_configured() {
        return BrowserRuntimeKind::BrowserUse;
    }
    let browserbase = BrowserbaseCloudProvider {
        client: Client::new(),
    };
    if browserbase.is_configured() {
        return BrowserRuntimeKind::Browserbase;
    }
    BrowserRuntimeKind::Local
}

fn annotate_result(raw: String, provider: &str, transport: &str) -> String {
    match serde_json::from_str::<Value>(&raw) {
        Ok(mut value) => {
            if let Some(obj) = value.as_object_mut() {
                obj.insert("browser_provider".into(), json!(provider));
                obj.insert("browser_transport".into(), json!(transport));
                return value.to_string();
            }
            json!({
                "result": value,
                "browser_provider": provider,
                "browser_transport": transport,
            })
            .to_string()
        }
        Err(_) => json!({
            "result": raw,
            "browser_provider": provider,
            "browser_transport": transport,
        })
        .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nero_config::managed_gateway::test_lock;

    struct EnvScope {
        _tmp: tempfile::TempDir,
        original: Vec<(&'static str, Option<String>)>,
        _g: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvScope {
        fn new() -> Self {
            let g = test_lock::lock();
            let tmp = tempfile::tempdir().unwrap();
            let keys = [
                "NERO_HOME",
                "BROWSER_USE_API_KEY",
                "BROWSERBASE_API_KEY",
                "BROWSERBASE_PROJECT_ID",
                "BROWSERBASE_BASE_URL",
                "FIRECRAWL_API_KEY",
                "FIRECRAWL_API_URL",
                "FIRECRAWL_BROWSER_TTL",
                "TOOL_GATEWAY_USER_TOKEN",
                "TOOL_GATEWAY_DOMAIN",
                "NERO_ENABLE_MANAGED_TOOLS",
                "CAMOFOX_CDP_URL",
                "CHROME_CDP_URL",
            ];
            let original = keys.iter().map(|k| (*k, std::env::var(k).ok())).collect();
            for k in &keys {
                std::env::remove_var(k);
            }
            std::env::set_var("NERO_HOME", tmp.path());
            Self {
                _tmp: tmp,
                original,
                _g: g,
            }
        }
    }

    impl Drop for EnvScope {
        fn drop(&mut self) {
            for (k, v) in &self.original {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    async fn actual_cdp_fixture(
        response: Value,
    ) -> (CdpBrowserBackend, tokio::task::JoinHandle<Value>) {
        use tokio_tungstenite::{
            accept_hdr_async,
            tungstenite::handshake::server::{Request, Response},
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_hdr_async(stream, |r: &Request, response: Response| {
                assert_eq!(r.uri().path(), "/devtools/page/fixture");
                Ok(response)
            })
            .await
            .unwrap();
            let request: Value =
                serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap())
                    .unwrap();
            let mut reply = response;
            reply["id"] = request["id"].clone();
            ws.send(WsMessage::Text(reply.to_string())).await.unwrap();
            request
        });
        (
            CdpBrowserBackend::new(format!("ws://127.0.0.1:{port}/devtools/page/fixture")),
            handle,
        )
    }

    #[test]
    fn browser_discovery_requires_unique_same_authority_page() {
        let root = url::Url::parse("http://127.0.0.1:9222").unwrap();
        let page = json!({"type":"page","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/fixture"});
        let worker = json!({"type":"service_worker","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/worker"});
        assert!(unique_page_target(&root, &[worker.clone(), page.clone()]).is_ok());
        assert!(unique_page_target(&root, &[page.clone(), page.clone()]).is_err());
        assert!(unique_page_target(&root, &[worker]).is_err());
        for target in [
            "ws://example.invalid:9222/devtools/page/a",
            "ws://127.0.0.1:9223/devtools/page/a",
            "ws://127.0.0.1:9222/devtools/browser/a",
            "ws://127.0.0.1:9222/devtools/page/a?token=private",
        ] {
            assert!(unique_page_target(
                &root,
                &[json!({"type":"page","webSocketDebuggerUrl":target})]
            )
            .is_err());
        }
    }

    #[tokio::test]
    async fn actual_cdp_uses_safe_literals_and_does_not_echo_private_text() {
        let selector = "input[data-name='\\\"'];\n";
        let text = "synthetic-private-'\\\"\n\u{2029}";
        let (backend, server) =
            actual_cdp_fixture(json!({"result":{"result":{"value":"typed"}}})).await;
        let output = backend.r#type(selector, text).await.unwrap();
        assert!(output.contains("typed") && !output.contains("synthetic-private"));
        let req = server.await.unwrap();
        assert_eq!(req["method"], "Runtime.evaluate");
        assert_eq!(req["params"]["returnByValue"], true);
        let expr = req["params"]["expression"].as_str().unwrap();
        let literal = expr
            .split_once("const value=")
            .unwrap()
            .1
            .split_once(";if(!el")
            .unwrap()
            .0;
        assert_eq!(serde_json::from_str::<String>(literal).unwrap(), text);
        assert!(!literal.contains('\u{2029}'));
        for response in [
            json!({"result":{"result":{"value":"not_found"}}}),
            json!({"result":{"result":{"value":"clicked"},"exceptionDetails":{"text":"synthetic private exception"}}}),
        ] {
            let (backend, server) = actual_cdp_fixture(response).await;
            let error = backend.click("#missing").await.unwrap_err().to_string();
            assert!(!error.contains("synthetic private"));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn actual_browser_does_not_report_failed_navigation_as_success() {
        let (backend, server) = actual_cdp_fixture(
            json!({"result":{"frameId":"fixture","errorText":"synthetic private"}}),
        )
        .await;
        let error = backend
            .navigate("https://example.invalid")
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("not confirmed") && !error.contains("synthetic private"));
        assert_eq!(server.await.unwrap()["method"], "Page.navigate");
        let backend = CdpBrowserBackend::new("ws://127.0.0.1:9/devtools/page/unused".into());
        assert!(matches!(
            backend.scroll("up", Some(u32::MAX)).await,
            Err(ToolError::InvalidParams(_))
        ));
        assert!(matches!(
            backend.scroll("diagonal", Some(10)).await,
            Err(ToolError::InvalidParams(_))
        ));
        assert!(backend.console("read").await.is_err());
    }

    #[test]
    fn cdp_websocket_endpoint_skips_discovery() {
        let backend = CdpBrowserBackend::new("wss://browser-use.dev/devtools/browser/abc".into());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let target = rt.block_on(backend.resolve_target()).unwrap();
        assert_eq!(target, "wss://browser-use.dev/devtools/browser/abc");
    }

    #[test]
    fn browser_use_prefers_direct_without_use_gateway() {
        let _g = EnvScope::new();
        std::env::set_var("BROWSER_USE_API_KEY", "direct-key");
        let cfg = browser_use_config().unwrap();
        assert!(!cfg.managed_mode);
        assert_eq!(cfg.api_key, "direct-key");
        assert_eq!(cfg.base_url, DEFAULT_BROWSER_USE_BASE_URL);
    }

    #[test]
    fn browser_use_honors_use_gateway() {
        let _g = EnvScope::new();
        std::fs::write(
            std::path::Path::new(&std::env::var("NERO_HOME").unwrap()).join("config.yaml"),
            "browser:\n  use_gateway: true\n",
        )
        .unwrap();
        std::env::set_var("BROWSER_USE_API_KEY", "direct-key");
        std::env::set_var("TOOL_GATEWAY_DOMAIN", "tools.example.com");
        std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "managed-token");
        let cfg = browser_use_config().unwrap();
        assert!(cfg.managed_mode);
        assert_eq!(cfg.api_key, "managed-token");
    }

    #[test]
    fn runtime_prefers_browser_use_over_browserbase_when_auto() {
        let _g = EnvScope::new();
        std::env::set_var("BROWSER_USE_API_KEY", "browser-use-key");
        std::env::set_var("BROWSERBASE_API_KEY", "bb-key");
        std::env::set_var("BROWSERBASE_PROJECT_ID", "bb-project");
        assert_eq!(
            resolve_browser_runtime_kind(),
            BrowserRuntimeKind::BrowserUse
        );
    }

    #[test]
    fn runtime_respects_explicit_browserbase_provider() {
        let _g = EnvScope::new();
        std::fs::write(
            std::path::Path::new(&std::env::var("NERO_HOME").unwrap()).join("config.yaml"),
            "browser:\n  cloud_provider: browserbase\n",
        )
        .unwrap();
        std::env::set_var("BROWSER_USE_API_KEY", "browser-use-key");
        assert_eq!(
            resolve_browser_runtime_kind(),
            BrowserRuntimeKind::Browserbase
        );
    }

    #[test]
    fn runtime_respects_explicit_firecrawl_provider() {
        let _g = EnvScope::new();
        std::fs::write(
            std::path::Path::new(&std::env::var("NERO_HOME").unwrap()).join("config.yaml"),
            "browser:\n  cloud_provider: firecrawl\n",
        )
        .unwrap();
        std::env::set_var("FIRECRAWL_API_KEY", "fc-test-key");
        assert_eq!(
            resolve_browser_runtime_kind(),
            BrowserRuntimeKind::Firecrawl
        );
    }

    #[test]
    fn annotate_result_injects_browser_metadata() {
        let out = annotate_result("{\"status\":\"ok\"}".into(), "browser-use", "managed");
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["browser_provider"], "browser-use");
        assert_eq!(value["browser_transport"], "managed");
    }
}

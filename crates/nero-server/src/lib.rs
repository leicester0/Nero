#![allow(clippy::doc_lazy_continuation, clippy::field_reassign_with_default)]
//! HTTP and WebSocket API server for Nero.
//!
//! Environment (see also `security` module):
//! - `NERO_HTTP_MAX_BODY_BYTES` — max JSON body size for POST routes (default 2 MiB).
//! - Bound server is local-only, direct loopback/same-origin. Legacy CORS config cannot override admission.
//! - `NERO_SERVE_WEB_STATIC` — set `0`/`false`/`off` to skip serving `apps/dashboard/dist` (API-only).
//! Policy HTTP routes are intentionally omitted (Nero Python does not expose them).

pub mod dashboard;
pub mod native_workspace;
pub mod artifact_markdown;
pub mod native_chat;
pub mod desktop_utc;
pub mod reviewed_agent_ui;
mod native_web;
mod native_utc_web;
mod native_utc_reply_web;
mod native_files;
mod native_project_text;
mod native_model_setup_web;
mod native_reviewed_agent_web;
mod native_mode_admission;
pub mod native_tasks;
pub mod native_settings;
pub mod native_skill_compat;
pub mod native_search;
pub mod native_rename;
mod security;

pub use security::parse_allowed_ips;
pub use security::PolicyGuardConfig;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::ws::{Message as WsMessage, WebSocket};
use axum::extract::{Path, State, WebSocketUpgrade};
use axum::http::header;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use futures::StreamExt;
use nero_config::GatewayConfig;
use nero_core::{AgentError, StreamChunk};
use nero_agent::session_scope::{self, ScopeError};
use nero_tools::ToolRegistry;
use nero_transport::{
    CreateSessionRequest, ListSessionsResponse, ProtocolMessage, RenameSessionRequest,
    SendMessageRequest, SendMessageResponse, SessionMessagesResponse, SessionSummary, StreamEvent,
    WsEnvelope,
};
use serde::{Deserialize, Serialize};
use tower::service_fn;
use tower_http::cors::{AllowHeaders, AllowOrigin, CorsLayer};
use tower_http::services::ServeDir;

pub use nero_agent::session_scope::HTTP_PLATFORM;

#[derive(Clone)]
pub struct HttpServerState {
    pub config: Arc<GatewayConfig>,
    pub tool_registry: Arc<ToolRegistry>,
    pub nero_home: std::path::PathBuf,
    pub session_persistence: Arc<nero_agent::session_persistence::SessionPersistence>,
    pub cron_scheduler: Option<Arc<nero_cron::CronScheduler>>,
    pub skill_store: Option<Arc<dyn nero_skills::SkillStore>>,
    pub runtime_gateway_running: Option<Arc<AtomicBool>>,
    agent_service: Arc<dyn nero_core::traits::AgentService>,
    // Only the scoped local service proves pre-dispatch claim ownership.
    legacy_service_claimed: bool,
    // Shared sticky listener latch, including the existing immutable legacy
    // agent service. Only constructing/restarting a new server clears it.
    pub(crate) model_restart_latch: Arc<AtomicBool>,
    pub(crate) native_files: Arc<std::sync::Mutex<native_files::Flow>>,
    pub(crate) native_project_text: Arc<std::sync::Mutex<native_project_text::Flow>>,
    pub(crate) native_model_setup: Arc<std::sync::Mutex<native_model_setup_web::Flow>>,
    pub(crate) native_reviewed_agent: Arc<std::sync::Mutex<Option<reviewed_agent_ui::ReviewedAgentUi>>>,
    pub(crate) native_mode_admission: Arc<std::sync::Mutex<()>>,
    pub(crate) native_non_skill_dispatch: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) native_skill_receipts:reviewed_agent_ui::SkillCreateReceiptInbox,
    pub(crate) native_tasks: Arc<std::sync::Mutex<native_tasks::Flow>>,
    pub(crate) native_rename: Arc<std::sync::Mutex<native_rename::Flow>>,
    pub(crate) native_skill_compat: Arc<std::sync::Mutex<native_skill_compat::Flow>>,
    pub(crate) native_approvals: Arc<nero_agent::approval_broker::ApprovalBroker>,
    pub(crate) native_text: Result<native_chat::NativeTextContext, native_chat::ChatFailure>,
    pub(crate) native_utc: Option<Arc<native_chat::reviewed_turn::manager::UtcPilotManager>>,
}

impl HttpServerState {
    /// Build dashboard state using the default [`nero_config::nero_home`] resolution.
    pub async fn build(config: GatewayConfig) -> Result<Self, AgentError> {
        let home = config.home_dir.as_deref().map(std::path::PathBuf::from)
            .unwrap_or_else(nero_config::nero_home);
        Self::build_with_nero_home(config, home).await
    }

    /// Actual process listener startup. The native send path uses the
    /// independently loaded, owner-private selected config, and refuses a
    /// route mismatch with the previously loaded server config. Programmatic
    /// host/test construction remains separately available.
    pub async fn build_for_listener(config: GatewayConfig) -> Result<Self, AgentError> {
        let mut state = Self::build(config).await?;
        state.native_text = native_chat::NativeTextContext::for_listener(
            state.nero_home.clone(), &state.config,
        );
        state.native_utc = state.native_text.as_ref().ok()
            .and_then(|context| native_chat::reviewed_turn::manager::UtcPilotManager::new(context).ok());
        // Mutating model settings are bound to the actual selected private
        // listener profile, never a programmatic or ambient host context.
        state.native_model_setup=Arc::new(std::sync::Mutex::new(native_model_setup_web::Flow::for_listener(&state.nero_home)));
        state.native_reviewed_agent=Arc::new(std::sync::Mutex::new(reviewed_agent_ui::ReviewedAgentUi::for_listener_with_skill_receipts(state.nero_home.clone(),&state.config,state.native_skill_receipts.clone())));
        Ok(state)
    }

    /// Build dashboard state with an explicit Nero data directory (sessions DB, cron dir,
    /// `dashboard_plugins.json`, etc.). Useful for tests and alternate install layouts.
    pub async fn build_with_nero_home(
        mut config: GatewayConfig,
        nero_home: std::path::PathBuf,
    ) -> Result<Self, AgentError> {
        // Bind prompt, skill provider and session persistence to one explicit profile.
        config.home_dir = Some(nero_home.to_string_lossy().into_owned());
        let tool_registry = Arc::new(ToolRegistry::new());
        // Register builtin tools (file, shell, browser, etc.)
        let terminal_backend: Arc<dyn nero_core::TerminalBackend> =
            nero_environments::manager::local_agent_backend(&config.terminal)?;
        let skill_store = Arc::new(nero_skills::FileSkillStore::new(nero_home.join("skills")));
        let skill_provider: Arc<dyn nero_core::SkillProvider> =
            Arc::new(nero_skills::SkillManager::new(skill_store).with_policy(config.skills.clone(), Some("local")));
        nero_tools::register_builtin_tools_in_profile_with_reviewed_patch(&tool_registry, terminal_backend, skill_provider, &nero_home);

        let session_persistence = Arc::new(
            nero_agent::session_persistence::SessionPersistence::new(&nero_home),
        );
        session_scope::initialize_http_db(&nero_home)?;

        // Create LocalAgentService with the same sticky restart latch used
        // by the settings writer. It rechecks after SQLite claim admission.
        let model_restart_latch=Arc::new(AtomicBool::new(false));
        let agent_service: Arc<dyn nero_core::traits::AgentService> =
            Arc::new(nero_agent::LocalAgentService::new(
                Arc::new(config.clone()),
                tool_registry.clone(),
                session_persistence.clone(),
            ).with_http_session_scope(nero_home.clone()).with_model_restart_latch(model_restart_latch.clone()));

        // Initialize cron scheduler backed by `$nero_home/cron`
        let cron_dir = nero_home.join("cron");
        let cron_scheduler = Arc::new(nero_cron::cli_support::cron_scheduler_for_data_dir(
            cron_dir,
        ));

        // Initialize skill store
        let skill_store: Arc<dyn nero_skills::SkillStore> = Arc::new(
            nero_skills::FileSkillStore::new(nero_home.join("skills")),
        );

        let config = Arc::new(config);
        let native_text = native_chat::NativeTextContext::from_loaded_server(nero_home.clone(), config.clone());
        Ok(Self {
            config,
            tool_registry,
            nero_home,
            session_persistence,
            cron_scheduler: Some(cron_scheduler),
            skill_store: Some(skill_store),
            runtime_gateway_running: None,
            agent_service,
            legacy_service_claimed: true,
            model_restart_latch,
            native_files: Arc::new(std::sync::Mutex::new(native_files::Flow::default())),
            native_project_text: Arc::new(std::sync::Mutex::new(native_project_text::Flow::default())),
            native_model_setup: Arc::new(std::sync::Mutex::new(native_model_setup_web::Flow::default())),
            native_reviewed_agent: Arc::new(std::sync::Mutex::new(None)),
            native_mode_admission: Arc::new(std::sync::Mutex::new(())),
            native_non_skill_dispatch:Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            // Held app-owned inbox; existing listener controller remains
            // skill-create-disabled until both actual surfaces are ready.
            native_skill_receipts:reviewed_agent_ui::SkillCreateReceiptInbox::default(),
            native_tasks: Arc::new(std::sync::Mutex::new(native_tasks::Flow::default())),
            native_rename: Arc::new(std::sync::Mutex::new(native_rename::Flow::default())),
            native_skill_compat: Arc::new(std::sync::Mutex::new(native_skill_compat::Flow::default())),
            native_approvals: Arc::new(nero_agent::approval_broker::ApprovalBroker::default()),
            native_text,
            native_utc: None,
        })
    }

    /// Inject a service for the selected profile. Legacy HTTP/WS dispatch is
    /// admitted only by the service's explicit native turn-ownership contract;
    /// unknown external adapters may still support read-only dashboard use.
    pub async fn build_with_agent_service(
        config: GatewayConfig,
        agent_service: Arc<dyn nero_core::traits::AgentService>,
    ) -> Result<Self, AgentError> {
        let nero_home = config.home_dir.as_deref().map(std::path::PathBuf::from)
            .unwrap_or_else(nero_config::nero_home);
        let tool_registry = Arc::new(ToolRegistry::new());
        // Register builtin tools (file, shell, browser, etc.)
        let terminal_backend: Arc<dyn nero_core::TerminalBackend> =
            nero_environments::manager::local_agent_backend(&config.terminal)?;
        let skill_store = Arc::new(nero_skills::FileSkillStore::new(nero_home.join("skills")));
        let skill_provider: Arc<dyn nero_core::SkillProvider> =
            Arc::new(nero_skills::SkillManager::new(skill_store).with_policy(config.skills.clone(), Some("local")));
        nero_tools::register_builtin_tools_in_profile(&tool_registry, terminal_backend, skill_provider, &nero_home);

        let session_persistence = Arc::new(
            nero_agent::session_persistence::SessionPersistence::new(&nero_home),
        );
        session_scope::initialize_http_db(&nero_home)?;

        // Initialize cron scheduler backed by $NERO_HOME/cron
        let cron_dir = nero_home.join("cron");
        let cron_scheduler = Arc::new(nero_cron::cli_support::cron_scheduler_for_data_dir(
            cron_dir,
        ));

        // Initialize skill store
        let skill_store: Arc<dyn nero_skills::SkillStore> = Arc::new(
            nero_skills::FileSkillStore::new(nero_home.join("skills")),
        );

        let config = Arc::new(config);
        let native_text = native_chat::NativeTextContext::from_loaded_server(nero_home.clone(), config.clone());
        let legacy_service_claimed=agent_service.owns_native_http_turn_claims(&nero_home);
        Ok(Self {
            config,
            tool_registry,
            nero_home,
            session_persistence,
            cron_scheduler: Some(cron_scheduler),
            skill_store: Some(skill_store),
            runtime_gateway_running: None,
            agent_service,
            legacy_service_claimed,
            model_restart_latch:Arc::new(AtomicBool::new(false)),
            native_files: Arc::new(std::sync::Mutex::new(native_files::Flow::default())),
            native_project_text: Arc::new(std::sync::Mutex::new(native_project_text::Flow::default())),
            native_model_setup: Arc::new(std::sync::Mutex::new(native_model_setup_web::Flow::default())),
            native_reviewed_agent: Arc::new(std::sync::Mutex::new(None)),
            native_mode_admission: Arc::new(std::sync::Mutex::new(())),
            native_non_skill_dispatch:Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            // Held app-owned inbox; existing listener controller remains
            // skill-create-disabled until both actual surfaces are ready.
            native_skill_receipts:reviewed_agent_ui::SkillCreateReceiptInbox::default(),
            native_tasks: Arc::new(std::sync::Mutex::new(native_tasks::Flow::default())),
            native_rename: Arc::new(std::sync::Mutex::new(native_rename::Flow::default())),
            native_skill_compat: Arc::new(std::sync::Mutex::new(native_skill_compat::Flow::default())),
            native_approvals: Arc::new(nero_agent::approval_broker::ApprovalBroker::default()),
            native_text,
            native_utc: None,
        })
    }

    /// Host shutdown hook: cancel the selected local UTC operation before
    /// draining requests. No route or model can invoke this directly.
    pub fn shutdown_native_utc(&self) {
        if let Some(manager) = &self.native_utc { manager.shutdown(); }
        if let Ok(mut slot)=self.native_reviewed_agent.lock(){if let Some(agent)=slot.as_mut(){agent.shutdown();}}
    }

    pub fn with_runtime_gateway_running(
        mut self,
        runtime_gateway_running: Arc<AtomicBool>,
    ) -> Self {
        self.runtime_gateway_running = Some(runtime_gateway_running);
        self
    }
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub timestamp: String,
}

#[derive(Debug, Deserialize)]
pub struct CommandRequest {
    pub command: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CommandResponse {
    pub accepted: bool,
    pub output: String,
}

#[derive(Debug, Deserialize)]
pub struct ClientTelemetryEvent {
    pub runtime: String,
    pub level: String,
    pub message: String,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub tags: Option<serde_json::Value>,
}

fn max_request_body_bytes() -> usize {
    const DEFAULT: usize = 2 * 1024 * 1024;
    std::env::var("NERO_HTTP_MAX_BODY_BYTES")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT)
}

/// Parse an explicit browser origin allowlist. Do not accept wildcard/null,
/// user-info, paths, queries, fragments, or malformed values.
fn parse_http_cors_origins(raw: &str) -> Result<Vec<HeaderValue>, AgentError> {
    let mut origins = Vec::new();
    for origin in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let invalid = || AgentError::Config(
            "Invalid HTTP CORS origin: configure exact http(s)://host[:port] origins".into(),
        );
        let Some((scheme, authority)) = origin.split_once("://") else {
            return Err(invalid());
        };
        if !matches!(scheme, "http" | "https")
            || authority.is_empty()
            || authority.contains(['/', '?', '#', '@', '*'])
        {
            return Err(invalid());
        }
        let parsed = authority.parse::<axum::http::uri::Authority>()
            .map_err(|_| invalid())?;
        let host = parsed.host();
        let host_valid = if let Some(ipv6) = host.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            ipv6.parse::<std::net::Ipv6Addr>().is_ok()
        } else {
            !host.is_empty()
                && host.trim_end_matches('.').split('.').all(|label| {
                    !label.is_empty() && !label.starts_with('-') && !label.ends_with('-')
                        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        };
        if !host_valid {
            return Err(invalid());
        }
        let suffix = authority.strip_prefix(host).ok_or_else(invalid)?;
        if !suffix.is_empty() {
            let port = suffix.strip_prefix(':').ok_or_else(invalid)?;
            if port.is_empty() || !port.bytes().all(|c| c.is_ascii_digit())
                || port.parse::<u16>().ok().is_none_or(|v| v == 0)
            {
                return Err(invalid());
            }
        }
        let value = origin.parse::<HeaderValue>().map_err(|_| invalid())?;
        if !origins.contains(&value) {
            origins.push(value);
        }
    }
    Ok(origins)
}

fn http_cors_layer(origins: Vec<HeaderValue>) -> CorsLayer {
    if origins.is_empty() {
        // Same-origin dashboard and native clients need no cross-origin grant.
        return CorsLayer::new();
    }
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers(AllowHeaders::list([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
        ]))
}

/// This server serves plain HTTP, not verified TLS. Refuse every non-loopback
/// listener even with a bearer key; do not expose owner data remotely.
fn validate_listener(
    addr: SocketAddr,
    mut security: security::HttpSecurity,
) -> Result<security::HttpSecurity, AgentError> {
    if !addr.ip().is_loopback() {
        return Err(AgentError::Config("HTTP listener is local-only until a verified TLS/authenticated remote transport is implemented".into()));
    }
    security.bound_local_listener = true;
    Ok(security)
}

fn prepare_http_listener(addr: SocketAddr) -> Result<(Arc<security::HttpSecurity>, CorsLayer), AgentError> {
    let security = Arc::new(validate_listener(addr, security::HttpSecurity::from_env())?);
    let origins = parse_http_cors_origins(&std::env::var("NERO_HTTP_CORS_ORIGINS").unwrap_or_default())?;
    Ok((security, http_cors_layer(origins)))
}

/// CLI admission preflight; actual listener uses an independently validated
/// snapshot shared by every request guard.
pub fn validate_http_bind(addr: SocketAddr) -> Result<(), AgentError> {
    prepare_http_listener(addr).map(|_| ())
}

/// Local/in-process router constructor. Invalid origins do not grant access;
/// bound servers use the explicit admission path below and reject invalid config.
pub fn router(state: HttpServerState) -> Router {
    let security = Arc::new(security::HttpSecurity::from_env());
    let origins = match parse_http_cors_origins(
        &std::env::var("NERO_HTTP_CORS_ORIGINS").unwrap_or_default(),
    ) {
        Ok(origins) => origins,
        Err(_) => {
            tracing::warn!("Invalid HTTP CORS origins; no cross-origin grants");
            vec![]
        }
    };
    router_with_security(state, security, http_cors_layer(origins))
}

fn router_with_security(
    state: HttpServerState,
    security: Arc<security::HttpSecurity>,
    cors: CorsLayer,
) -> Router {
    let rate = Arc::new(security::RateLimiter::new(security.rate_limit_per_minute));
    let sec_guard = security.clone();
    let rate_guard = rate.clone();
    let body_limit = max_request_body_bytes();

    let plugin_dir = state.nero_home.join("dashboard-plugins");
    if let Err(e) = std::fs::create_dir_all(&plugin_dir) {
        tracing::warn!(
            error = %e,
            dir = %plugin_dir.display(),
            "could not create dashboard-plugins directory"
        );
    }

    let mut app = Router::new()
        .route("/health", get(health))
        .route("/v1/protocol/schema", get(protocol_schema))
        .route("/v1/telemetry/client-event", post(client_telemetry_event))
        .route("/metrics", get(metrics_prometheus))
        .route("/v1/sessions", get(list_sessions).post(create_session))
        .route(
            "/v1/sessions/{session_id}",
            post(rename_session).delete(delete_session),
        )
        .route(
            "/v1/sessions/{session_id}/messages",
            get(get_session_messages).post(send_message),
        )
        .route("/v1/commands", post(exec_command))
        .route("/v1/ws/{session_id}", get(ws_upgrade))
        .route("/v1/ws-stream/{session_id}", get(ws_stream_upgrade))
        // Dashboard management API
        .merge(dashboard::router().route_layer(middleware::from_fn_with_state(state.clone(),native_mode_admission::dashboard_mutation_gate)))
        .merge(native_web::router())
        .nest_service("/dashboard-plugins", ServeDir::new(plugin_dir))
        .with_state(state);

    // Optional SPA static hosting (`NERO_SERVE_WEB_STATIC=0` disables for Vercel-split deploy).
    let serve_web_static = !matches!(
        std::env::var("NERO_SERVE_WEB_STATIC").as_deref(),
        Ok("0") | Ok("false") | Ok("no") | Ok("off")
    );

    if serve_web_static {
        // Serve the dashboard SPA from the `apps/dashboard/dist` directory if it exists.
        // Checks NERO_WEB_DIST env var first, then common relative paths.
        let web_dist = std::env::var("NERO_WEB_DIST")
            .ok()
            .map(std::path::PathBuf::from)
            .or_else(|| {
                let candidates = [
                    std::path::PathBuf::from("apps/dashboard/dist"),
                    std::path::PathBuf::from("../apps/dashboard/dist"),
                    std::path::PathBuf::from("../../apps/dashboard/dist"),
                ];
                candidates
                    .into_iter()
                    .find(|p| p.join("index.html").exists())
            });

        if let Some(dist_dir) = web_dist {
            let index_html = dist_dir.join("index.html");
            if index_html.exists() {
                tracing::info!("Serving web dashboard from {}", dist_dir.display());
                // SPA: static files from `dist/`, and missing paths fall back to `index.html`.
                // Use `fallback`, not `not_found_service` — the latter wraps responses in
                // `SetStatus(404)` per tower-http, which breaks client-side routes (browser shows
                // "404" even when HTML is present).
                let index_nf = Arc::new(index_html);
                let spa = ServeDir::new(&dist_dir).fallback(service_fn(
                    move |_req: axum::http::Request<Body>| {
                        let p = index_nf.clone();
                        async move {
                            let bytes = tokio::fs::read(&*p).await.unwrap_or_default();
                            let res = Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                                .body(Body::from(bytes))
                                .unwrap();
                            Ok::<_, Infallible>(res)
                        }
                    },
                ));
                app = app.fallback_service(spa);
            }
        }
    } else {
        tracing::info!("NERO_SERVE_WEB_STATIC disables bundled SPA static hosting");
    }

    // Origin guard is outside CORS; preflight cannot bypass local admission.
    app.layer(cors).layer(middleware::from_fn(move |req, next| {
        let sec = sec_guard.clone();
        let rl = rate_guard.clone();
        async move { security::request_guard(sec, rl, req, next).await }
    }))
    .layer(tower_http::limit::RequestBodyLimitLayer::new(body_limit))
    .layer(tower_http::trace::TraceLayer::new_for_http().make_span_with(|req: &axum::http::Request<Body>| {
        // Never trace query-bearing URI (legacy browser WS uses URL tokens).
        tracing::debug_span!("http.request", method=%req.method(), path=%req.uri().path())
    }))
}

pub async fn run_server(addr: SocketAddr, config: GatewayConfig) -> Result<(), AgentError> {
    validate_http_bind(addr)?;
    let state = HttpServerState::build_for_listener(config).await?;
    run_server_with_state(addr, state).await
}

pub async fn run_server_with_state(
    addr: SocketAddr,
    state: HttpServerState,
) -> Result<(), AgentError> {
    let (security, cors) = prepare_http_listener(addr)?;
    let utc = state.native_utc.clone();
    let reviewed=state.native_reviewed_agent.clone();
    let app = router_with_security(state, security, cors);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| AgentError::Io(e.to_string()))?;
    tracing::info!("nero-server listening on {}", addr);
    let shutdown_utc = utc.clone();
    let shutdown_reviewed=reviewed.clone();
    let shutdown = async move {
        #[cfg(unix)]
        {
            if let Ok(mut terminate) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {},
                    _ = terminate.recv() => {},
                }
            } else {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
        if let Some(manager) = shutdown_utc { manager.shutdown(); }
        if let Ok(mut slot)=shutdown_reviewed.lock(){if let Some(agent)=slot.as_mut(){agent.shutdown();}}
        tracing::info!("nero-server graceful shutdown");
    };
    let result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
    .map_err(|e| AgentError::Io(e.to_string()));
    if let Some(manager) = utc { manager.shutdown(); }
    // Explicit cancellation before the last shared host is dropped and joins
    // its owned worker. No detached AgentLoop after server shutdown.
    if let Ok(mut slot)=reviewed.lock(){if let Some(agent)=slot.as_mut(){agent.shutdown();}}
    result
}

async fn health() -> impl IntoResponse {
    Json(HealthResponse {
        status: "ok",
        timestamp: Utc::now().to_rfc3339(),
    })
}

async fn metrics_prometheus() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        nero_telemetry::prometheus_text(),
    )
}

async fn protocol_schema() -> impl IntoResponse {
    Json(serde_json::json!({
        "version": 1,
        "ws_envelope": nero_transport::ws_schema_json()
    }))
}

async fn client_telemetry_event(
    Json(event): Json<ClientTelemetryEvent>,
) -> Result<Json<serde_json::Value>, HttpError> {
    match event.level.as_str() {
        "error" => tracing::error!(
            runtime = %event.runtime,
            message = %event.message,
            app_version = ?event.app_version,
            trace_id = ?event.trace_id,
            tags = ?event.tags,
            "client telemetry event"
        ),
        "warn" => tracing::warn!(
            runtime = %event.runtime,
            message = %event.message,
            app_version = ?event.app_version,
            trace_id = ?event.trace_id,
            tags = ?event.tags,
            "client telemetry event"
        ),
        _ => tracing::info!(
            runtime = %event.runtime,
            message = %event.message,
            app_version = ?event.app_version,
            trace_id = ?event.trace_id,
            tags = ?event.tags,
            "client telemetry event"
        ),
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Selected-profile ownership check for requests that invoke an agent.
fn require_session_in_state(state:&HttpServerState,session_id:&str)->Result<(),HttpError>{
    let (conn,_) = session_scope::open_existing_http_db(&state.nero_home,false)?;
    session_scope::require_http_session(&conn,session_id)?;
    Ok(())
}

async fn list_sessions(State(state): State<HttpServerState>) -> Result<Json<ListSessionsResponse>,HttpError> {
    let (conn,_) = session_scope::open_existing_http_db(&state.nero_home,false)?;
    let mut stmt = conn.prepare(
        "SELECT id,title,created_at,updated_at,message_count FROM sessions
         WHERE platform=?1 AND length(id) BETWEEN 1 AND 128 AND id NOT GLOB '*[^A-Za-z0-9_-]*'
         ORDER BY updated_at DESC"
    ).map_err(ScopeError::from)?;
    let sessions:Vec<SessionSummary>=stmt.query_map(rusqlite::params![HTTP_PLATFORM],|row|{
        let count:Option<i64>=row.get(4)?;
        Ok(SessionSummary{
            id:row.get(0)?,
            title:row.get::<_,Option<String>>(1)?.unwrap_or_else(||"New chat".to_owned()),
            created_at:row.get(2)?,updated_at:row.get(3)?,
            message_count:count.unwrap_or(0).max(0) as usize,
        })
    }).map_err(ScopeError::from)?.collect::<Result<Vec<_>,_>>().map_err(ScopeError::from)?;
    Ok(Json(ListSessionsResponse{total:sessions.len(),sessions}))
}

async fn create_session(
    State(state): State<HttpServerState>,
    Json(req): Json<CreateSessionRequest>,
) -> Result<Json<SessionSummary>,HttpError> {
    let _mutation=reserve_session_mutation(&state)?;
    let session_id=uuid::Uuid::new_v4().to_string();
    let title=if req.title.trim().is_empty(){"New chat".to_owned()}else{req.title.trim().to_owned()};
    let now=session_scope::create_http_session(&state.nero_home,&session_id,&title,state.config.model.as_deref())?;
    Ok(Json(SessionSummary{id:session_id,title,created_at:now.clone(),updated_at:now,message_count:0}))
}

async fn rename_session(
    Path(session_id): Path<String>,
    State(state): State<HttpServerState>,
    Json(req): Json<RenameSessionRequest>,
) -> Result<Json<serde_json::Value>,HttpError> {
    let _mutation=reserve_session_mutation(&state)?;
    session_scope::rename_http_session(&state.nero_home,&session_id,&req.title)?;
    Ok(Json(serde_json::json!({"ok":true})))
}

async fn delete_session(
    Path(session_id): Path<String>,
    State(state): State<HttpServerState>,
) -> Result<Json<serde_json::Value>,HttpError> {
    let _mutation=reserve_session_mutation(&state)?;
    session_scope::delete_http_session(&state.nero_home,&session_id)?;
    Ok(Json(serde_json::json!({"ok":true})))
}

async fn get_session_messages(
    Path(session_id): Path<String>,
    State(state): State<HttpServerState>,
) -> Result<Json<SessionMessagesResponse>,HttpError> {
    let snapshot=session_scope::snapshot_http_session(&state.nero_home,&session_id)?;
    // HTTP clients render human-visible replies. Internal system prompts
    // and tool arguments/results may contain private credentials or context.
    let messages=snapshot.messages.into_iter().filter_map(|m|{
        let role=match m.role.as_str(){
            "user"=>nero_transport::Role::User,"assistant"=>nero_transport::Role::Assistant,_=>return None,
        };
        Some(ProtocolMessage{id:format!("{}-{}",session_id,m.id),role,content:m.content.unwrap_or_default(),
            timestamp:m.created_at,model:None})
    }).collect();
    Ok(Json(SessionMessagesResponse{session_id,messages}))
}

fn require_claimed_agent_service(state:&HttpServerState)->Result<(),HttpError>{
    if state.native_skill_receipts.blocked(){
        return Err(HttpError{status:StatusCode::CONFLICT,message:"Acknowledge the pending skill operation in its original private profile before sending.".into()});
    }
    if crate::native_model_setup_web::restart_required(state){
        return Err(HttpError{status:StatusCode::CONFLICT,message:"Model settings changed. Restart the local server before sending another message.".into()});
    }
    if !state.legacy_service_claimed{
        return Err(HttpError{status:StatusCode::SERVICE_UNAVAILABLE,message:"Unverified external agent service is not admitted to native session dispatch".into()});
    }
    if !nero_config::local_model_setup::legacy_generic_dispatch_allowed(&state.nero_home,&state.config){
        return Err(HttpError{status:StatusCode::CONFLICT,message:"This profile requires its selected native conversation workflow. Legacy generic dispatch was not admitted.".into()});
    }
    Ok(())
}

fn reserve_legacy_dispatch(state:&HttpServerState)->Result<native_mode_admission::NonSkillDispatchLease,HttpError>{
    require_claimed_agent_service(state)?;
    let lease=native_mode_admission::reserve_non_skill_dispatch(state).map_err(|_|HttpError{
        status:StatusCode::CONFLICT,message:"Native dispatch admission unavailable or pending skill operation.".into(),
    })?;
    require_claimed_agent_service(state)?;
    Ok(lease)
}

fn reserve_session_mutation(state:&HttpServerState)->Result<native_mode_admission::NonSkillDispatchLease,HttpError>{
    native_mode_admission::reserve_non_skill_dispatch(state).map_err(|_|HttpError{
        status:StatusCode::CONFLICT,message:"Session mutation not admitted while a native skill operation is pending.".into(),
    })
}
fn scoped_agent_error(error:AgentError)->HttpError{
    let conflict=matches!(error,AgentError::Io(ref text) if text==&ScopeError::Conflict.to_string());
    HttpError{status:if conflict {StatusCode::CONFLICT}else{StatusCode::INTERNAL_SERVER_ERROR},
        message:"Session turn failed or changed".into()}
}

async fn send_message(
    Path(session_id): Path<String>,
    State(state): State<HttpServerState>,
    Json(req): Json<SendMessageRequest>,
) -> Result<Json<SendMessageResponse>, HttpError> {
    require_session_in_state(&state,&session_id)?;
    let _dispatch=reserve_legacy_dispatch(&state)?;
    nero_telemetry::record_http_request();
    let trace_id = nero_transport::new_trace_id();

    // Build AgentOverrides from request
    let overrides = nero_core::traits::AgentOverrides {
        model: req.model.clone(),
        personality: req.personality.clone(),
    };

    // Call agent service
    let reply = state
        .agent_service
        .send_message(&session_id, &req.text, overrides)
        .await
        .map_err(scoped_agent_error)?;

    Ok(Json(SendMessageResponse {
        session_id,
        reply: reply.text,
        message_count: reply.message_count,
        trace_id,
    }))
}

async fn exec_command(
    State(state): State<HttpServerState>,
    Json(req): Json<CommandRequest>,
) -> Result<Json<CommandResponse>, HttpError> {
    nero_telemetry::record_http_request();
    let trimmed = req.command.trim();
    if trimmed.is_empty() {
        return Ok(Json(CommandResponse {
            accepted: false,
            output: "empty command".to_string(),
        }));
    }

    let cmd = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    };

    let session_id=req.session_id.clone().filter(|s|!s.is_empty()).ok_or(ScopeError::Invalid)?;
    require_session_in_state(&state,&session_id)?;
    let _dispatch=reserve_legacy_dispatch(&state)?;

    // For now, we'll just send the command as a regular message
    // In a real implementation, we'd need to handle slash commands specially
    let overrides = nero_core::traits::AgentOverrides::default();
    let reply = state
        .agent_service
        .send_message(&session_id, &cmd, overrides)
        .await
        .map_err(scoped_agent_error)?;

    Ok(Json(CommandResponse {
        accepted: true,
        output: reply.text,
    }))
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    Path(session_id): Path<String>,
    State(state): State<HttpServerState>,
) -> Response {
    if let Err(error)=require_claimed_agent_service(&state){return error.into_response();}
    if let Err(error)=require_session_in_state(&state,&session_id) {
        return error.into_response();
    }
    ws.on_upgrade(move |socket| handle_ws(socket, state, session_id))
}

async fn handle_ws(mut socket: WebSocket, state: HttpServerState, session_id: String) {
    let _ = socket
        .send(WsMessage::Text(
            format!("connected session={}", session_id).into(),
        ))
        .await;
    while let Some(Ok(msg)) = socket.next().await {
        match msg {
            WsMessage::Text(text) => {
                if require_session_in_state(&state,&session_id).is_err(){
                    let _=socket.send(WsMessage::Close(None)).await;break;
                }
                let dispatch=match reserve_legacy_dispatch(&state){
                    Ok(lease)=>lease,Err(_)=>{let _=socket.send(WsMessage::Close(None)).await;break;},
                };
                let parsed: Option<SendMessageRequest> = serde_json::from_str(&text).ok();
                let request = parsed.unwrap_or_else(|| SendMessageRequest {
                    text: text.to_string(),
                    model: None,
                    provider: None,
                    personality: None,
                    user_id: None,
                    request_id: None,
                });

                // Build AgentOverrides from request
                let overrides = nero_core::traits::AgentOverrides {
                    model: request.model.clone(),
                    personality: request.personality.clone(),
                };

                // Keep the actual reservation through the awaited call.
                let _dispatch=dispatch;
                match state
                    .agent_service
                    .send_message(&session_id, &request.text, overrides)
                    .await
                {
                    Ok(reply) => {
                        let _ = socket.send(WsMessage::Text(reply.text.into())).await;
                    }
                    Err(_) => {
                        let _ = socket.send(WsMessage::Text("Session turn failed or changed".into())).await;
                    }
                }
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Streaming WebSocket endpoint — real-time Agent events
// ---------------------------------------------------------------------------

/// WebSocket upgrade for streaming endpoint.
async fn ws_stream_upgrade(
    ws: WebSocketUpgrade,
    Path(session_id): Path<String>,
    State(state): State<HttpServerState>,
) -> Response {
    if let Err(error)=require_claimed_agent_service(&state){return error.into_response();}
    if let Err(error)=require_session_in_state(&state,&session_id) {
        return error.into_response();
    }
    ws.on_upgrade(move |socket| handle_ws_stream(socket, state, session_id))
}

/// Abort a producer if the connection future itself is cancelled.
struct WsProducer(tokio::task::JoinHandle<()>);
impl Drop for WsProducer {
    fn drop(&mut self){self.0.abort();}
}

/// Streaming WebSocket handler.
async fn handle_ws_stream(mut socket: WebSocket, state: HttpServerState, session_id: String) {
    use tokio::sync::mpsc;
    let trace_id_base = nero_transport::new_trace_id();
    let connected = WsEnvelope {
        version: 1,
        request_id: None,
        trace_id: trace_id_base.clone(),
        event: StreamEvent::Connected {
            session_id: session_id.clone(),
        },
    };
    let _ = socket
        .send(WsMessage::Text(
            serde_json::to_string(&connected).unwrap_or_default().into(),
        ))
        .await;

    while let Some(Ok(msg)) = socket.next().await {
        match msg {
            WsMessage::Text(text) => {
                if require_session_in_state(&state,&session_id).is_err(){
                    let _=socket.send(WsMessage::Close(None)).await;break;
                }
                let dispatch=match reserve_legacy_dispatch(&state){
                    Ok(lease)=>lease,Err(_)=>{let _=socket.send(WsMessage::Close(None)).await;break;},
                };
                let trace_id = trace_id_base.clone();
                let parsed: Option<SendMessageRequest> = serde_json::from_str(&text).ok();
                let request = parsed.unwrap_or_else(|| SendMessageRequest {
                    text: text.to_string(),
                    model: None,
                    provider: None,
                    personality: None,
                    user_id: None,
                    request_id: None,
                });

                // Build AgentOverrides from request
                let overrides = nero_core::traits::AgentOverrides {
                    model: request.model.clone(),
                    personality: request.personality.clone(),
                };

                // Create a bounded queue to avoid unbounded memory usage under slow clients.
                let queue_cap = std::env::var("NERO_WS_STREAM_BUFFER")
                    .ok()
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|v| *v > 0)
                    .unwrap_or(128);
                let (tx, mut rx) = mpsc::channel::<WsEnvelope>(queue_cap);
                let tx_clone = tx.clone();
                let request_id = request.request_id.clone();
                let trace_id_for_stream = trace_id.clone();
                let on_chunk = Arc::new(move |chunk: StreamChunk| {
                    if let Some(delta) = &chunk.delta {
                        if let Some(text) = &delta.content {
                            if !text.is_empty() {
                                let _ = tx_clone.try_send(WsEnvelope {
                                    version: 1,
                                    request_id: request_id.clone(),
                                    trace_id: trace_id_for_stream.clone(),
                                    event: StreamEvent::Text {
                                        content: redact_sensitive(text),
                                    },
                                });
                            }
                        }
                    }
                });

                // Call agent service with streaming
                let agent_service = state.agent_service.clone();
                let dispatch_state=state.clone();
                let session_id_clone = session_id.clone();
                let request_text = request.text.clone();

                let mut producer=WsProducer(tokio::spawn(async move {
                    let _dispatch=dispatch;
                    if require_claimed_agent_service(&dispatch_state).is_err(){
                        let _=tx.send(WsEnvelope{version:1,request_id:request.request_id.clone(),trace_id:trace_id.clone(),
                            event:StreamEvent::Error{code:"agent_error".into(),message:"Legacy generic dispatch was not admitted.".into()}}).await;
                        return;
                    }
                    match agent_service
                        .send_message_stream(&session_id_clone, &request_text, overrides, on_chunk)
                        .await
                    {
                        Ok(reply) => {
                            let _ = tx
                                .send(WsEnvelope {
                                    version: 1,
                                    request_id: request.request_id.clone(),
                                    trace_id: trace_id.clone(),
                                    event: StreamEvent::Done {
                                        content: redact_sensitive(&reply.text),
                                    },
                                })
                                .await;
                        }
                        Err(_) => {
                            let _ = tx
                                .send(WsEnvelope {
                                    version: 1,
                                    request_id: request.request_id.clone(),
                                    trace_id: trace_id.clone(),
                                    event: StreamEvent::Error {
                                        code: "agent_error".to_string(),
                                        message: "Session turn failed or changed".to_owned(),
                                    },
                                })
                                .await;
                        }
                    }
                }));

                // Watch inbound close/error while a producer is active.
                // A second text request is not queued silently or dispatched.
                loop {
                    let event=tokio::select! {
                        message=socket.next()=>match message {
                            Some(Ok(WsMessage::Ping(_)))|Some(Ok(WsMessage::Pong(_)))=>continue,
                            _=>{producer.0.abort();let _=(&mut producer.0).await;return;}
                        },
                        event=rx.recv()=>event,
                    };
                    let Some(event)=event else{break;};
                    if socket.send(WsMessage::Text(serde_json::to_string(&event).unwrap_or_default().into())).await.is_err(){
                        producer.0.abort();let _=(&mut producer.0).await;return;
                    }
                }
                let _=(&mut producer.0).await;
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
}

fn redact_sensitive(input: &str) -> String {
    let mut out = input.to_string();
    let patterns = [
        ("sk-", "sk-***"),
        ("ghp_", "ghp_***"),
        ("xoxb-", "xoxb-***"),
    ];
    for (needle, replacement) in patterns {
        if out.contains(needle) {
            out = out.replace(needle, replacement);
        }
    }
    out
}

#[derive(Debug)]
pub struct HttpError {
    pub status: StatusCode,
    pub message: String,
}

impl From<ScopeError> for HttpError {
    fn from(error:ScopeError)->Self {
        let status=match error{
            ScopeError::NotFound=>StatusCode::NOT_FOUND,
            ScopeError::Invalid=>StatusCode::BAD_REQUEST,
            ScopeError::Unavailable=>StatusCode::SERVICE_UNAVAILABLE,
            ScopeError::Conflict=>StatusCode::CONFLICT,
        };
        Self{status,message:error.to_string()}
    }
}

impl From<AgentError> for HttpError {
    fn from(value: AgentError) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: value.to_string(),
        }
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.status, self.message)
    }
}

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::*;
    use tower::ServiceExt;

    fn test_security(key: Option<&str>) -> security::HttpSecurity {
        security::HttpSecurity {
            api_key: key.map(Arc::from),
            bound_local_listener: false,
            metrics_require_auth: false,
            rate_limit_per_minute: 0,
            allowed_ips: None,
        }
    }

    #[test]
    fn local_admission_refuses_remote_even_with_key_without_tls() {
        for addr in ["127.0.0.1:0", "[::1]:0"] {
            let addr = addr.parse().unwrap();
            assert!(validate_listener(addr, test_security(None)).unwrap().bound_local_listener);
            assert!(validate_listener(addr, test_security(Some("synthetic-only"))).unwrap().bound_local_listener);
        }
        for addr in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0"] {
            let addr = addr.parse().unwrap();
            assert!(validate_listener(addr, test_security(None)).is_err());
            assert!(validate_listener(addr, test_security(Some("   "))).is_err());
            assert!(validate_listener(addr, test_security(Some("synthetic-only"))).is_err());
        }
    }

    #[test]
    fn cors_accepts_only_exact_http_origins() {
        assert!(parse_http_cors_origins("").unwrap().is_empty());
        assert_eq!(parse_http_cors_origins("http://localhost:3001, https://app.example.test, https://app.example.test").unwrap().len(), 2);
        for raw in ["*", "null", "https://*", "https://user@example.test", "https://example.test/", "https://example.test/path", "https://example.test?a=1", "https://example.test#frag", "ftp://example.test", "https://", "https://example.test:bad", "https://example.test:65536", "https://example.test:", "https://valid.test,*"] {
            assert!(parse_http_cors_origins(raw).is_err(), "bad origin admitted");
        }
    }

    #[tokio::test]
    async fn absent_or_mismatched_origin_has_no_cross_origin_grant() {
        for (raw, origin, granted) in [
            ("", "https://untrusted.test", false),
            ("https://trusted.test", "https://untrusted.test", false),
            ("https://trusted.test", "https://trusted.test", true),
        ] {
            let app = Router::new().route("/fixture", get(|| async { "fixture" }))
                .layer(http_cors_layer(parse_http_cors_origins(raw).unwrap()));
            let response = app.oneshot(axum::http::Request::builder()
                .uri("/fixture").header(header::ORIGIN,origin).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).and_then(|h| h.to_str().ok()), if granted { Some(origin) } else { None });
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn bound_legacy_routes_reject_rebinding_cross_origin_and_missing_peers() {
        use http_body_util::BodyExt;
        use axum::extract::ConnectInfo;
        use std::os::unix::fs::PermissionsExt;
        let temp=tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let home=temp.path().join("profile");
        let state=HttpServerState::build_with_nero_home(GatewayConfig::default(),home.clone()).await.unwrap();
        let fixture="model: synthetic:local\n# synthetic owner data fixture";
        nero_config::private_file::write_private_file(&home.join("config.yaml"),fixture.as_bytes()).unwrap();
        let app=router_with_security(state.clone(),Arc::new(validate_listener("127.0.0.1:0".parse().unwrap(),test_security(None)).unwrap()),http_cors_layer(vec![]));
        let request=|uri:&str,host:&str,origin:Option<&str>,peer:Option<&str>,ws:bool,method:Method| {
            let mut request=axum::http::Request::builder().uri(uri).method(method).header(header::HOST,host);
            if let Some(origin)=origin { request=request.header(header::ORIGIN,origin); }
            if let Some(peer)=peer { request=request.extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap())); }
            if ws {request=request.header(header::UPGRADE,"websocket").header(header::CONNECTION,"upgrade").header("sec-websocket-version","13").header("sec-websocket-key","dGhlIHNhbXBsZSBub25jZQ==");}
            request.body(Body::empty()).unwrap()
        };
        let local=Some("127.0.0.1:54321");
        let valid=app.clone().oneshot(request("/api/config/raw","localhost:8080",None,local,false,Method::GET)).await.unwrap();
        assert_eq!(valid.status(),StatusCode::UNAUTHORIZED);
        assert!(!String::from_utf8_lossy(&valid.into_body().collect().await.unwrap().to_bytes()).contains("synthetic owner data fixture"));
        assert_eq!(app.clone().oneshot(request("/api/config/defaults","localhost:8080",None,local,false,Method::GET)).await.unwrap().status(),StatusCode::OK);
        for (host,origin,peer) in [
            ("attacker.invalid",Some("http://attacker.invalid"),local),
            ("localhost:8080",Some("https://attacker.invalid"),local),
            ("localhost:8080",None,None),
            ("localhost:8080",None,Some("192.0.2.10:54321")),
            ("localhost.attacker.invalid",None,local),
            ("localhost:65536",None,local),
        ] {
            let response=app.clone().oneshot(request("/api/config/raw",host,origin,peer,false,Method::GET)).await.unwrap();
            assert_eq!(response.status(),StatusCode::FORBIDDEN);
            assert!(!String::from_utf8_lossy(&response.into_body().collect().await.unwrap().to_bytes()).contains("synthetic owner data fixture"));
        }
        for path in ["/v1/ws/fixture", "/v1/ws-stream/fixture"] {
            let response=app.clone().oneshot(request(path,"localhost:8080",Some("https://attacker.invalid"),local,true,Method::GET)).await.unwrap();
            assert_eq!(response.status(),StatusCode::FORBIDDEN);
        }
        let mut rebinding=request("/api/config/raw","localhost:8080",None,local,false,Method::GET);
        rebinding.headers_mut().insert("sec-fetch-site",HeaderValue::from_static("cross-site"));
        assert_eq!(app.clone().oneshot(rebinding).await.unwrap().status(),StatusCode::FORBIDDEN);
        let mut forwarded=request("/api/config/raw","localhost:8080",None,local,false,Method::GET);
        forwarded.headers_mut().insert("x-forwarded-host",HeaderValue::from_static("localhost:8080"));
        assert_eq!(app.clone().oneshot(forwarded).await.unwrap().status(),StatusCode::FORBIDDEN);
        // Valid local CLI and canonical IPv6 browser remain allowed.
        assert_eq!(app.clone().oneshot(request("/api/config/defaults","[::1]:8080",Some("http://[::1]:8080"),Some("[::1]:54321"),false,Method::GET)).await.unwrap().status(),StatusCode::OK);
        // Even a configured key cannot authorize query-token REST or a
        // cross-origin WS request. A valid socket URL token reaches the WS
        // extractor; the in-process HTTP fixture has no real upgrade stream.
        let keyed=router_with_security(state,Arc::new(validate_listener("127.0.0.1:0".parse().unwrap(),test_security(Some("synthetic-fixture-key"))).unwrap()),http_cors_layer(vec![]));
        let rest=keyed.clone().oneshot(request("/api/config/raw?token=synthetic-fixture-key","localhost:8080",None,local,false,Method::GET)).await.unwrap();
        assert_eq!(rest.status(),StatusCode::UNAUTHORIZED);
        let mut cli=request("/api/config/raw","localhost:8080",None,local,false,Method::GET);
        cli.headers_mut().insert(header::AUTHORIZATION,HeaderValue::from_static("Bearer synthetic-fixture-key"));
        assert_eq!(keyed.clone().oneshot(cli).await.unwrap().status(),StatusCode::OK);
        for path in ["/v1/ws/fixture?token=synthetic-fixture-key","/v1/ws-stream/fixture?token=synthetic-fixture-key"] {
            let cross=keyed.clone().oneshot(request(path,"localhost:8080",Some("https://attacker.invalid"),local,true,Method::GET)).await.unwrap();
            assert_eq!(cross.status(),StatusCode::FORBIDDEN);
            let response=keyed.clone().oneshot(request(path,"localhost:8080",Some("http://localhost:8080"),local,true,Method::GET)).await.unwrap();
            assert_ne!(response.status(),StatusCode::UNAUTHORIZED);
            assert_ne!(response.status(),StatusCode::FORBIDDEN);
            assert!(!String::from_utf8_lossy(&response.into_body().collect().await.unwrap().to_bytes()).contains("synthetic-fixture-key"));
            let response=keyed.clone().oneshot(request(path,"localhost:8080",None,local,false,Method::GET)).await.unwrap();
            assert_eq!(response.status(),StatusCode::UNAUTHORIZED);
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn raw_owner_projections_require_key_and_selected_private_values_only() {
        use http_body_util::BodyExt;
        use std::os::unix::fs::PermissionsExt;
        let root=tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let home=root.path().join("profile");
        let state=HttpServerState::build_with_nero_home(GatewayConfig::default(),home.clone()).await.unwrap();
        let secret="synthetic-selected-config-value";
        let env_value="synthetic-selected-env-value";
        nero_config::private_file::write_private_file(&home.join("config.yaml"),format!("llm_providers:\n  fixture:\n    api_key: {secret}\n").as_bytes()).unwrap();
        nero_config::private_file::write_private_file(&home.join(".env"), format!("OPENAI_API_KEY={env_value}\nNERO_HTTP_API_KEY=synthetic-hidden-server-key\n").as_bytes()).unwrap();
        let app=|key|router_with_security(state.clone(),Arc::new(test_security(key)),http_cors_layer(vec![]));
        let request=|path:&str,method:Method,key:Option<&str>,body:Option<&str>| {
            let mut req=axum::http::Request::builder().uri(path).method(method).header(header::CONTENT_TYPE,"application/json");
            if let Some(key)=key {req=req.header(header::AUTHORIZATION,format!("Bearer {key}"));}
            req.body(Body::from(body.unwrap_or("").to_owned())).unwrap()
        };
        let unkeyed=app(None);
        for (path,method,body) in [("/api/config",Method::GET,None),("/api/config/raw",Method::GET,None),("/api/config/raw",Method::HEAD,None),("/api/env/reveal",Method::POST,Some(r#"{"key":"OPENAI_API_KEY"}"#))] {
            let reply=unkeyed.clone().oneshot(request(path,method,None,body)).await.unwrap();
            assert_eq!(reply.status(),StatusCode::UNAUTHORIZED);
            let text=reply.into_body().collect().await.unwrap().to_bytes();
            assert!(!String::from_utf8_lossy(&text).contains(secret));
            assert!(!String::from_utf8_lossy(&text).contains(env_value));
        }
        for path in ["/api/config/defaults","/api/config/schema","/api/env","/api/status"] {
            let reply=unkeyed.clone().oneshot(request(path,Method::GET,None,None)).await.unwrap();
            assert_eq!(reply.status(),StatusCode::OK);
            let text=reply.into_body().collect().await.unwrap().to_bytes();
            assert!(!String::from_utf8_lossy(&text).contains(env_value));
            assert!(!String::from_utf8_lossy(&text).contains(secret));
        }
        let key="synthetic-local-header-key";
        let keyed=app(Some(key));
        for path in ["/api/config","/api/config/raw"] {
            let denied=keyed.clone().oneshot(request(&format!("{path}?token={key}"),Method::GET,None,None)).await.unwrap();
            assert_eq!(denied.status(),StatusCode::UNAUTHORIZED);
            let reply=keyed.clone().oneshot(request(path,Method::GET,Some(key),None)).await.unwrap();
            assert_eq!(reply.status(),StatusCode::OK);
            assert_eq!(reply.headers()[header::CACHE_CONTROL],"no-store");
            assert!(String::from_utf8_lossy(&reply.into_body().collect().await.unwrap().to_bytes()).contains(secret));
        }
        let reply=keyed.clone().oneshot(request("/api/env/reveal",Method::POST,Some(key),Some(r#"{"key":"OPENAI_API_KEY"}"#))).await.unwrap();
        assert_eq!(reply.status(),StatusCode::OK);
        assert_eq!(reply.headers()[header::CACHE_CONTROL],"no-store");
        let text=reply.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&text).contains(env_value));
        let reply=keyed.clone().oneshot(request("/api/env/reveal",Method::POST,Some(key),Some(r#"{"key":"NERO_HTTP_API_KEY"}"#))).await.unwrap();
        assert_eq!(reply.status(),StatusCode::BAD_REQUEST);
        assert!(!String::from_utf8_lossy(&reply.into_body().collect().await.unwrap().to_bytes()).contains("synthetic-hidden-server-key"));
        let reply=keyed.clone().oneshot(request("/api/env/reveal",Method::POST,Some(key),Some(r#"{"key":"ANTHROPIC_API_KEY"}"#))).await.unwrap();
        assert_eq!(reply.status(),StatusCode::NOT_FOUND);
        // No-key remains refused after any file changes. Keyed reads fail
        // closed if the selected credential/config file is symlinked.
        std::fs::remove_file(home.join("config.yaml")).unwrap();
        let outside=root.path().join("unrelated.yaml");
        nero_config::private_file::write_private_file(&outside,b"# synthetic unrelated fixture").unwrap();
        std::os::unix::fs::symlink(&outside,home.join("config.yaml")).unwrap();
        for path in ["/api/config","/api/config/raw"] {
            let reply=keyed.clone().oneshot(request(path,Method::GET,Some(key),None)).await.unwrap();
            assert_eq!(reply.status(),StatusCode::SERVICE_UNAVAILABLE);
            assert!(!String::from_utf8_lossy(&reply.into_body().collect().await.unwrap().to_bytes()).contains("synthetic unrelated fixture"));
        }
    }
}

#[cfg(unix)]
pub mod shared_shell_preview;

#![cfg(unix)]
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use futures::stream::BoxStream;
use nero_agent::{
    local_agent_service::LocalAgentService,
    session_persistence::SessionPersistence,
    session_scope::{create_http_session, initialize_http_db, snapshot_http_session},
};
use nero_core::{AgentError, LlmProvider, LlmResponse, Message, StreamChunk, ToolSchema};
use nero_server::HttpServerState;
use serde_json::{json, Value};
use std::{
    os::unix::fs::PermissionsExt,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{Notify, Semaphore};
use tower::ServiceExt;
struct FixtureProvider {
    started: Notify,
    release: Semaphore,
    calls: AtomicUsize,
}
#[async_trait::async_trait]
impl LlmProvider for FixtureProvider {
    async fn chat_completion(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        self.release.acquire().await.unwrap().forget();
        Ok(LlmResponse {
            message: Message::assistant("fixture reply"),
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
        panic!("unexpected stream")
    }
}
async fn send(app: &Router, text: &str) -> StatusCode {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/sessions/owned/messages")
                .header("content-type", "application/json")
                .body(Body::from(json!({"text":text}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn actual_legacy_http_route_claims_before_provider_and_rejects_unverified_service() {
    let t = tempfile::tempdir().unwrap();
    let home = t.path().canonicalize().unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    initialize_http_db(&home).unwrap();
    create_http_session(&home, "owned", "Owned", None).unwrap();
    let mut config = nero_config::GatewayConfig::default();
    config.home_dir = Some(home.to_string_lossy().into());
    config.model = Some("fixture".into());
    config.agent.background_review_enabled = false;
    let provider = Arc::new(FixtureProvider {
        started: Notify::new(),
        release: Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    let mk = |scoped| {
        let p = provider.clone();
        let service = LocalAgentService::new_with_provider_factory(
            Arc::new(config.clone()),
            Arc::new(nero_tools::ToolRegistry::new()),
            Arc::new(SessionPersistence::new(&home)),
            Arc::new(move |_, _| p.clone()),
        );
        if scoped {
            service.with_http_session_scope(home.clone())
        } else {
            service
        }
    };
    let rejected = nero_server::router(
        HttpServerState::build_with_agent_service(config.clone(), Arc::new(mk(false)))
            .await
            .unwrap(),
    );
    assert_eq!(
        send(&rejected, "unscoped").await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let app = nero_server::router(
        HttpServerState::build_with_agent_service(config.clone(), Arc::new(mk(true)))
            .await
            .unwrap(),
    );
    let worker = app.clone();
    let first = tokio::spawn(async move { send(&worker, "first").await });
    tokio::time::timeout(Duration::from_secs(3), provider.started.notified())
        .await
        .unwrap();
    assert_eq!(send(&app, "competing").await, StatusCode::CONFLICT);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    provider.release.add_permits(1);
    assert_eq!(first.await.unwrap(), StatusCode::OK);
    assert_eq!(
        snapshot_http_session(&home, "owned")
            .unwrap()
            .messages
            .len(),
        2
    );
    let conn = rusqlite::Connection::open(home.join("sessions.db")).unwrap();
    let claims: i64 = conn
        .query_row("SELECT COUNT(*) FROM nero_native_turn_claims", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(claims, 0);
}

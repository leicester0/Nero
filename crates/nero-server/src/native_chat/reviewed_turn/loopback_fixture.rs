//! Actual synthetic loopback protocol acceptance, linked ONLY into Unix test
//! binaries. No active native or legacy route uses it. The host-only protocol
//! and UTC read remain unconnected in release builds. No continuation or
//! result forwarding is implemented.
use super::*;
use axum::{extract::State, http::HeaderMap, response::IntoResponse, routing::post, Json, Router};
use nero_agent::session_scope::{create_http_session, initialize_http_db};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicUsize;
use tokio::sync::Notify;

const FIXTURE_ROUTE: &str = "fixture:utc-pilot";
const FIXTURE_MODEL: &str = "utc-pilot";
const FIXTURE_PROMPT: &str = "Synthetic UTC proposal fixture. Request the defined function once, no other action.";

/// Private test-host intent from the actual bound synthetic listener only.
/// Never derive this from a request, model, arbitrary URL or ambient provider.
struct FixtureIntent {
    peer: SocketAddr,
}
fn exact_fixture_url(peer: SocketAddr) -> Option<Url> {
    if peer.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) || peer.port() == 0 {
        return None;
    }
    Url::parse(&format!("http://{peer}/v1/chat/completions")).ok()
}

impl PilotTurn {
    /// Test-link-only actual request. The fixed synthetic prompt is the only
    /// message, including when the real session snapshot contains other rows.
    /// Claim lifetime is owned by this future; abort/drop releases it.
    async fn request_fixture_proposal(
        self,
        context: &NativeTextContext,
        session: &str,
        intent: FixtureIntent,
    ) -> Result<PendingPilotReview, ChatFailure> {
        self.verify(context, session)?;
        let configured = provider(&context.config).ok_or_else(ChatFailure::unavailable)?;
        let url = exact_fixture_url(intent.peer).ok_or_else(ChatFailure::unavailable)?;
        if configured.url != url || configured.route != FIXTURE_ROUTE
            || configured.model != FIXTURE_MODEL || configured.stream
            || configured.key_spec.is_some() || context.credential.is_some()
            || configured.temperature.is_some()
        {
            return Err(ChatFailure::conflict());
        }
        let client = reqwest::Client::builder()
            .no_proxy().redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5)).build()
            .map_err(|_| ChatFailure::unavailable())?;
        let request = json!({
            "model": FIXTURE_MODEL, "stream": false,
            "max_tokens": configured.max_tokens.min(128),
            "messages":[{"role":"user", "content":FIXTURE_PROMPT}],
            "tools":[{"type":"function", "function":{
                "name":FIXED_TOOL, "description":"Read current UTC date/time only after trusted host approval.",
                "parameters":{"type":"object","properties":{},"required":[],"additionalProperties":false}
            }}],
            "tool_choice":{"type":"function","function":{"name":FIXED_TOOL}}
        });
        self.verify(context, session)?;
        let response = tokio::select! {
            biased;
            _ = async {
                while !self.cancelled.load(Ordering::Acquire) && Instant::now() < self.ticket.expires {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => return Err(ChatFailure::conflict()),
            result = async {
                let response = client.post(url).json(&request).send().await.map_err(|_| ChatFailure::upstream())?;
                if !response.status().is_success() || response.content_length().is_some_and(|n| n > MAX_PROPOSAL as u64) {
                    return Err(ChatFailure::upstream());
                }
                let mime = response.headers().get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()).and_then(|v| v.split(';').next()).map(str::trim);
                if mime != Some("application/json") { return Err(ChatFailure::upstream()); }
                let mut bytes = Vec::new();
                let mut stream = response.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|_| ChatFailure::upstream())?;
                    if bytes.len().saturating_add(chunk.len()) > MAX_PROPOSAL {
                        return Err(ChatFailure::upstream());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok::<_, ChatFailure>(bytes)
            } => result?,
        };
        self.verify(context, session)?;
        self.prepare_review(context, session, &response)
    }
}

#[derive(Clone)]
struct Mock {
    records: Arc<Mutex<Vec<(bool, Value)>>>,
    mode: Arc<AtomicUsize>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}
async fn mock_endpoint(
    State(mock): State<Mock>,
    headers: HeaderMap,
    Json(value): Json<Value>,
) -> axum::response::Response {
    mock.records.lock().unwrap().push((headers.contains_key(axum::http::header::AUTHORIZATION), value));
    mock.started.notify_one();
    match mock.mode.load(Ordering::SeqCst) {
        1 => return ([(axum::http::header::CONTENT_TYPE, "application/json")], "invalid fixture JSON").into_response(),
        2 => return (StatusCode::TEMPORARY_REDIRECT, [(axum::http::header::LOCATION, "/v1/chat/completions")]).into_response(),
        3 => return ([(axum::http::header::CONTENT_TYPE, "application/json")], "x".repeat(MAX_PROPOSAL + 1)).into_response(),
        4 => mock.release.notified().await,
        5 => return Json(json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{
            "role":"assistant","content":null,"tool_calls":[{"id":"fixture-call","type":"function","function":{
                "name":"terminal","arguments":"{}"
            }}]
        }}]})).into_response(),
        _ => {}
    }
    Json(json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{
        "role":"assistant","content":null,"tool_calls":[{"id":"fixture-call","type":"function","function":{
            "name":FIXED_TOOL,"arguments":"{}"
        }}]
    }}]})).into_response()
}

struct Server {
    peer: SocketAddr,
    mock: Mock,
    task: tokio::task::JoinHandle<()>,
}
impl Server {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = listener.local_addr().unwrap();
        let mock = Mock {
            records: Arc::new(Mutex::new(Vec::new())),
            mode: Arc::new(AtomicUsize::new(0)),
            started: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        };
        let router = Router::new().route("/v1/chat/completions", post(mock_endpoint)).with_state(mock.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap(); });
        Self { peer, mock, task }
    }
    fn intent(&self) -> FixtureIntent { FixtureIntent { peer: self.peer } }
    fn count(&self) -> usize { self.mock.records.lock().unwrap().len() }
}
impl Drop for Server {
    fn drop(&mut self) { self.task.abort(); }
}

struct Fixture {
    _home: tempfile::TempDir,
    context: NativeTextContext,
}
impl Fixture {
    fn new(server: &Server, model: &str, key: Option<&str>) -> Self {
        let home = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let path = home.path().canonicalize().unwrap();
        initialize_http_db(&path).unwrap();
        create_http_session(&path, "one", "Synthetic selected session", None).unwrap();
        let conn = rusqlite::Connection::open(path.join("sessions.db")).unwrap();
        conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('one','user','PRIVATE_FIXTURE_HISTORY','fixture')", []).unwrap();
        drop(conn);
        let mut config = GatewayConfig::default();
        config.model = Some(model.into());
        config.llm_providers.insert("fixture".into(), nero_config::LlmProviderConfig {
            base_url: Some(format!("http://{}/v1", server.peer)),
            api_key: key.map(str::to_owned), ..Default::default()
        });
        nero_config::private_file::write_private_file(&path.join("config.yaml"),
            serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
        let context = NativeTextContext::from_explicit_profile(path).ok().unwrap();
        Self { _home: home, context }
    }
    fn snapshot(&self) -> HttpSessionSnapshot {
        snapshot_http_session(&self.context.home, "one").unwrap()
    }
    fn begin(&self, cancel: Arc<AtomicBool>) -> PilotTurn {
        PilotTurn::begin(&self.context, "one", &self.snapshot(), cancel).ok().unwrap()
    }
    fn claims(&self) -> i64 {
        let conn = rusqlite::Connection::open(self.context.home.join("sessions.db")).unwrap();
        conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims", [], |row| row.get(0)).unwrap()
    }
}

#[tokio::test]
async fn actual_loopback_proposal_exact_owner_review_and_utc_clock_without_history_or_forwarding() {
    let server = Server::new().await;
    let f = Fixture::new(&server, FIXTURE_ROUTE, None);
    let before = f.snapshot();
    let pending = f.begin(Arc::new(AtomicBool::new(false)))
        .request_fixture_proposal(&f.context, "one", server.intent()).await.ok().unwrap();
    assert_eq!(server.count(), 1);
    {
        let records = server.mock.records.lock().unwrap();
        assert!(!records[0].0);
        let body = &records[0].1;
        assert_eq!(body["model"], FIXTURE_MODEL);
        assert_eq!(body["stream"], false);
        assert_eq!(body["messages"], json!([{"role":"user","content":FIXTURE_PROMPT}]));
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
        assert_eq!(body["tools"][0]["function"]["name"], FIXED_TOOL);
        assert_eq!(body["tools"][0]["function"]["parameters"]["properties"], json!({}));
        assert_eq!(body["tools"][0]["function"]["parameters"]["additionalProperties"], false);
        assert_eq!(body["tool_choice"]["function"]["name"], FIXED_TOOL);
        assert!(!body.to_string().contains("PRIVATE_FIXTURE_HISTORY"));
    }
    let review = pending.preview(&f.context, "one").ok().unwrap();
    assert!(!review.execution_authorized);
    assert_eq!(f.claims(), 1);
    let approved = pending.approve_utc_read(&f.context, "one", &review.id, UtcReadDecision::ApproveUtcRead).ok().unwrap();
    let lower = chrono::Utc::now();
    let reading = approved.read(&f.context, "one").ok().unwrap();
    let upper = chrono::Utc::now();
    assert!(reading.timestamp >= lower && reading.timestamp <= upper);
    assert_eq!(reading.exact_call.call_id, "fixture-call");
    assert_eq!(f.snapshot().revision, before.revision);
    assert_eq!(f.snapshot().messages.len(), 1);
    drop(reading);
    assert_eq!(f.claims(), 0);
    // No second provider request, no tool message, no assistant row.
    assert_eq!(server.count(), 1);
    assert_eq!(f.snapshot().revision, before.revision);
}

#[tokio::test]
async fn exact_fixture_gate_and_response_bounds_fail_closed_without_history() {
    let server = Server::new().await;
    let other = Server::new().await;
    let f = Fixture::new(&server, FIXTURE_ROUTE, None);
    let before = f.snapshot();
    assert!(f.begin(Arc::new(AtomicBool::new(false)))
        .request_fixture_proposal(&f.context, "one", other.intent()).await.is_err());
    assert_eq!(server.count(), 0);
    assert_eq!(other.count(), 0);
    assert_eq!(f.claims(), 0);
    for (model,key) in [("fixture:wrong",None),(FIXTURE_ROUTE,Some("synthetic-fixture-key"))] {
        let rejected = Fixture::new(&server, model, key);
        assert!(rejected.begin(Arc::new(AtomicBool::new(false)))
            .request_fixture_proposal(&rejected.context, "one", server.intent()).await.is_err());
        assert_eq!(rejected.claims(), 0);
    }
    assert_eq!(server.count(), 0);
    for (index,mode) in [1,2,3,5].into_iter().enumerate() {
        server.mock.mode.store(mode, Ordering::SeqCst);
        assert!(f.begin(Arc::new(AtomicBool::new(false)))
            .request_fixture_proposal(&f.context, "one", server.intent()).await.is_err());
        assert_eq!(server.count(), index + 1, "no redirect or retry");
        assert_eq!(f.claims(), 0);
        assert_eq!(f.snapshot().revision, before.revision);
    }
}

#[tokio::test]
async fn actual_loopback_cancel_abort_and_stale_response_release_claim_without_proposal() {
    for mode in ["cancel", "abort", "stale"] {
        let server = Server::new().await;
        let f = Fixture::new(&server, FIXTURE_ROUTE, None);
        let before = f.snapshot();
        server.mock.mode.store(4, Ordering::SeqCst);
        let cancel = Arc::new(AtomicBool::new(false));
        let turn = f.begin(cancel.clone());
        let context = f.context.clone();
        let intent = server.intent();
        let pending = tokio::spawn(async move { turn.request_fixture_proposal(&context, "one", intent).await });
        tokio::time::timeout(Duration::from_secs(3), server.mock.started.notified()).await.unwrap();
        assert_eq!(f.snapshot().revision, before.revision);
        assert_eq!(f.claims(), 1);
        match mode {
            "cancel" => {
                cancel.store(true, Ordering::Release);
                assert!(tokio::time::timeout(Duration::from_secs(3), pending).await.unwrap().ok().unwrap().is_err());
            }
            "abort" => {
                pending.abort();
                assert!(pending.await.err().unwrap().is_cancelled());
            }
            _ => {
                let conn = rusqlite::Connection::open(f.context.home.join("sessions.db")).unwrap();
                conn.execute("UPDATE sessions SET title='External synthetic revision' WHERE id='one'", []).unwrap();
                drop(conn);
                server.mock.release.notify_one();
                assert!(tokio::time::timeout(Duration::from_secs(3), pending).await.unwrap().ok().unwrap().is_err());
            }
        }
        assert_eq!(f.claims(), 0);
        assert_eq!(f.snapshot().messages.len(), before.messages.len());
        assert_eq!(f.snapshot().messages[0].content, before.messages[0].content);
        assert_eq!(server.count(), 1);
    }
}

#![cfg(unix)]
//! Trusted desktop wrapper acceptance, independent of the web route and
//! ordinary desktop text. Only a disposable loopback model is contacted.
use axum::{extract::State, http::HeaderMap, response::IntoResponse, routing::post, Json, Router};
use nero_agent::session_scope::{create_http_session, initialize_http_db, snapshot_http_session};
use nero_server::desktop_utc::{DesktopUtcDecision, DesktopUtcOutcome, DesktopUtcPilot};
use serde_json::{json, Value};
use std::{os::unix::fs::PermissionsExt, path::PathBuf, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};
use tokio::sync::Notify;

#[derive(Clone)]
struct Mock {
    records: Arc<Mutex<Vec<(bool, Value)>>>,
    block: Arc<AtomicBool>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}
async fn endpoint(State(mock): State<Mock>, headers: HeaderMap, Json(body): Json<Value>) -> axum::response::Response {
    mock.records.lock().unwrap().push((headers.contains_key(axum::http::header::AUTHORIZATION), body));
    mock.started.notify_one();
    if mock.block.load(Ordering::SeqCst) { mock.release.notified().await; }
    Json(json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{
        "role":"assistant","content":null,"tool_calls":[{"id":"private-fixture-call","type":"function","function":{
            "name":"native_utc_time","arguments":"{}"
        }}]
    }}]})).into_response()
}
struct Server {
    base: String,
    mock: Mock,
    task: tokio::task::JoinHandle<()>,
}
impl Server {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1",listener.local_addr().unwrap());
        let mock = Mock {
            records: Arc::new(Mutex::new(vec![])), block: Arc::new(AtomicBool::new(false)),
            started: Arc::new(Notify::new()), release: Arc::new(Notify::new()),
        };
        let app = Router::new().route("/v1/chat/completions",post(endpoint)).with_state(mock.clone());
        let task = tokio::spawn(async move { axum::serve(listener,app).await.unwrap(); });
        Self { base, mock, task }
    }
    fn count(&self) -> usize { self.mock.records.lock().unwrap().len() }
}
impl Drop for Server { fn drop(&mut self) { self.task.abort(); } }

struct Fixture {
    _home: tempfile::TempDir,
    home: PathBuf,
}
impl Fixture {
    fn new(base:&str, enabled:bool, key:Option<&str>, stream:bool) -> Self {
        let temp = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        initialize_http_db(&home).unwrap();
        create_http_session(&home,"one","Desktop fixture",None).unwrap();
        create_http_session(&home,"two","Other desktop fixture",None).unwrap();
        let conn = rusqlite::Connection::open(home.join("sessions.db")).unwrap();
        conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('one','user','PRIVATE_DESKTOP_HISTORY','fixture')",[]).unwrap();
        drop(conn);
        let mut config = nero_config::GatewayConfig::default();
        config.native_utc_pilot = enabled;
        config.streaming.enabled = stream;
        config.model = Some("fixture:desktop-utc".into());
        config.llm_providers.insert("fixture".into(),nero_config::LlmProviderConfig {
            base_url:Some(base.into()),api_key:key.map(str::to_owned),..Default::default()
        });
        nero_config::private_file::write_private_file(&home.join("config.yaml"),serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
        Self { _home:temp, home }
    }
    fn enabled(server:&Server)->Self { Self::new(&server.base,true,None,false) }
    fn open(&self)->Arc<DesktopUtcPilot> { DesktopUtcPilot::open(self.home.clone()).ok().unwrap() }
    fn revision(&self)->[u8;32] { snapshot_http_session(&self.home,"one").unwrap().revision }
    fn claims(&self)->i64 {
        let conn=rusqlite::Connection::open(self.home.join("sessions.db")).unwrap();
        if !conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='nero_native_turn_claims')",[],|r|r.get::<_,bool>(0)).unwrap() { return 0; }
        conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get(0)).unwrap()
    }
}

#[tokio::test]
async fn selected_private_desktop_opt_in_default_off_and_incompatible_routes_never_request() {
    let server=Server::new().await;
    for (base,enabled,key,stream) in [
        (server.base.clone(),false,None,false),
        (server.base.clone(),true,Some("synthetic-literal"),false),
        (server.base.clone(),true,Some("${NERO_DESKTOP_FIXTURE_MISSING_KEY}"),false),
        (server.base.clone(),true,None,true),
        (server.base.replace("127.0.0.1","localhost"),true,None,false),
        (server.base.replace("127.0.0.1","127.1"),true,None,false),
        (server.base.replace("/v1","/other"),true,None,false),
    ] {
        let f=Fixture::new(&base,enabled,key,stream);
        assert!(DesktopUtcPilot::open(f.home.clone()).is_err());
        assert_eq!(f.claims(),0);
    }
    let f=Fixture::enabled(&server);
    std::fs::set_permissions(f.home.join("config.yaml"),std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(DesktopUtcPilot::open(f.home.clone()).is_err());
    assert_eq!(std::fs::metadata(f.home.join("config.yaml")).unwrap().permissions().mode()&0o777,0o644);
    assert_eq!(server.count(),0);
}

#[tokio::test]
async fn actual_desktop_wrapper_same_runtime_exact_owner_read_no_history_forwarding_or_raw_call() {
    let server=Server::new().await;
    let f=Fixture::enabled(&server);
    let other=Fixture::enabled(&server);
    let pilot=f.open();
    let other_pilot=other.open();
    let before=f.revision();
    let id=pilot.issue("one").ok().unwrap();
    assert!(pilot.available());
    assert_eq!(server.count(),0);
    assert!(pilot.start("two",&id).await.is_err());
    assert!(other_pilot.start("one",&id).await.is_err());
    let review=pilot.start("one",&id).await.ok().unwrap();
    assert_eq!(review.start_id,id);
    assert!(!review.execution_authorized);
    assert!(!review.title.contains("private-fixture-call"));
    assert!(!review.scope.contains("private-fixture-call"));
    assert!(pilot.start("one",&id).await.is_err());
    assert!(pilot.decide("two",&review.review_id,DesktopUtcDecision::ApproveUtcRead).is_err());
    assert!(other_pilot.decide("one",&review.review_id,DesktopUtcDecision::ApproveUtcRead).is_err());
    assert_eq!(pilot.review("one").unwrap().review_id,review.review_id);
    assert_eq!(f.claims(),1);
    let before_clock=chrono::Utc::now();
    let outcome=pilot.decide("one",&review.review_id,DesktopUtcDecision::ApproveUtcRead).ok().unwrap();
    let after_clock=chrono::Utc::now();
    let DesktopUtcOutcome::Captured{timestamp_utc,meaning}=outcome else {panic!("expected clock")};
    let clock=chrono::DateTime::parse_from_rfc3339(&timestamp_utc).unwrap().with_timezone(&chrono::Utc);
    assert!(clock>=before_clock&&clock<=after_clock);
    assert!(meaning.contains("no result forwarded"));
    assert!(pilot.decide("one",&review.review_id,DesktopUtcDecision::ApproveUtcRead).is_err());
    assert_eq!(f.claims(),0);
    assert_eq!(f.revision(),before);
    assert_eq!(server.count(),1);
    {
        let records=server.mock.records.lock().unwrap();
        assert!(!records[0].0);
        assert_eq!(records[0].1["messages"],json!([{"role":"user","content":"What is the current UTC date and time? Request the defined UTC time function exactly once."}]));
        assert!(!records[0].1.to_string().contains("PRIVATE_DESKTOP_HISTORY"));
        assert_eq!(records[0].1["tools"].as_array().unwrap().len(),1);
    }
    let id=pilot.issue("one").ok().unwrap();
    let review=pilot.start("one",&id).await.ok().unwrap();
    assert!(matches!(pilot.decide("one",&review.review_id,DesktopUtcDecision::Deny),Ok(DesktopUtcOutcome::Denied)));
    assert_eq!(f.claims(),0);
    assert_eq!(f.revision(),before);
    assert_eq!(server.count(),2);
}

#[tokio::test]
async fn desktop_in_flight_cancel_shutdown_drop_and_stale_scope_release_exact_claim() {
    for action in ["cancel","shutdown","abort"] {
        let server=Server::new().await;
        let f=Fixture::enabled(&server);
        let pilot=f.open();
        let before=f.revision();
        server.mock.block.store(true,Ordering::SeqCst);
        let id=pilot.issue("one").ok().unwrap();
        let start_id=id.clone();
        let worker=pilot.clone();
        let pending=tokio::spawn(async move { worker.start("one",&start_id).await });
        tokio::time::timeout(Duration::from_secs(3),server.mock.started.notified()).await.unwrap();
        assert_eq!(pilot.in_flight("one").as_deref(),Some(id.as_str()));
        assert_eq!(f.claims(),1);
        match action {
            "cancel" => {
                assert!(!pilot.cancel("two",&id));
                assert!(pilot.cancel("one",&id));
                assert!(tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().ok().unwrap().is_err());
            }
            "shutdown" => {
                pilot.shutdown();
                assert!(tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().ok().unwrap().is_err());
                assert!(!pilot.available());
            }
            _ => {
                pending.abort();
                assert!(pending.await.err().unwrap().is_cancelled());
            }
        }
        assert_eq!(f.claims(),0);
        assert_eq!(f.revision(),before);
        assert_eq!(server.count(),1);
    }
    let server=Server::new().await;
    let f=Fixture::enabled(&server);
    let before=f.revision();
    let pilot=f.open();
    let id=pilot.issue("one").ok().unwrap();
    let _review=pilot.start("one",&id).await.ok().unwrap();
    pilot.leave_view();
    assert_eq!(f.claims(),0);
    let id=pilot.issue("one").ok().unwrap();
    let review=pilot.start("one",&id).await.ok().unwrap();
    nero_config::private_file::write_private_file(&f.home.join("config.yaml"),b"synthetic changed profile").unwrap();
    assert!(!pilot.available());
    assert!(pilot.decide("one",&review.review_id,DesktopUtcDecision::ApproveUtcRead).is_err());
    assert_eq!(f.claims(),0);
    assert_eq!(f.revision(),before);
    let f=Fixture::enabled(&server);
    let pilot=f.open();
    let id=pilot.issue("one").ok().unwrap();
    let _review=pilot.start("one",&id).await.ok().unwrap();
    assert_eq!(f.claims(),1);
    let weak=Arc::downgrade(&pilot);
    drop(pilot);
    assert!(weak.upgrade().is_none());
    assert_eq!(f.claims(),0);
}

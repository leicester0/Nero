#![cfg(unix)]
//! Trusted desktop wrapper acceptance, independent of the web route and
//! ordinary desktop text. Only a disposable loopback model is contacted.
use axum::{extract::State, http::HeaderMap, response::IntoResponse, routing::post, Json, Router};
use nero_agent::session_scope::{create_http_session, initialize_http_db, snapshot_http_session};
use nero_server::desktop_utc::{
    DesktopUtcDecision, DesktopUtcOutcome, DesktopUtcPilot, DesktopUtcForwardDecision,
    DesktopUtcForwardReview, DesktopUtcReplyCaptureOutcome, DesktopUtcReplyOutcome, DesktopUtcReplyReadDecision,
};
use serde_json::{json, Value};
use std::{os::unix::fs::PermissionsExt, path::PathBuf, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};
use tokio::sync::Notify;

#[derive(Clone)]
struct Mock {
    records: Arc<Mutex<Vec<(bool, Value)>>>,
    block: Arc<AtomicBool>,
    started: Arc<Notify>,
    reply_started: Arc<Notify>,
    release: Arc<Notify>,
}
async fn endpoint(State(mock): State<Mock>, headers: HeaderMap, Json(body): Json<Value>) -> axum::response::Response {
    let continuation=body["messages"].as_array().is_some_and(|m|m.len()==3);
    mock.records.lock().unwrap().push((headers.contains_key(axum::http::header::AUTHORIZATION), body));
    if continuation {mock.reply_started.notify_one();}else{mock.started.notify_one();}
    if mock.block.load(Ordering::SeqCst) { mock.release.notified().await; }
    if continuation {
        return Json(json!({"choices":[{"index":0,"finish_reason":"stop","message":{
            "role":"assistant","content":"Synthetic <literal> [link](https://example.invalid)"
        }}]})).into_response();
    }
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
            started: Arc::new(Notify::new()), reply_started: Arc::new(Notify::new()), release: Arc::new(Notify::new()),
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
        Self::new_modes(base,enabled,false,key,stream)
    }
    fn new_modes(base:&str,enabled:bool,reply:bool,key:Option<&str>,stream:bool)->Self {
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
        config.native_utc_reply_pilot = reply;
        config.streaming.enabled = stream;
        config.model = Some("fixture:desktop-utc".into());
        config.llm_providers.insert("fixture".into(),nero_config::LlmProviderConfig {
            base_url:Some(base.into()),api_key:key.map(str::to_owned),..Default::default()
        });
        nero_config::private_file::write_private_file(&home.join("config.yaml"),serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
        Self { _home:temp, home }
    }
    fn enabled(server:&Server)->Self { Self::new(&server.base,true,None,false) }
    fn reply_enabled(server:&Server)->Self{Self::new_modes(&server.base,true,true,None,false)}
    async fn captured_reply(&self,pilot:&DesktopUtcPilot)->DesktopUtcForwardReview{
        let id=pilot.issue_reply("one").ok().unwrap();
        let clock=pilot.start_reply("one",&id).await.ok().unwrap();
        let DesktopUtcReplyCaptureOutcome::Captured(view)=pilot.capture_reply_clock("one",&clock.review_id,DesktopUtcReplyReadDecision::CaptureForOptionalReply).ok().unwrap() else{panic!("expected capture")};
        view
    }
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

#[tokio::test]
async fn desktop_reply_default_off_separate_exact_owner_reviews_and_actual_two_requests(){
    let server=Server::new().await;
    let off=Fixture::enabled(&server);
    let capture_only=off.open();
    assert!(capture_only.available());
    assert!(!capture_only.reply_available());
    assert!(capture_only.issue_reply("one").is_err());
    let incompatible=Fixture::new_modes(&server.base,false,true,None,false);
    assert!(DesktopUtcPilot::open(incompatible.home.clone()).is_err());
    assert_eq!(server.count(),0);

    let f=Fixture::reply_enabled(&server);
    let other=Fixture::reply_enabled(&server);
    let pilot=f.open();
    let other_pilot=other.open();
    let before=f.revision();
    assert!(pilot.reply_available());
    let start=pilot.issue_reply("one").ok().unwrap();
    assert!(pilot.start("one",&start).await.is_err());
    assert!(pilot.start_reply("two",&start).await.is_err());
    assert!(other_pilot.start_reply("one",&start).await.is_err());
    assert_eq!(server.count(),0);
    let clock=pilot.start_reply("one",&start).await.ok().unwrap();
    assert!(!clock.execution_authorized);
    assert_eq!(server.count(),1);
    assert!(pilot.review("one").is_none());
    assert_eq!(pilot.review_reply_clock("one").unwrap().review_id,clock.review_id);
    assert!(pilot.decide("one",&clock.review_id,DesktopUtcDecision::ApproveUtcRead).is_err());
    let lower=chrono::Utc::now();
    let DesktopUtcReplyCaptureOutcome::Captured(captured)=pilot.capture_reply_clock("one",&clock.review_id,DesktopUtcReplyReadDecision::CaptureForOptionalReply).ok().unwrap() else{panic!("expected capture")};
    let upper=chrono::Utc::now();
    let stamp=chrono::DateTime::parse_from_rfc3339(&captured.timestamp_utc).unwrap().with_timezone(&chrono::Utc);
    assert!(stamp>=lower&&stamp<=upper);
    assert!(captured.destination.contains("fixture:desktop-utc"));
    assert_ne!(captured.forward_id,clock.review_id);
    assert_eq!(pilot.review_forward("one").unwrap().timestamp_utc,captured.timestamp_utc);
    assert_eq!(server.count(),1);
    assert!(pilot.forward_reply("one",&clock.review_id,DesktopUtcForwardDecision::ApproveForward).await.is_err());
    assert!(pilot.forward_reply("two",&captured.forward_id,DesktopUtcForwardDecision::ApproveForward).await.is_err());
    assert!(other_pilot.forward_reply("one",&captured.forward_id,DesktopUtcForwardDecision::ApproveForward).await.is_err());
    assert_eq!(f.claims(),1);
    assert_eq!(server.count(),1);
    let DesktopUtcReplyOutcome::TextProposal{text,meaning}=pilot.forward_reply("one",&captured.forward_id,DesktopUtcForwardDecision::ApproveForward).await.ok().unwrap() else{panic!("expected reply")};
    assert_eq!(text,"Synthetic <literal> [link](https://example.invalid)");
    assert!(meaning.contains("history saved"));
    assert!(pilot.forward_reply("one",&captured.forward_id,DesktopUtcForwardDecision::ApproveForward).await.is_err());
    assert_eq!(server.count(),2);
    assert_eq!(f.claims(),0);
    assert_eq!(f.revision(),before);
    {
        let records=server.mock.records.lock().unwrap();
        assert!(!records[0].0&&!records[1].0);
        let body=&records[1].1;
        assert_eq!(body["messages"],json!([
            {"role":"user","content":"What is the current UTC date and time? Request the defined UTC time function exactly once."},
            {"role":"assistant","content":null,"tool_calls":[{"id":"private-fixture-call","type":"function","function":{"name":"native_utc_time","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"private-fixture-call","content":captured.timestamp_utc}
        ]));
        assert!(!body.to_string().contains("PRIVATE_DESKTOP_HISTORY"));
        for name in ["tools","functions","tool_choice","function_call"]{assert!(body.get(name).is_none());}
    }
    let id=pilot.issue("one").ok().unwrap();
    assert!(pilot.start_reply("one",&id).await.is_err());
    let clock=pilot.start("one",&id).await.ok().unwrap();
    assert!(matches!(pilot.decide("one",&clock.review_id,DesktopUtcDecision::ApproveUtcRead),Ok(DesktopUtcOutcome::Captured{..})));
    assert_eq!(server.count(),3);
    assert_eq!(f.claims(),0);
    assert_eq!(f.revision(),before);
}

#[tokio::test]
async fn desktop_reply_cancel_deny_stale_and_forward_worker_shutdown_no_history(){
    let server=Server::new().await;
    let f=Fixture::reply_enabled(&server);
    let pilot=f.open();
    let before=f.revision();
    let id=pilot.issue_reply("one").ok().unwrap();
    let clock=pilot.start_reply("one",&id).await.ok().unwrap();
    assert!(matches!(pilot.capture_reply_clock("one",&clock.review_id,DesktopUtcReplyReadDecision::Deny),Ok(DesktopUtcReplyCaptureOutcome::Denied)));
    assert_eq!(server.count(),1);
    let captured=f.captured_reply(&pilot).await;
    assert!(matches!(pilot.forward_reply("one",&captured.forward_id,DesktopUtcForwardDecision::Deny).await,Ok(DesktopUtcReplyOutcome::Denied)));
    assert_eq!(f.claims(),0);
    assert_eq!(server.count(),2);
    let captured=f.captured_reply(&pilot).await;
    assert!(!pilot.cancel("one",&captured.start_id));
    assert!(!pilot.cancel_reply("two",&captured.start_id));
    assert!(pilot.cancel_reply("one",&captured.start_id));
    assert!(pilot.forward_reply("one",&captured.forward_id,DesktopUtcForwardDecision::ApproveForward).await.is_err());
    assert_eq!(f.claims(),0);
    assert_eq!(server.count(),3);
    let captured=f.captured_reply(&pilot).await;
    pilot.leave_view();
    assert!(pilot.forward_reply("one",&captured.forward_id,DesktopUtcForwardDecision::ApproveForward).await.is_err());
    assert_eq!(f.claims(),0);
    assert_eq!(server.count(),4);
    let captured=f.captured_reply(&pilot).await;
    nero_config::private_file::write_private_file(&f.home.join("config.yaml"),b"synthetic changed profile").unwrap();
    assert!(!pilot.reply_available());
    assert!(pilot.forward_reply("one",&captured.forward_id,DesktopUtcForwardDecision::ApproveForward).await.is_err());
    assert_eq!(f.claims(),0);
    assert_eq!(server.count(),5);
    assert_eq!(f.revision(),before);
    for action in ["cancel","abort","shutdown"]{
        let server=Server::new().await;
        let f=Fixture::reply_enabled(&server);
        let pilot=f.open();
        let before=f.revision();
        let captured=f.captured_reply(&pilot).await;
        server.mock.block.store(true,Ordering::SeqCst);
        let worker=pilot.clone();
        let id=captured.forward_id.clone();
        let pending=tokio::spawn(async move{worker.forward_reply("one",&id,DesktopUtcForwardDecision::ApproveForward).await});
        tokio::time::timeout(Duration::from_secs(3),server.mock.reply_started.notified()).await.unwrap();
        assert_eq!(pilot.in_flight_reply("one").as_deref(),Some(captured.start_id.as_str()));
        assert_eq!(f.claims(),1);
        match action{
            "cancel"=>{
                assert!(pilot.cancel_reply("one",&captured.start_id));
                assert!(tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().ok().unwrap().is_err());
            }
            "abort"=>{pending.abort();assert!(pending.await.err().unwrap().is_cancelled());}
            _=>{
                pilot.shutdown();
                assert!(tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().ok().unwrap().is_err());
                assert!(!pilot.reply_available());
            }
        }
        assert_eq!(server.count(),2);
        assert_eq!(f.claims(),0);
        assert_eq!(f.revision(),before);
    }
}

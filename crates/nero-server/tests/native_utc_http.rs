#![cfg(unix)]
//! Dedicated local UTC pilot route acceptance. The model is a disposable
//! loopback fixture; never uses live credentials, providers or user profiles.
use axum::{body::Body, extract::{ConnectInfo, State}, http::{header, HeaderMap, Request, StatusCode}, response::IntoResponse, routing::post, Json, Router};
use http_body_util::BodyExt;
use nero_agent::session_scope::{create_http_session, snapshot_http_session};
use nero_server::HttpServerState;
use serde_json::{json, Value};
use std::{net::SocketAddr, os::unix::fs::PermissionsExt, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};
use tokio::sync::Notify;
use tower::ServiceExt;

#[derive(Clone)]
struct Model {
    requests: Arc<Mutex<Vec<(bool, Value)>>>,
    block: Arc<AtomicBool>,
    started: Arc<Notify>,
    reply_started: Arc<Notify>,
    release: Arc<Notify>,
}
async fn model_endpoint(State(model): State<Model>, headers: HeaderMap, Json(value): Json<Value>) -> axum::response::Response {
    let continuation = value["messages"].as_array().is_some_and(|m| m.len()==3);
    model.requests.lock().unwrap().push((headers.contains_key(header::AUTHORIZATION), value));
    if continuation { model.reply_started.notify_one(); } else { model.started.notify_one(); }
    if model.block.load(Ordering::SeqCst) { model.release.notified().await; }
    if continuation {
        return Json(json!({"choices":[{"index":0,"finish_reason":"stop","message":{
            "role":"assistant","content":"Synthetic <script>fixture</script> [link](https://example.invalid)"
        }}]})).into_response();
    }
    Json(json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{
        "role":"assistant","content":null,"tool_calls":[{"id":"private-fixture-model-call","type":"function","function":{
            "name":"native_utc_time","arguments":"{}"
        }}]
    }}]})).into_response()
}
struct Fixture {
    _home: tempfile::TempDir,
    state: HttpServerState,
    app: Router,
    model: Model,
    _server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture { fn drop(&mut self) { self.state.shutdown_native_utc(); self._server.abort(); } }
impl Fixture {
    async fn new(enabled: bool) -> Self {
        Self::new_modes(enabled,false).await
    }
    async fn new_modes(enabled:bool,reply:bool)->Self {
        let home = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let path = home.path().canonicalize().unwrap();
        let model = Model {
            requests: Arc::new(Mutex::new(vec![])),
            block: Arc::new(AtomicBool::new(false)),
            started: Arc::new(Notify::new()),
            reply_started: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let endpoint = Router::new().route("/v1/chat/completions", post(model_endpoint)).with_state(model.clone());
        let server = tokio::spawn(async move { axum::serve(listener, endpoint).await.unwrap(); });
        let mut config = nero_config::GatewayConfig::default();
        config.home_dir = Some(path.to_str().unwrap().into());
        config.native_utc_pilot = enabled;
        config.native_utc_reply_pilot = reply;
        config.model = Some("fixture:utc".into());
        config.llm_providers.insert("fixture".into(), nero_config::LlmProviderConfig {
            base_url: Some(format!("http://{addr}/v1")), ..Default::default()
        });
        nero_config::private_file::write_private_file(&path.join("config.yaml"), serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
        let state = HttpServerState::build_for_listener(config).await.unwrap();
        for id in ["one","two"] {
            create_http_session(&path, id, "Synthetic fixture", None).unwrap();
        }
        let conn = rusqlite::Connection::open(path.join("sessions.db")).unwrap();
        conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('one','user','PRIVATE_UTC_HISTORY','fixture')", []).unwrap();
        drop(conn);
        let app = nero_server::router(state.clone());
        Self { _home: home, state, app, model, _server: server }
    }
    fn count(&self) -> usize { self.model.requests.lock().unwrap().len() }
    fn revision(&self) -> [u8;32] { snapshot_http_session(&self.state.nero_home,"one").unwrap().revision }
    fn message_count(&self) -> usize { snapshot_http_session(&self.state.nero_home,"one").unwrap().messages.len() }
    fn claims(&self) -> i64 {
        let conn = rusqlite::Connection::open(self.state.nero_home.join("sessions.db")).unwrap();
        if !conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')", [], |r| r.get::<_,bool>(0)).unwrap() { return 0; }
        conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims", [], |r| r.get(0)).unwrap()
    }
    async fn ticket(&self, session: &str) -> String {
        let (status, html) = request(&self.app, get(&format!("/native/chat/{session}/utc"))).await;
        assert_eq!(status, StatusCode::OK);
        token(&html,"start_id")
    }
    async fn pending(&self) -> (String,String) {
        let start = self.ticket("one").await;
        let (status, html) = request(&self.app, post_form("/native/chat/one/utc/start", &[("start_id",&start)], ORIGIN)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("Approve UTC read"));
        assert!(!html.contains("private-fixture-model-call"));
        (start, token(&html,"review_id"))
    }
}
const ORIGIN: Option<&str> = Some("http://127.0.0.1:8080");
fn builder(uri: &str) -> axum::http::request::Builder {
    Request::builder().uri(uri).header(header::HOST,"127.0.0.1:8080")
        .extension(ConnectInfo("127.0.0.1:12345".parse::<SocketAddr>().unwrap()))
}
fn get(uri: &str) -> Request<Body> { builder(uri).body(Body::empty()).unwrap() }
fn post_form(uri: &str, fields: &[(&str,&str)], origin: Option<&str>) -> Request<Body> {
    let encoded = reqwest::Url::parse_with_params("http://localhost/", fields.iter().copied()).unwrap();
    let mut req = builder(uri).method("POST").header(header::CONTENT_TYPE,"application/x-www-form-urlencoded");
    if let Some(origin) = origin { req = req.header(header::ORIGIN, origin); }
    req.body(Body::from(encoded.query().unwrap().to_owned())).unwrap()
}
async fn request(app:&Router, req:Request<Body>) -> (StatusCode,String) {
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status,String::from_utf8(bytes.to_vec()).unwrap())
}
fn token(html:&str, field:&str)->String {
    let marker = format!("name=\"{field}\" value=\"");
    let token = html.split_once(&marker).unwrap().1.split('"').next().unwrap();
    assert!(uuid::Uuid::parse_str(token).is_ok());
    token.into()
}
fn decide(review:&str, decision:&str)->Request<Body> {
    post_form("/native/chat/one/utc/decide", &[("review_id",review),("decision",decision)], ORIGIN)
}

#[tokio::test]
async fn off_or_programmatic_context_has_no_utc_route_side_effects() {
    let f = Fixture::new(false).await;
    let before = f.revision();
    let fake = uuid::Uuid::new_v4().to_string();
    let (status,html)=request(&f.app,get("/native/chat/one")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(!html.contains(r#"href="/native/chat/one/utc""#));
    assert_eq!(request(&f.app,get("/native/chat/one/utc")).await.0, StatusCode::NOT_FOUND);
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/start",&[("start_id",&fake)],ORIGIN)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(request(&f.app,decide(&fake,"approve_utc_read")).await.0, StatusCode::NOT_FOUND);
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/cancel",&[("start_id",&fake)],ORIGIN)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(f.count(),0);
    assert_eq!(f.claims(),0);
    assert_eq!(f.revision(),before);
    let f = Fixture::new(true).await;
    let programmatic = HttpServerState::build_with_nero_home((*f.state.config).clone(),f.state.nero_home.clone()).await.unwrap();
    let programmatic=nero_server::router(programmatic);
    let (status,html)=request(&programmatic,get("/native/chat/one")).await;
    assert_eq!(status,StatusCode::OK);assert!(!html.contains(r#"href="/native/chat/one/utc""#));
    assert_eq!(request(&programmatic,get("/native/chat/one/utc")).await.0,StatusCode::NOT_FOUND);
    assert_eq!(f.count(),0);
}

#[tokio::test]
async fn exact_local_http_start_review_once_utc_result_and_no_history_or_forwarding() {
    let f = Fixture::new(true).await;
    let before = f.revision();
    let (status,html)=request(&f.app,get("/native/chat/one")).await;
    assert_eq!(status,StatusCode::OK);
    let marker=r#"href="/native/chat/one/utc" class="native-utc-link""#;
    assert!(html.contains(marker));
    assert!(!html.contains(r#"href="/native/chat/two/utc""#));
    assert!(html.contains("Leaves this view; unsent text is not saved."));
    assert!(html.contains("workspace-drawer agent-popover"));
    assert!(!html.contains(r#"name="start_id""#));
    let (status,html)=request(&f.app,get("/native/chat/one/utc")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains(r#"class="utc-pilot-page""#));
    assert!(html.contains("What is the current UTC date and time? Request the defined UTC time function exactly once."));
    assert!(!html.contains("PRIVATE_UTC_HISTORY")&&!html.contains("private-fixture-model-call"));
    assert!(!html.contains(r#"name="text""#)&&!html.contains(r#"name="review_id""#));
    assert_eq!(f.count(),0);assert_eq!(f.claims(),0);
    let id=token(&html,"start_id");
    assert_eq!(f.count(),0);
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/start",&[("start_id",&id)],None)).await.0,StatusCode::FORBIDDEN);
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/start",&[("start_id",&id)],Some("https://foreign.invalid"))).await.0,StatusCode::FORBIDDEN);
    assert_eq!(request(&f.app,post_form("/native/chat/two/utc/start",&[("start_id",&id)],ORIGIN)).await.0,StatusCode::CONFLICT);
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/start",&[("start_id",&id),("text","arbitrary prompt")],ORIGIN)).await.0,StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.count(),0);
    let (status,html) = request(&f.app,post_form("/native/chat/one/utc/start",&[("start_id",&id)],ORIGIN)).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("Approve UTC read"));
    assert!(!html.contains("PRIVATE_UTC_HISTORY"));
    assert!(!html.contains("private-fixture-model-call"));
    let review = token(&html,"review_id");
    let (status,html) = request(&f.app,get("/native/chat/one/utc")).await;
    assert_eq!(status,StatusCode::OK);
    assert_eq!(token(&html,"review_id"),review);
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/start",&[("start_id",&id)],ORIGIN)).await.0,StatusCode::CONFLICT);
    let wrong = uuid::Uuid::new_v4().to_string();
    assert_eq!(request(&f.app,decide(&wrong,"approve_utc_read")).await.0,StatusCode::CONFLICT);
    assert_eq!(request(&f.app,post_form("/native/chat/two/utc/decide",&[("review_id",&review),("decision","approve_utc_read")],ORIGIN)).await.0,StatusCode::CONFLICT);
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/decide",&[("review_id",&review),("decision","approve_utc_read")],None)).await.0,StatusCode::FORBIDDEN);
    assert_eq!(f.claims(),1);
    let lower = chrono::Utc::now();
    let (status,html) = request(&f.app,decide(&review,"approve_utc_read")).await;
    let upper = chrono::Utc::now();
    assert_eq!(status,StatusCode::OK);
    let stamp = html.split_once("id=\"utc-captured\" datetime=\"").unwrap().1.split('"').next().unwrap();
    let clock = chrono::DateTime::parse_from_rfc3339(stamp).unwrap().with_timezone(&chrono::Utc);
    assert!(clock>=lower && clock<=upper);
    assert!(html.contains("no result forwarded"));
    assert_eq!(request(&f.app,decide(&review,"approve_utc_read")).await.0,StatusCode::CONFLICT);
    assert_eq!(f.claims(),0);
    assert_eq!(f.revision(),before);
    assert_eq!(f.message_count(),1);
    assert_eq!(f.count(),1);
    let records = f.model.requests.lock().unwrap();
    assert!(!records[0].0);
    assert_eq!(records[0].1["messages"],json!([{"role":"user","content":"What is the current UTC date and time? Request the defined UTC time function exactly once."}]));
    assert_eq!(records[0].1["tools"].as_array().unwrap().len(),1);
    assert_eq!(records[0].1["tools"][0]["function"]["name"],"native_utc_time");
}

#[tokio::test]
async fn utc_link_keeps_native_preview_and_workspace_until_explicit_navigation() {
    let f=Fixture::new(true).await;
    let conn=rusqlite::Connection::open(f.state.nero_home.join("sessions.db")).unwrap();
    conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('one','assistant','PRIVATE_SAVED_PREVIEW','fixture')",[]).unwrap();
    let preview=conn.last_insert_rowid();drop(conn);
    let before=f.revision();
    let (status,html)=request(&f.app,get(&format!("/native/chat/one?tabs={preview}&active={preview}"))).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains(r#"href="/native/chat/one/utc""#));
    assert!(html.contains("artifact-dock")&&html.contains("workspace-drawer agent-popover"));
    assert!(html.contains("PRIVATE_SAVED_PREVIEW"));
    assert_eq!(f.count(),0);assert_eq!(f.claims(),0);
    let (status,html)=request(&f.app,get("/native/chat/one/utc")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(!html.contains("PRIVATE_SAVED_PREVIEW")&&!html.contains("PRIVATE_UTC_HISTORY"));
    assert_eq!(f.count(),0);assert_eq!(f.claims(),0);assert_eq!(f.revision(),before);
}

#[tokio::test]
async fn stale_opt_in_profile_hides_utc_entry_without_model_request() {
    let f=Fixture::new(true).await;
    let before=f.revision();
    let (_,html)=request(&f.app,get("/native/chat/one")).await;
    assert!(html.contains(r#"href="/native/chat/one/utc""#));
    // Owner-private fixture update, after listener context selection.
    let path=f.state.nero_home.join("config.yaml");
    let changed=std::fs::read_to_string(&path).unwrap()+"\n";
    nero_config::private_file::write_private_file(&path,changed.as_bytes()).unwrap();
    let (status,html)=request(&f.app,get("/native/chat/one")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(!html.contains(r#"href="/native/chat/one/utc""#));
    assert_eq!(f.count(),0);assert_eq!(f.claims(),0);assert_eq!(f.revision(),before);
}

#[tokio::test]
async fn deny_close_navigation_and_expiry_release_without_history() {
    let f = Fixture::new(true).await;
    let before = f.revision();
    let start = f.ticket("one").await;
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/cancel",&[("start_id",&start)],ORIGIN)).await.0,StatusCode::SEE_OTHER);
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/start",&[("start_id",&start)],ORIGIN)).await.0,StatusCode::CONFLICT);
    assert_eq!(f.count(),0);
    let (_,review) = f.pending().await;
    let (status,html) = request(&f.app,decide(&review,"deny")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("UTC read denied"));
    assert!(!html.contains("utc-captured"));
    assert_eq!(f.claims(),0);
    let (start,review) = f.pending().await;
    assert_eq!(request(&f.app,post_form("/native/chat/two/utc/cancel",&[("start_id",&start)],ORIGIN)).await.0,StatusCode::CONFLICT);
    assert_eq!(f.claims(),1);
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/cancel",&[("start_id",&start)],ORIGIN)).await.0,StatusCode::SEE_OTHER);
    assert_eq!(request(&f.app,decide(&review,"approve_utc_read")).await.0,StatusCode::CONFLICT);
    assert_eq!(f.claims(),0);
    let (_,review) = f.pending().await;
    assert_eq!(request(&f.app,get("/native/chat/missing")).await.0,StatusCode::NOT_FOUND);
    assert_eq!(f.claims(),1,"invalid navigation cannot remove another pending claim");
    assert_eq!(request(&f.app,get("/native/chat/two")).await.0,StatusCode::OK);
    assert_eq!(f.claims(),0);
    assert_eq!(request(&f.app,decide(&review,"approve_utc_read")).await.0,StatusCode::CONFLICT);
    let (_,review) = f.pending().await;
    // Synthetic expired durable claim; real monotonic pending timer is
    // separately exercised in the controller's focused unit tests.
    let conn = rusqlite::Connection::open(f.state.nero_home.join("sessions.db")).unwrap();
    conn.execute("UPDATE nero_native_turn_claims SET expires_at=0 WHERE session_id='one'",[]).unwrap();
    drop(conn);
    assert_eq!(request(&f.app,decide(&review,"approve_utc_read")).await.0,StatusCode::CONFLICT);
    assert_eq!(f.claims(),0);
    assert_eq!(f.revision(),before);
    assert_eq!(f.message_count(),1);
    assert_eq!(f.count(),4);
}

#[tokio::test]
async fn in_flight_http_cancel_abort_config_stale_and_host_shutdown_release() {
    for action in ["cancel","abort","shutdown"] {
        let f = Fixture::new(true).await;
        let before = f.revision();
        f.model.block.store(true,Ordering::SeqCst);
        let id = f.ticket("one").await;
        let app = f.app.clone();
        let send_id = id.clone();
        let pending = tokio::spawn(async move {
            request(&app,post_form("/native/chat/one/utc/start",&[("start_id",&send_id)],ORIGIN)).await
        });
        tokio::time::timeout(Duration::from_secs(3),f.model.started.notified()).await.unwrap();
        assert_eq!(f.claims(),1);
        let (status,html) = request(&f.app,get("/native/chat/one/utc")).await;
        assert_eq!(status,StatusCode::OK);
        assert!(html.contains("UTC request in progress"));
        assert_eq!(token(&html,"start_id"),id);
        match action {
            "cancel" => {
                assert_eq!(request(&f.app,post_form("/native/chat/one/utc/cancel",&[("start_id",&id)],ORIGIN)).await.0,StatusCode::SEE_OTHER);
                assert_eq!(tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().unwrap().0,StatusCode::CONFLICT);
            }
            "abort" => {
                pending.abort();
                assert!(pending.await.err().unwrap().is_cancelled());
            }
            _ => {
                f.state.shutdown_native_utc();
                assert_eq!(tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().unwrap().0,StatusCode::CONFLICT);
                assert_eq!(request(&f.app,get("/native/chat/one/utc")).await.0,StatusCode::CONFLICT);
            }
        }
        assert_eq!(f.claims(),0);
        assert_eq!(f.revision(),before);
        assert_eq!(f.message_count(),1);
        assert_eq!(f.count(),1);
    }
    let f = Fixture::new(true).await;
    let before = f.revision();
    let (_,review) = f.pending().await;
    nero_config::private_file::write_private_file(&f.state.nero_home.join("config.yaml"),b"synthetic changed profile").unwrap();
    assert_eq!(request(&f.app,decide(&review,"approve_utc_read")).await.0,StatusCode::CONFLICT);
    assert_eq!(f.claims(),0);
    assert_eq!(f.revision(),before);
    assert_eq!(f.count(),1);
}

const REPLY_PAGE:&str="/native/chat/one/utc/reply";
const REPLY_START:&str="/native/chat/one/utc/reply/start";
const REPLY_CAPTURE:&str="/native/chat/one/utc/reply/capture";
const REPLY_FORWARD:&str="/native/chat/one/utc/reply/forward";
const REPLY_CANCEL:&str="/native/chat/one/utc/reply/cancel";
fn capture_form(review:&str,decision:&str)->Request<Body>{
    post_form(REPLY_CAPTURE,&[("review_id",review),("decision",decision)],ORIGIN)
}
fn forward_form(id:&str,decision:&str)->Request<Body>{
    post_form(REPLY_FORWARD,&[("forward_id",id),("decision",decision)],ORIGIN)
}
impl Fixture{
    async fn reply_ticket(&self)->String{
        let(status,html)=request(&self.app,get(REPLY_PAGE)).await;
        assert_eq!(status,StatusCode::OK);
        token(&html,"start_id")
    }
    async fn reply_clock(&self)->(String,String){
        let id=self.reply_ticket().await;
        let(status,html)=request(&self.app,post_form(REPLY_START,&[("start_id",&id)],ORIGIN)).await;
        assert_eq!(status,StatusCode::OK);
        assert!(html.contains("Read UTC and retain for optional reply"));
        assert!(!html.contains("private-fixture-model-call"));
        (id,token(&html,"review_id"))
    }
    async fn reply_captured(&self)->(String,String,String){
        let(start,review)=self.reply_clock().await;
        let(status,html)=request(&self.app,capture_form(&review,"capture_for_optional_reply")).await;
        assert_eq!(status,StatusCode::OK);
        let stamp=html.split_once("id=\"utc-forward-timestamp\" datetime=\"").unwrap().1.split('"').next().unwrap().to_owned();
        (start,token(&html,"forward_id"),stamp)
    }
}

#[tokio::test]
async fn separate_reply_opt_in_link_and_routes_default_off_capture_only_unchanged(){
    for (enabled,reply) in [(false,false),(true,false),(false,true)]{
        let f=Fixture::new_modes(enabled,reply).await;
        let before=f.revision();
        let(status,html)=request(&f.app,get("/native/chat/one")).await;
        assert_eq!(status,StatusCode::OK);
        assert!(!html.contains(r#"href="/native/chat/one/utc/reply""#));
        assert_eq!(html.contains(r#"href="/native/chat/one/utc""#),enabled);
        assert_eq!(request(&f.app,get(REPLY_PAGE)).await.0,StatusCode::NOT_FOUND);
        let fake=uuid::Uuid::new_v4().to_string();
        assert_eq!(request(&f.app,post_form(REPLY_START,&[("start_id",&fake)],ORIGIN)).await.0,StatusCode::NOT_FOUND);
        assert_eq!(request(&f.app,capture_form(&fake,"capture_for_optional_reply")).await.0,StatusCode::NOT_FOUND);
        assert_eq!(request(&f.app,forward_form(&fake,"approve_forward")).await.0,StatusCode::NOT_FOUND);
        assert_eq!(request(&f.app,post_form(REPLY_CANCEL,&[("start_id",&fake)],ORIGIN)).await.0,StatusCode::NOT_FOUND);
        assert_eq!(f.count(),0);
        assert_eq!(f.claims(),0);
        assert_eq!(f.revision(),before);
    }
    let f=Fixture::new_modes(true,true).await;
    let(status,html)=request(&f.app,get("/native/chat/one")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains(r#"href="/native/chat/one/utc""#));
    assert!(html.contains(r#"href="/native/chat/one/utc/reply""#));
    let (_,review)=f.pending().await; // ordinary capture-only on same enabled profile
    let(status,html)=request(&f.app,decide(&review,"approve_utc_read")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("UTC time captured"));
    assert!(!html.contains("forward_id"));
    assert_eq!(f.count(),1);
    assert_eq!(f.claims(),0);
}

#[tokio::test]
async fn reply_route_two_exact_owner_approvals_same_local_provider_literal_reply_and_no_history(){
    let f=Fixture::new_modes(true,true).await;
    let before=f.revision();
    let id=f.reply_ticket().await;
    assert_eq!(f.count(),0);
    assert_eq!(request(&f.app,post_form(REPLY_START,&[("start_id",&id)],None)).await.0,StatusCode::FORBIDDEN);
    assert_eq!(request(&f.app,post_form("/native/chat/two/utc/reply/start",&[("start_id",&id)],ORIGIN)).await.0,StatusCode::CONFLICT);
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/start",&[("start_id",&id)],ORIGIN)).await.0,StatusCode::CONFLICT);
    let(status,html)=request(&f.app,post_form(REPLY_START,&[("start_id",&id)],ORIGIN)).await;
    assert_eq!(status,StatusCode::OK);
    let clock=token(&html,"review_id");
    assert_eq!(f.count(),1);
    assert_eq!(request(&f.app,decide(&clock,"approve_utc_read")).await.0,StatusCode::CONFLICT);
    assert_eq!(request(&f.app,post_form(REPLY_CAPTURE,&[("review_id",&clock),("decision","capture_for_optional_reply")],None)).await.0,StatusCode::FORBIDDEN);
    let lower=chrono::Utc::now();
    let(status,html)=request(&f.app,capture_form(&clock,"capture_for_optional_reply")).await;
    let upper=chrono::Utc::now();
    assert_eq!(status,StatusCode::OK);
    let stamp=html.split_once("id=\"utc-forward-timestamp\" datetime=\"").unwrap().1.split('"').next().unwrap().to_owned();
    let parsed=chrono::DateTime::parse_from_rfc3339(&stamp).unwrap().with_timezone(&chrono::Utc);
    assert!(parsed>=lower&&parsed<=upper);
    assert!(html.contains("id=\"utc-forward-destination\""));
    assert!(html.contains("fixture:utc"));
    assert!(!html.contains("private-fixture-model-call"));
    let forward_id=token(&html,"forward_id");
    assert_ne!(forward_id,clock);
    assert_eq!(f.count(),1);
    let(status,html)=request(&f.app,get(REPLY_PAGE)).await;
    assert_eq!(status,StatusCode::OK);
    assert_eq!(token(&html,"forward_id"),forward_id);
    assert_eq!(request(&f.app,forward_form(&clock,"approve_forward")).await.0,StatusCode::CONFLICT);
    assert_eq!(request(&f.app,post_form("/native/chat/two/utc/reply/forward",&[("forward_id",&forward_id),("decision","approve_forward")],ORIGIN)).await.0,StatusCode::CONFLICT);
    assert_eq!(request(&f.app,post_form(REPLY_FORWARD,&[("forward_id",&forward_id),("decision","approve_forward")],Some("https://foreign.invalid"))).await.0,StatusCode::FORBIDDEN);
    assert_eq!(request(&f.app,post_form(REPLY_FORWARD,&[("forward_id",&forward_id),("decision","approve_forward"),("text","arbitrary")],ORIGIN)).await.0,StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.count(),1);
    assert_eq!(f.claims(),1);
    let(status,html)=request(&f.app,forward_form(&forward_id,"approve_forward")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("Synthetic &lt;script&gt;fixture&lt;/script&gt; [link](https://example.invalid)"));
    assert!(!html.contains("<script>fixture</script>"));
    assert!(!html.contains("href=\"https://example.invalid\""));
    assert!(html.contains("id=\"utc-reply-text\""));
    assert_eq!(request(&f.app,forward_form(&forward_id,"approve_forward")).await.0,StatusCode::CONFLICT);
    assert_eq!(f.count(),2);
    assert_eq!(f.claims(),0);
    assert_eq!(f.revision(),before);
    assert_eq!(f.message_count(),1);
    let records=f.model.requests.lock().unwrap();
    assert!(!records[0].0&&!records[1].0);
    let body=&records[1].1;
    assert_eq!(body["messages"],json!([
        {"role":"user","content":"What is the current UTC date and time? Request the defined UTC time function exactly once."},
        {"role":"assistant","content":null,"tool_calls":[{"id":"private-fixture-model-call","type":"function","function":{"name":"native_utc_time","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"private-fixture-model-call","content":stamp}
    ]));
    assert!(!body.to_string().contains("PRIVATE_UTC_HISTORY"));
    for name in ["tools","functions","tool_choice","function_call"]{assert!(body.get(name).is_none());}
}

#[tokio::test]
async fn reply_mode_deny_exact_cancel_navigation_and_expiry_never_forward(){
    let f=Fixture::new_modes(true,true).await;
    let before=f.revision();
    let(_,clock)=f.reply_clock().await;
    assert_eq!(request(&f.app,capture_form(&clock,"deny")).await.0,StatusCode::OK);
    assert_eq!(f.count(),1);
    let(_,forward,_)=f.reply_captured().await;
    assert_eq!(request(&f.app,forward_form(&forward,"deny")).await.0,StatusCode::OK);
    assert_eq!(f.count(),2);
    let(start,forward,_)=f.reply_captured().await;
    // A capture-only cancellation cannot consume the separate reply token.
    assert_eq!(request(&f.app,post_form("/native/chat/one/utc/cancel",&[("start_id",&start)],ORIGIN)).await.0,StatusCode::CONFLICT);
    assert_eq!(request(&f.app,post_form(REPLY_CANCEL,&[("start_id",&start)],ORIGIN)).await.0,StatusCode::SEE_OTHER);
    assert_eq!(request(&f.app,forward_form(&forward,"approve_forward")).await.0,StatusCode::CONFLICT);
    assert_eq!(f.count(),3);
    let(_,forward,_)=f.reply_captured().await;
    // Switching to the capture-only page for the same session invalidates
    // the optional reply rather than allowing continuation from old view.
    assert_eq!(request(&f.app,get("/native/chat/one/utc")).await.0,StatusCode::OK);
    assert_eq!(f.claims(),0);
    assert_eq!(request(&f.app,forward_form(&forward,"approve_forward")).await.0,StatusCode::CONFLICT);
    assert_eq!(f.count(),4);
    let(_,forward,_)=f.reply_captured().await;
    assert_eq!(request(&f.app,get("/native/chat/two")).await.0,StatusCode::OK);
    assert_eq!(f.claims(),0);
    assert_eq!(request(&f.app,forward_form(&forward,"approve_forward")).await.0,StatusCode::CONFLICT);
    assert_eq!(f.count(),5);
    let(_,forward,_)=f.reply_captured().await;
    let conn=rusqlite::Connection::open(f.state.nero_home.join("sessions.db")).unwrap();
    conn.execute("UPDATE nero_native_turn_claims SET expires_at=0 WHERE session_id='one'",[]).unwrap();
    drop(conn);
    assert_eq!(request(&f.app,forward_form(&forward,"approve_forward")).await.0,StatusCode::CONFLICT);
    assert_eq!(f.claims(),0);
    assert_eq!(f.count(),6);
    assert_eq!(f.revision(),before);
}

#[tokio::test]
async fn reply_forward_in_flight_cancel_abort_shutdown_and_stale_never_save(){
    for action in ["cancel","abort","shutdown","stale"]{
        let f=Fixture::new_modes(true,true).await;
        let before=f.revision();
        let(start,forward,_)=f.reply_captured().await;
        f.model.block.store(true,Ordering::SeqCst);
        let app=f.app.clone();
        let pending=tokio::spawn(async move{request(&app,forward_form(&forward,"approve_forward")).await});
        tokio::time::timeout(Duration::from_secs(3),f.model.reply_started.notified()).await.unwrap();
        assert_eq!(f.count(),2);
        assert_eq!(f.claims(),1);
        let(status,html)=request(&f.app,get(REPLY_PAGE)).await;
        assert_eq!(status,StatusCode::OK);
        assert!(html.contains("Local UTC reply request in progress"));
        assert_eq!(token(&html,"start_id"),start);
        match action{
            "cancel"=>{
                assert_eq!(request(&f.app,post_form(REPLY_CANCEL,&[("start_id",&start)],ORIGIN)).await.0,StatusCode::SEE_OTHER);
                let(status,html)=tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().unwrap();
                assert_eq!(status,StatusCode::CONFLICT);
                assert!(html.contains("may have reached"));
            }
            "abort"=>{pending.abort();assert!(pending.await.err().unwrap().is_cancelled());}
            "shutdown"=>{
                f.state.shutdown_native_utc();
                assert_eq!(tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().unwrap().0,StatusCode::CONFLICT);
            }
            _=>{
                nero_config::private_file::write_private_file(&f.state.nero_home.join("config.yaml"),b"synthetic changed after approval").unwrap();
                f.model.release.notify_one();
                let(status,html)=tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().unwrap();
                assert_eq!(status,StatusCode::CONFLICT);
                assert!(html.contains("may have reached"));
            }
        }
        assert_eq!(f.claims(),0);
        assert_eq!(f.revision(),before);
        assert_eq!(f.message_count(),1);
        assert_eq!(f.count(),2);
    }
}

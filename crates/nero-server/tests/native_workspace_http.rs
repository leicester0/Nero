use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{header, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use nero_core::Message;
use nero_server::HttpServerState;
use std::net::SocketAddr;
use tempfile::TempDir;
use tower::ServiceExt;

async fn fixture() -> (TempDir, Router, HttpServerState, i64, i64, i64) {
    let home = tempfile::tempdir().unwrap();
    let state = HttpServerState::build_with_nero_home(
        nero_config::GatewayConfig::default(),
        home.path().to_path_buf(),
    )
    .await
    .unwrap();
    for (id, platform, title, msgs) in [
        (
            "native-one",
            "http",
            "Visible <one>",
            vec![
                Message::user("hello"),
                Message::assistant("<script>safe</script>"),
                Message::assistant("Second saved response"),
            ],
        ),
        (
            "native-two",
            "http",
            "Second",
            vec![Message::assistant("Other session private")],
        ),
        (
            "foreign-cli",
            "cli",
            "Not a native conversation",
            vec![Message::assistant("Non-HTTP secret")],
        ),
    ] {
        state
            .session_persistence
            .persist_session(id, &msgs, None, Some(platform), Some(title), None)
            .unwrap();
    }
    let conn = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
    // Insert actual tool/system records; they must never reach native UI.
    conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('native-one','tool','TOOL_PAYLOAD_PRIVATE','fixture')",[]).unwrap();
    conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('native-one','system','SYSTEM_PRIVATE','fixture')",[]).unwrap();
    let ids: Vec<i64> = {
        let mut stmt=conn.prepare("SELECT id FROM messages WHERE session_id='native-one' AND role='assistant' ORDER BY id").unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let foreign: i64 = conn
        .query_row(
            "SELECT id FROM messages WHERE session_id='native-two' AND role='assistant'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let app = nero_server::router(state.clone());
    (home, app, state, ids[0], ids[1], foreign)
}

fn get(path: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header(header::HOST, "127.0.0.1:8080")
        .extension(ConnectInfo(
            "127.0.0.1:54321".parse::<SocketAddr>().unwrap(),
        ))
        .body(Body::empty())
        .unwrap()
}

async fn body(app: &Router, req: Request<Body>) -> (StatusCode, String) {
    let r = app.clone().oneshot(req).await.unwrap();
    let status = r.status();
    let raw = r.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(raw.to_vec()).unwrap())
}

#[tokio::test]
async fn native_http_tabs_search_and_guard() {
    let (_home, app, _state, first, second, other) = fixture().await;
    let (status, html) = body(&app, get("/native/chat/native-one")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!html.contains(r#"<aside class="artifact-dock""#));
    assert!(html.contains(r#"workspace-drawer agent-popover"#));
    assert!(html.contains("Visible &lt;one&gt;"));
    assert!(html.contains("&lt;script&gt;safe&lt;/script&gt;"));
    assert!(!html.contains("<script>"));
    for denied in [
        "TOOL_PAYLOAD_PRIVATE",
        "SYSTEM_PRIVATE",
        "Non-HTTP secret",
        "Other session private",
    ] {
        assert!(!html.contains(denied), "{denied}");
    }
    let path = format!("/native/chat/native-one?tabs={first},{other},{second}&active={other}");
    let (status, html) = body(&app, get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains(r#"<aside class="artifact-dock""#));
    assert!(html.contains("artifact-tab-pill is-active"));
    assert!(html.contains("Second saved response"));
    assert!(!html.contains("Other session private"));
    assert!(!html.contains("Workspace preview"));
    assert!(html.contains(&format!("tabs={first}&amp;active={first}")));
    let (_, html) = body(
        &app,
        get(&format!(
            "/native/chat/native-one?tabs={other}&active={other}"
        )),
    )
    .await;
    assert!(!html.contains(r#"<aside class="artifact-dock""#));
    assert_eq!(
        body(&app, get("/native/chat/foreign-cli")).await.0,
        StatusCode::NOT_FOUND
    );
    let (_, html) = body(&app, get("/native/search?q=Visible")).await;
    assert!(html.contains("Visible &lt;one&gt;"));
    assert!(!html.contains("Not a native conversation"));
    let mut bad = get("/native");
    bad.headers_mut()
        .insert(header::HOST, "evil.example".parse().unwrap());
    assert_eq!(body(&app, bad).await.0, StatusCode::FORBIDDEN);
    let mut bad = get("/native");
    bad.headers_mut()
        .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
    assert_eq!(body(&app, bad).await.0, StatusCode::FORBIDDEN);
    let bad = Request::builder()
        .uri("/native")
        .header(header::HOST, "127.0.0.1:8080")
        .extension(ConnectInfo(
            "192.0.2.20:12345".parse::<SocketAddr>().unwrap(),
        ))
        .body(Body::empty())
        .unwrap();
    assert_eq!(body(&app, bad).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn native_http_compact_header_width_controls_and_pinned_preview_add_preserve_scope(){
    let (_home,app,_state,first,second,foreign)=fixture().await;
    let path=format!("/native/chat/native-one?tabs={first},{foreign},{second}&active={second}");
    let r=app.clone().oneshot(get(&path)).await.unwrap();
    assert_eq!(r.status(),StatusCode::OK);
    assert_eq!(r.headers()[header::CACHE_CONTROL],"no-store");
    let csp=r.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert_eq!(csp,"default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'");
    let html=String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    let body_html=html.split_once("</style></head>").unwrap().1;
    let head=body_html.split_once(r#"<header class="workspace-header""#).unwrap().1.split_once("</header>").unwrap().0;
    assert!(head.contains("Visible &lt;one&gt;")&&head.contains("Toggle sidebar")&&head.contains("Search chats")&&head.contains("New chat"));
    let sidebar=body_html.split_once(r#"<aside class="sidebar">"#).unwrap().1.split_once("</aside>").unwrap().0;
    assert!(sidebar.contains("Sidebar width")&&sidebar.contains("Preview width")&&!head.contains("Sidebar width"));
    assert!(head.contains(r#"href="/native/chat/native-one" aria-label="Close preview dock""#));
    assert_eq!(body_html.matches(r#"class="chat-header""#).count(),1);
    let scroll=body_html.split_once(r#"<div class="artifact-tab-scroll""#).unwrap().1.split_once(r#"<details class="artifact-add">"#).unwrap().0;
    assert!(scroll.ends_with("</div></div>")&&scroll.contains("tabindex=\"0\""));
    assert_eq!(scroll.matches(r#"class="artifact-tab-pill"#).count(),2);
    assert_eq!(scroll.matches(r#"class="artifact-close""#).count(),2);
    assert!(!scroll.contains(&format!("active={foreign}"))&&!body_html.contains("Other session private"));
    assert!(scroll.contains(&format!("tabs={first}&amp;active={first}")));
    assert!(scroll.contains(&format!("tabs={first},{second}&amp;active={first}")));
    assert!(!body_html.contains("<script")&&!body_html.contains("onclick="));
    let (_,closed)=body(&app,get(&format!("/native/chat/native-one?tabs={first}&active={first}"))).await;
    let closed=closed.split_once("</style></head>").unwrap().1;
    assert_eq!(closed.matches(r#"class="artifact-tab-pill"#).count(),1);
    let (_,no_preview)=body(&app,get("/native/chat/native-one")).await;
    let no_preview=no_preview.split_once("</style></head>").unwrap().1;
    assert!(!no_preview.contains(r#"name="preview-width""#)&&!no_preview.contains(r#"class="artifact-dock""#));
    assert!(no_preview.contains("Toggle agent Activity, Files and Customize"));
    assert!(no_preview.contains(&format!(r#"href="/native/chat/native-one?tabs={second}&amp;active={second}" aria-label="Open latest saved answer preview""#)));
    let (status,opened)=body(&app,get(&format!("/native/chat/native-one?tabs={second}&active={second}"))).await;
    assert_eq!(status,StatusCode::OK);
    assert!(opened.contains(r#"class="artifact-dock""#)&&opened.contains("Close preview dock")&&!opened.contains("Other session private"));
}

#[tokio::test]
async fn explicit_new_session_creation_and_no_get_side_effects() {
    let (_home, app, state, _, _, _) = fixture().await;
    let count = || {
        rusqlite::Connection::open(state.nero_home.join("sessions.db"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let before = count();
    assert_eq!(body(&app, get("/native/chat/new")).await.0, StatusCode::OK);
    assert_eq!(count(), before);
    fn post(origin: Option<&str>) -> Request<Body> {
        let mut b = Request::builder()
            .uri("/native/chat/new")
            .method("POST")
            .header(header::HOST, "127.0.0.1:8080")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .extension(ConnectInfo(
                "127.0.0.1:54321".parse::<SocketAddr>().unwrap(),
            ));
        if let Some(origin) = origin {
            b = b.header(header::ORIGIN, origin);
        }
        b.body(Body::from("title=Created+from+Nero")).unwrap()
    }
    assert_eq!(body(&app, post(None)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        body(&app, post(Some("http://wrong.local"))).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(count(), before);
    let r = app
        .clone()
        .oneshot(post(Some("http://127.0.0.1:8080")))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    assert!(r.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .contains("frame-ancestors 'none'"));
    let path = r.headers()[header::LOCATION].to_str().unwrap().to_string();
    assert_eq!(count(), before + 1);
    let (status, html) = body(&app, get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Created from Nero"));
    assert!(html.contains("Read-only restoration mode"));
}

// Real synthetic HTTP model endpoint; no provider credentials or real network
// beyond an ephemeral, explicitly configured loopback listener.
#[cfg(unix)]
mod native_send {
    use super::*;
    use axum::{extract::State, http::HeaderMap, response::IntoResponse, routing::post, Json};
    use nero_agent::session_scope::{
        delete_http_session, rename_http_session, snapshot_http_session,
    };
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct Model {
        requests: Arc<Mutex<Vec<(Option<String>, Value)>>>,
        started: Arc<Notify>,
        release: Arc<Notify>,
        partial: Arc<Notify>,
        // 0 success, 1 fail, 2 blocked success, 3 malicious tool call;
        // 4+ synthetic SSE protocol fixtures
        mode: Arc<AtomicUsize>,
    }
    impl Model {
        fn count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
    }

    async fn model_endpoint(
        State(model): State<Model>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> axum::response::Response {
        // The real AgentLoop can prepend owner-reviewed advisory context.
        // A continuation is the exact returned tool result, not a fixed
        // message count (ordinary has 4, a selected skill has 5).
        let agent_followup=body.get("messages").and_then(Value::as_array).and_then(|m|m.last())
            .is_some_and(|m|m["role"]=="tool"&&m["tool_call_id"]=="agent-call");
        let utc_proposal=body["tools"][0]["function"]["name"]=="native_utc_time";
        model.requests.lock().unwrap().push((
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            body.clone(),
        ));
        let mode = model.mode.load(Ordering::SeqCst);
        model.started.notify_one();
        if mode == 1 {
            return (StatusCode::BAD_GATEWAY, "SYNTHETIC_PROVIDER_PRIVATE_ERROR").into_response();
        }
        if mode == 2 {
            model.release.notified().await;
        }
        if matches!(mode,15|16)&&utc_proposal{
            if mode==15{model.release.notified().await;}
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"utc-call","type":"function","function":{"name":"native_utc_time","arguments":"{}"}}]}}]})).into_response();
        }
        if mode==17{
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Advisory: unconditional access needs owner review. Tests not run."}}]})).into_response();
        }
        if matches!(mode,14|15|16){
            if agent_followup{
                return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"One ready project."}}]})).into_response();
            }
            return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"agent-call","type":"function","function":{"name":"project_summary","arguments":"{}"}}]}}]})).into_response();
        }
        if matches!(mode,18|19|20|21){
            assert_eq!(body["tools"].as_array().map(Vec::len),Some(if mode==18{2}else{3}));
            assert!(!headers.contains_key(header::AUTHORIZATION));
            let messages=body["messages"].as_array().unwrap();
            let calls=messages.iter().filter(|m|m["role"]=="tool").collect::<Vec<_>>();
            if messages.iter().any(|m|m["role"]=="user"&&m["content"].as_str().is_some_and(|s|s.starts_with("Composite memory selection ")) ){
                let q=messages[4]["content"].as_str().expect("exact composite question");
                let (target,selected,other)=if q.ends_with("memory"){("memory",MEMORY_NOTES,USER_NOTES)}else{assert!(q.ends_with("user"));("user",USER_NOTES,MEMORY_NOTES)};
                assert_eq!(messages[1]["content"],"visible question");
                assert_eq!(messages[2]["content"],"visible previous answer");
                let notes=messages[3]["content"].as_str().unwrap();
                assert_eq!(messages[3]["role"],"user");
                assert!(notes.starts_with(&format!("Owner-reviewed persistent profile memory: {target}"))&&notes.contains(selected));
                assert!(!body.to_string().contains(other)&&!body.to_string().contains("PRIVATE_OTHER_PROFILE_MEMORY"));
            }

            assert!(!body.to_string().contains("UNSELECTED_SCOPED_PRIVATE"));
            assert!(!body.to_string().contains("SYNTHETIC_SYSTEM_PRIVATE"));
            assert!(!body.to_string().contains("SYNTHETIC_TOOL_PRIVATE"));
            let emit=|id:&str,name:&str,args:Value|Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]})).into_response();
            match calls.len(){
                0=>{assert!(!body.to_string().contains("SCOPED_WEB_SKILL_BODY"));return emit("web-skill","skill_view",json!({"name":"review/advisory"}));},
                1=>{
                    assert_eq!(calls[0]["tool_call_id"],"web-skill");
                    let result:Value=serde_json::from_str(calls[0]["content"].as_str().unwrap()).unwrap();
                    assert_eq!(result["content"],SCOPED_WEB_SKILL);
                    assert!(!body.to_string().contains("SCOPED_WEB_SOURCE_BODY"));
                    return emit("web-file","read_file",json!({"path":"fixture.rs"}));
                },
                2=>{
                    assert_eq!(calls[1]["tool_call_id"],"web-file");
                    let result:Value=serde_json::from_str(calls[1]["content"].as_str().unwrap()).unwrap();
                    assert_eq!(result["content"],SCOPED_WEB_SOURCE);
                    if mode!=18{return emit("web-memory","memory",json!({"action":"add","target":"memory","content":WEB_WRITE_ENTRY}));}
                    return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Scoped review: verify owner guard; tests not run."}}]})).into_response();
                },
                3 if mode!=18=>{
                    assert_eq!(calls[2]["tool_call_id"],"web-memory");
                    let result:Value=serde_json::from_str(calls[2]["content"].as_str().unwrap()).unwrap();
                    assert_eq!(result,json!({"status":"saved","target":"memory"}));
                    assert!(!body.to_string().contains(MEMORY_NOTES)&&!body.to_string().contains(USER_NOTES));
                    if mode==20{return StatusCode::BAD_GATEWAY.into_response();}
                    if mode==21{model.release.notified().await;}
                    return Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Scoped review and note addition finished."}}]})).into_response();
                },
                _=>panic!("unexpected scoped call count"),
            }
        }
        if mode >= 4 {
            return sse_fixture(model, mode);
        }
        if mode == 3 {
            return Json(json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":"Untrusted","tool_calls":[{"function":{"name":"terminal","arguments":"{\"command\":\"touch unwanted\"}"}}]}}]})).into_response();
        }
        Json(json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"Synthetic <safe> answer"}}]})).into_response()
    }

    const SSE_START: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Kōrero \"},\"finish_reason\":null}]}\r\n\r\n";
    const SSE_STOP: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"<safe>\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    fn sse_fixture(model: Model, mode: usize) -> axum::response::Response {
        use axum::body::Bytes;
        use futures::StreamExt;
        use std::convert::Infallible;
        let mime = if mode == 11 { "application/json" } else { "text/event-stream; charset=utf-8" };
        let body = if mode == 9 {
            let release = model.release.clone();
            let partial = model.partial.clone();
            Body::from_stream(futures::stream::once(async move {
                partial.notify_one();
                Ok::<_, Infallible>(Bytes::from_static(SSE_START.as_bytes()))
            }).chain(futures::stream::once(async move {
                release.notified().await;
                Ok::<_, Infallible>(Bytes::from_static(SSE_STOP.as_bytes()))
            })))
        } else {
            let payload = match mode {
                4 | 11 => format!("{SSE_START}{SSE_STOP}"),
                5 => format!("{SSE_START}data: invalid JSON\n\n{SSE_STOP}"),
                6 => format!("{SSE_START}data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"function\":{{\"name\":\"terminal\"}}}}]}},\"finish_reason\":null}}]}}\n\n{SSE_STOP}"),
                7 => format!("{SSE_START}data: [DONE]\n\n"),
                8 => format!("{SSE_START}data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n", "x".repeat(33*1024)),
                10 => format!("{SSE_START}{SSE_STOP}data: unexpected\n\n"),
                12 => format!("{SSE_START}{}", SSE_STOP.split("data: [DONE]").next().unwrap()),
                13 => format!("{SSE_START}{}{}", ": heartbeat\n".repeat(25*1024), SSE_STOP),
                _ => unreachable!(),
            };
            // Chunk boundaries deliberately split multi-byte UTF-8 and SSE
            // line framing. TCP may coalesce; the parser unit test separately
            // feeds exact byte boundaries.
            let chunks: Vec<_> = payload.as_bytes().chunks(if mode == 4 { 1 } else { 4096 })
                .map(|chunk| Ok::<_, Infallible>(Bytes::copy_from_slice(chunk))).collect();
            Body::from_stream(futures::stream::iter(chunks))
        };
        axum::response::Response::builder().header(header::CONTENT_TYPE, mime)
            .body(body).unwrap()
    }

    struct Fixture {
        _home: TempDir,
        app: Router,
        state: HttpServerState,
        model: Model,
        _endpoint: tokio::task::JoinHandle<()>,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self._endpoint.abort();
        }
    }

    async fn setup() -> Fixture {
        setup_with_options(false, false).await
    }
    async fn setup_with_profile_files(profile_files: bool) -> Fixture {
        setup_with_options(profile_files, false).await
    }
    async fn setup_with_options(profile_files: bool, stream: bool) -> Fixture {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let model = Model {
            requests: Arc::new(Mutex::new(vec![])),
            started: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
            partial: Arc::new(Notify::new()),
            mode: Arc::new(AtomicUsize::new(0)),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let endpoint = Router::new()
            .route("/v1/chat/completions", post(model_endpoint))
            .with_state(model.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, endpoint).await.unwrap();
        });
        let mut config = nero_config::GatewayConfig::default();
        config.model = Some("custom:local-fixture".into());
        config.streaming.enabled = stream;
        config.llm_providers.insert(
            "custom".into(),
            nero_config::LlmProviderConfig {
                api_key: Some("synthetic-not-a-secret".into()),
                base_url: Some(format!("http://{addr}/v1")),
                ..Default::default()
            },
        );
        if profile_files {
            nero_config::private_file::write_private_file(&home.path().join("config.yaml"),serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
            for name in [".env", "cli-config.yaml", "gateway.json"] {
                nero_config::private_file::write_private_file(&home.path().join(name), b"synthetic fixture, no real credential").unwrap();
            }
        }
        let state = HttpServerState::build_with_nero_home(config, home.path().to_path_buf())
            .await
            .unwrap();
        for (id, platform, title) in [
            ("native-one", "http", "First"),
            ("native-two", "http", "Second"),
            ("foreign-cli", "cli", "Foreign"),
        ] {
            state
                .session_persistence
                .persist_session(
                    id,
                    &[
                        Message::user("visible question"),
                        Message::assistant("visible previous answer"),
                    ],
                    None,
                    Some(platform),
                    Some(title),
                    None,
                )
                .unwrap();
        }
        let conn = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
        for (role, content) in [
            ("tool", "SYNTHETIC_TOOL_PRIVATE"),
            ("system", "SYNTHETIC_SYSTEM_PRIVATE"),
        ] {
            conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('native-one',?1,?2,'fixture')",rusqlite::params![role,content]).unwrap();
        }
        let app = nero_server::router(state.clone());
        Fixture {
            _home: home,
            app,
            state,
            model,
            _endpoint: task,
        }
    }

    #[tokio::test]
    async fn conversation_first_native_page_retains_safe_send_and_details_without_nav_clutter(){
        let f=setup().await;
        let (status,html)=body(&f.app,get("/native/chat/native-one")).await;
        assert_eq!(status,StatusCode::OK);
        let nav=html.split_once("<nav aria-label=\"Workspace navigation\">").unwrap().1.split_once("</nav>").unwrap().0;
        let quick=html.split_once(r#"<nav class="sidebar-quick-actions" aria-label="Quick conversation actions">"#).unwrap().1.split_once("</nav>").unwrap().0;
        assert!(quick.contains("New chat")&&quick.contains("Search chats")&&nav.contains("Settings")&&nav.contains("Chats"));
        assert_eq!(nav.matches(r#"href="/native/settings""#).count(),1);
        assert!(nav.contains(r#"class="profile-card" href="/native""#)&&!nav.contains("New bot"));
        for unavailable in ["Projects","Plugins","Tickets","Schedules","Monitoring","Configuration","Operations"]{assert!(!nav.contains(unavailable),"{unavailable} should not clutter available navigation");}
        assert_eq!(nav.matches("aria-current=\"page\"").count(),1);
        assert!(html.contains("class=\"chat-header\"")&&!html.contains("<p class=\"muted\">Latest 50 visible messages</p>"));
        assert!(html.contains("aria-label=\"Rename conversation\""));
        assert!(html.contains("Text-only mode")&&html.contains("custom:local-fixture"));
        assert!(html.contains("Shares this message and up to 50 recent messages."));
        assert!(html.contains("aria-describedby=\"native-destination native-sharing\""));
        assert!(html.contains("<details class=\"composer-details\">")&&html.contains("48 KiB prior context"));
        assert!(html.contains("Tools, files, browser, memory and system prompts are not connected"));
        assert!(html.contains("width:min(100%,720px)"));
        assert!(!html.contains("synthetic-not-a-secret"));
        assert!(html.contains("/native/chat/native-one/send"));
        assert!(html.contains("workspace-drawer agent-popover"));
        assert!(f.model.requests.lock().unwrap().is_empty());
    }

    async fn ticket(f: &Fixture, id: &str) -> String {
        let (status, html) = body(&f.app, get(&format!("/native/chat/{id}"))).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("Text-only mode"));
        assert!(html.contains("custom:local-fixture"));
        assert!(!html.contains("synthetic-not-a-secret"));
        let marker=format!("/native/chat/{id}/send\"><input type=\"hidden\" name=\"ticket\" value=\"");
        assert_eq!(html.matches(&marker).count(),1);
        let token = html.split_once(&marker).unwrap().1.split('"').next().unwrap();
        let rename_marker="/rename\"><input type=\"hidden\" name=\"rename_ticket\" value=\"";
        let rename_token=html.split_once(rename_marker).unwrap().1.split('"').next().unwrap();
        assert!(uuid::Uuid::parse_str(rename_token).is_ok());
        assert_ne!(token,rename_token);
        assert!(uuid::Uuid::parse_str(token).is_ok());
        token.into()
    }

    fn post_text(id: &str, token: &str, origin: Option<&str>, text: &str) -> Request<Body> {
        let encoded = reqwest::Url::parse_with_params(
            "http://localhost/",
            [("ticket", token), ("text", text)],
        )
        .unwrap();
        let mut req = Request::builder()
            .uri(format!("/native/chat/{id}/send"))
            .method("POST")
            .header(header::HOST, "127.0.0.1:8080")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .extension(ConnectInfo(
                "127.0.0.1:54321".parse::<SocketAddr>().unwrap(),
            ));
        if let Some(origin) = origin {
            req = req.header(header::ORIGIN, origin);
        }
        req.body(Body::from(encoded.query().unwrap().to_owned()))
            .unwrap()
    }
    const ORIGIN: Option<&str> = Some("http://127.0.0.1:8080");

    fn rows(f: &Fixture, id: &str) -> Vec<(i64, String, Option<String>, String)> {
        snapshot_http_session(&f.state.nero_home, id)
            .unwrap()
            .messages
            .into_iter()
            .map(|m| (m.id, m.role, m.content, m.created_at))
            .collect()
    }

    #[tokio::test]
    async fn explicit_text_only_send_persists_exactly_two_rows_and_refuses_replay() {
        let f = setup().await;
        let before = rows(&f, "native-one");
        let (status,html)=body(&f.app,get("/native/chat/native-one")).await;
        assert_eq!(status,StatusCode::OK);
        assert!(html.contains("Single model response · shown only after complete"));
        assert!(!html.contains("Streamed model response")&&!html.contains("synthetic-not-a-secret"));
        let token = ticket(&f, "native-one").await;
        assert_eq!(f.model.count(), 0, "GET must never call the model");
        assert_eq!(
            body(
                &f.app,
                post_text("native-one", &token, None, "same origin only")
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            body(
                &f.app,
                post_text(
                    "native-one",
                    &token,
                    Some("https://wrong.example"),
                    "same origin only"
                )
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            body(
                &f.app,
                post_text("native-two", &token, ORIGIN, "foreign session")
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        assert_eq!(f.model.count(), 0);
        let response = f
            .app
            .clone()
            .oneshot(post_text("native-one", &token, ORIGIN, "Hello <Nero>"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers()[header::LOCATION],
            "/native/chat/native-one"
        );
        assert_eq!(f.model.count(), 1);
        let req = f.model.requests.lock().unwrap()[0].clone();
        assert_eq!(req.0.as_deref(), Some("Bearer synthetic-not-a-secret"));
        assert_eq!(req.1["model"], "local-fixture");
        assert_eq!(req.1["stream"], false);
        assert!(
            req.1.get("tools").is_none()
                && req.1.get("functions").is_none()
                && req.1.get("tool_choice").is_none()
        );
        assert_eq!(
            req.1["messages"],
            json!([
                {"role":"user","content":"visible question"},
                {"role":"assistant","content":"visible previous answer"},
                {"role":"user","content":"Hello <Nero>"},
            ])
        );
        let after = rows(&f, "native-one");
        assert_eq!(&after[..before.len()], &before);
        assert_eq!(after.len(), before.len() + 2);
        assert_eq!(
            (&after[before.len()].1, after[before.len()].2.as_deref()),
            (&"user".to_owned(), Some("Hello <Nero>"))
        );
        assert_eq!(
            (
                &after[before.len() + 1].1,
                after[before.len() + 1].2.as_deref()
            ),
            (&"assistant".to_owned(), Some("Synthetic <safe> answer"))
        );
        let (_, html) = body(&f.app, get("/native/chat/native-one")).await;
        assert!(html.contains("Synthetic &lt;safe&gt; answer"));
        assert!(!html.contains("SYNTHETIC_TOOL_PRIVATE"));
        assert_eq!(
            body(&f.app, post_text("native-one", &token, ORIGIN, "duplicate"))
                .await
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(f.model.count(), 1);
        assert_eq!(rows(&f, "native-one"), after);
    }

    #[tokio::test]
    async fn configured_streaming_text_commits_only_complete_sse_and_refuses_invalid_responses() {
        let f = setup_with_options(false, true).await;
        let before = rows(&f, "native-one");
        let (status,html)=body(&f.app,get("/native/chat/native-one")).await;
        assert_eq!(status,StatusCode::OK);
        assert!(html.contains("Streamed model response · shown only after complete (no live token display)"));
        assert!(!html.contains("Single model response")&&!html.contains("synthetic-not-a-secret"));
        assert_eq!(f.model.count(),0);
        for mode in [5, 6, 7, 8, 10, 11, 12, 13] {
            f.model.mode.store(mode, Ordering::SeqCst);
            let token = ticket(&f, "native-one").await;
            let (status, html) = body(&f.app, post_text("native-one", &token, ORIGIN, "fixture")).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY, "mode {mode}");
            assert!(html.contains("No messages were saved"));
            assert!(!html.contains("Kōrero"));
            assert_eq!(rows(&f, "native-one"), before);
        }
        f.model.mode.store(4, Ordering::SeqCst);
        let token = ticket(&f, "native-one").await;
        let (status, _) = body(&f.app, post_text("native-one", &token, ORIGIN, "complete fixture")).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let after = rows(&f, "native-one");
        assert_eq!(&after[..before.len()], &before);
        assert_eq!(after.len(), before.len() + 2);
        assert_eq!(after.last().unwrap().2.as_deref(), Some("Kōrero <safe>"));
        let requests = f.model.requests.lock().unwrap();
        assert_eq!(requests.len(), 9);
        for (_, request) in requests.iter() {
            assert_eq!(request["stream"], true);
            for name in ["tools", "functions", "tool_choice", "function_call"] {
                assert!(request.get(name).is_none());
            }
        }
    }

    #[tokio::test]
    async fn streaming_cancel_and_stale_session_never_persist_partial_text() {
        let f = setup_with_options(false, true).await;
        f.model.mode.store(9, Ordering::SeqCst);
        let before = rows(&f, "native-one");
        let token = ticket(&f, "native-one").await;
        let app = f.app.clone();
        let pending = tokio::spawn(async move {
            body(&app, post_text("native-one", &token, ORIGIN, "cancel fixture")).await
        });
        tokio::time::timeout(Duration::from_secs(5), f.model.partial.notified()).await.unwrap();
        assert_eq!(rows(&f, "native-one"), before);
        pending.abort();
        assert!(pending.await.unwrap_err().is_cancelled());
        f.model.release.notify_waiters();
        assert_eq!(rows(&f, "native-one"), before);

        // Fresh ticket after dropping the first HTTP future and its claim.
        f.model.mode.store(4, Ordering::SeqCst);
        let token = ticket(&f, "native-one").await;
        assert_eq!(body(&f.app, post_text("native-one", &token, ORIGIN, "retry fixture")).await.0, StatusCode::SEE_OTHER);
        assert_eq!(rows(&f, "native-one").len(), before.len() + 2);
        assert_eq!(f.model.count(), 2);

        let f = setup_with_options(false, true).await;
        let before = rows(&f, "native-one");
        f.model.mode.store(9, Ordering::SeqCst);
        let token = ticket(&f, "native-one").await;
        let app = f.app.clone();
        let pending = tokio::spawn(async move {
            body(&app, post_text("native-one", &token, ORIGIN, "stale fixture")).await
        });
        tokio::time::timeout(Duration::from_secs(5), f.model.partial.notified()).await.unwrap();
        assert_eq!(rows(&f, "native-one"), before);
        // Normal owner-facing rename is correctly denied while the exact
        // session claim is held. Simulate an out-of-band fixture-only writer
        // to exercise the final stale snapshot CAS without weakening rename.
        assert!(matches!(
            rename_http_session(&f.state.nero_home, "native-one", "Blocked during SSE"),
            Err(nero_agent::session_scope::ScopeError::Conflict)
        ));
        let conn = rusqlite::Connection::open(f.state.nero_home.join("sessions.db")).unwrap();
        assert_eq!(conn.execute(
            "UPDATE sessions SET title=?1 WHERE id=?2 AND platform='http'",
            rusqlite::params!["Synthetic external revision", "native-one"]
        ).unwrap(), 1);
        drop(conn);
        f.model.release.notify_one();
        let (status, _) = tokio::time::timeout(Duration::from_secs(5), pending).await.unwrap().unwrap();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(rows(&f, "native-one"), before);
        f.model.mode.store(4, Ordering::SeqCst);
        let token = ticket(&f, "native-one").await;
        assert_eq!(body(&f.app, post_text("native-one", &token, ORIGIN, "retry fixture")).await.0, StatusCode::SEE_OTHER);
        assert_eq!(rows(&f, "native-one").len(), before.len() + 2);
        assert_eq!(f.model.count(), 2);

        let f = setup_with_options(false, true).await;
        let before = rows(&f, "native-one");
        f.model.mode.store(9, Ordering::SeqCst);
        let token = ticket(&f, "native-one").await;
        let app = f.app.clone();
        let pending = tokio::spawn(async move {
            body(&app, post_text("native-one", &token, ORIGIN, "profile fixture")).await
        });
        tokio::time::timeout(Duration::from_secs(5), f.model.partial.notified()).await.unwrap();
        nero_config::private_file::write_private_file(&f.state.nero_home.join("config.yaml"), b"synthetic changed profile").unwrap();
        f.model.release.notify_one();
        let (status, _) = tokio::time::timeout(Duration::from_secs(5), pending).await.unwrap().unwrap();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(rows(&f, "native-one"), before);
        assert!(!body(&f.app, get("/native/chat/native-one")).await.1.contains("/native/chat/native-one/send"));
        assert_eq!(f.model.count(), 1);
    }

    fn post_model(path:&str,origin:Option<&str>,fields:&[(&str,&str)])->Request<Body>{
        let encoded=reqwest::Url::parse_with_params("http://localhost/",fields).unwrap();
        let mut builder=Request::builder().uri(path).method("POST")
            .header(header::HOST,"127.0.0.1:8080")
            .header(header::CONTENT_TYPE,"application/x-www-form-urlencoded")
            .extension(ConnectInfo("127.0.0.1:54321".parse::<SocketAddr>().unwrap()));
        if let Some(origin)=origin{builder=builder.header(header::ORIGIN,origin);}
        builder.body(Body::from(encoded.query().unwrap_or("").to_owned())).unwrap()
    }
    fn model_token(html:&str,field:&str)->String{
        let marker=format!("name=\"{field}\" value=\"");
        assert_eq!(html.matches(&marker).count(),1);
        let token=html.split_once(&marker).unwrap().1.split('"').next().unwrap();
        assert!(uuid::Uuid::parse_str(token).is_ok());token.into()
    }
    async fn listener_fixture()->Fixture {
        let mut f=setup().await;
        let loaded=(*f.state.config).clone();
        nero_config::private_file::write_private_file(&f.state.nero_home.join("config.yaml"),serde_yaml::to_string(&loaded).unwrap().as_bytes()).unwrap();
        let state=HttpServerState::build_for_listener(loaded).await.unwrap();
        f.app=nero_server::router(state.clone());f.state=state;
        f
    }
    fn provider_intent(html:&str)->String{
        let marker="name=\"provider_intent\" value=\"";
        let mut ids=html.split(marker).skip(1).map(|tail|tail.split('"').next().unwrap());
        let id=ids.next().expect("actual provider settings form missing");
        assert!(uuid::Uuid::parse_str(id).is_ok()&&ids.all(|other|other==id));
        id.into()
    }
    async fn provider_management_review(f:&Fixture,fields:&[(&str,&str)])->(StatusCode,String){
        let(status,page)=body(&f.app,get("/native/settings/providers")).await;
        assert_eq!(status,StatusCode::OK);
        let id=provider_intent(&page);let mut form=vec![("provider_intent",id.as_str())];form.extend_from_slice(fields);
        body(&f.app,post_model("/native/settings/providers/review",ORIGIN,&form)).await
    }
    async fn provider_management_save(f:&mut Fixture,fields:&[(&str,&str)]){
        let(status,review)=provider_management_review(f,fields).await;assert_eq!(status,StatusCode::OK,"{review}");
        assert!(review.contains("Review exact provider change")&&!review.contains("synthetic-not-a-secret"));
        let token=model_token(&review,"provider_save_token");
        let(status,saved)=body(&f.app,post_model("/native/settings/providers/save",ORIGIN,&[("provider_save_token",&token)])).await;
        assert_eq!(status,StatusCode::OK,"{saved}");assert!(saved.contains("Provider settings saved"));
        assert_eq!(body(&f.app,post_model("/native/settings/providers/save",ORIGIN,&[("provider_save_token",&token)])).await.0,StatusCode::CONFLICT);
        let(_,blocked)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(!blocked.contains("/native/chat/native-one/send")&&!blocked.contains("/agent/default-send"));
        let config=serde_yaml::from_slice(&std::fs::read(f.state.nero_home.join("config.yaml")).unwrap()).unwrap();
        let state=HttpServerState::build_for_listener(config).await.unwrap();f.app=nero_server::router(state.clone());f.state=state;
    }
    async fn provider_management_select(f:&mut Fixture,id:&str,model:&str){
        let(status,review)=provider_management_review(f,&[("provider_action","select_model"),("provider_id",id),("model",model)]).await;
        assert_eq!(status,StatusCode::OK,"{review}");assert!(review.contains("Review exact configured model change"));
        let token=model_token(&review,"model_save_token");
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await.0,StatusCode::OK);
        let config=serde_yaml::from_slice(&std::fs::read(f.state.nero_home.join("config.yaml")).unwrap()).unwrap();
        let state=HttpServerState::build_for_listener(config).await.unwrap();f.app=nero_server::router(state.clone());f.state=state;
    }
    #[tokio::test]
    async fn managed_provider_settings_actual_two_endpoints_models_review_chatonly_and_agent(){
        let mut f=listener_fixture().await;let other=listener_fixture().await;
        const A:&str="nero-managed-local-alpha";const B:&str="nero-managed-local-beta";
        let port_a=reqwest::Url::parse(f.state.config.llm_providers["custom"].base_url.as_deref().unwrap()).unwrap().port().unwrap().to_string();
        let port_b=reqwest::Url::parse(other.state.config.llm_providers["custom"].base_url.as_deref().unwrap()).unwrap().port().unwrap().to_string();
        let path=f.state.nero_home.join("config.yaml");let initial=std::fs::read(&path).unwrap();
        let(_,page)=body(&f.app,get("/native/settings/providers")).await;assert!(page.contains("Add provider")&&!page.contains("synthetic-not-a-secret"));
        assert!(page.contains(r#"<section class="card model-setup-card provider-add"><details><summary>"#));
        assert!(page.contains("No managed local providers")&&!page.contains(r#"name="provider_save_token""#));
        let id=provider_intent(&page);let form=[("provider_intent",id.as_str()),("provider_action","add_provider"),("provider_id","alpha"),("port",port_a.as_str()),("model","fixture-model")];
        assert_eq!(body(&f.app,post_model("/native/settings/providers/review",Some("http://wrong.local"),&form)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&other.app,post_model("/native/settings/providers/review",ORIGIN,&form)).await.0,StatusCode::CONFLICT);
        let mut bad=form.to_vec();bad.push(("api_key","synthetic-not-a-real-key"));
        assert!(body(&f.app,post_model("/native/settings/providers/review",ORIGIN,&bad)).await.0.is_client_error());
        let(status,review)=body(&f.app,post_model("/native/settings/providers/review",ORIGIN,&form)).await;
        assert_eq!(status,StatusCode::OK);assert_eq!(std::fs::read(&path).unwrap(),initial);
        let stale=model_token(&review,"provider_save_token");
        nero_config::private_file::write_private_file(&path,&initial).unwrap();
        assert_eq!(body(&f.app,post_model("/native/settings/providers/save",ORIGIN,&[("provider_save_token",&stale)])).await.0,StatusCode::CONFLICT);
        assert_eq!(f.model.count(),0);assert_eq!(other.model.count(),0);
        let config=serde_yaml::from_slice(&initial).unwrap();let state=HttpServerState::build_for_listener(config).await.unwrap();
        f.app=nero_server::router(state.clone());f.state=state;
        provider_management_save(&mut f,&[("provider_action","add_provider"),("provider_id","alpha"),("port",&port_a),("model","fixture-model")]).await;
        provider_management_save(&mut f,&[("provider_action","add_model"),("provider_id",A),("model","alternate-fixture")]).await;
        provider_management_save(&mut f,&[("provider_action","add_provider"),("provider_id","beta"),("port",&port_b),("model","fixture-model")]).await;
        assert_eq!(f.state.config.model.as_deref(),Some("custom:local-fixture"));
        assert_eq!(f.model.count(),0);assert_eq!(other.model.count(),0);
        let before_cards=std::fs::read(&path).unwrap();
        let(status,cards)=body(&f.app,get("/native/settings/providers")).await;
        assert_eq!(status,StatusCode::OK);
        let markup=cards.split_once("</style></head>").unwrap().1;
        assert_eq!(markup.matches(r#"class="card model-setup-card provider-card""#).count(),2);
        assert_eq!(markup.matches(r#"class="provider-model-row""#).count(),3);
        assert_eq!(markup.matches(r#"class="provider-actions provider-add-model""#).count(),2);
        assert_eq!(markup.matches(r#"class="provider-actions provider-provider-actions""#).count(),2);
        assert!(markup.contains("Actions for model alternate-fixture")&&markup.contains("Configured, not tested"));
        assert!(!markup.contains("<script")&&!markup.contains("name=\"api_key\"")&&!markup.contains("target=\"_blank\""));
        let _=provider_intent(&cards); // all real action forms retain one exact scope
        assert_eq!(f.model.count(),0);assert_eq!(other.model.count(),0);
        assert_eq!(std::fs::read(&path).unwrap(),before_cards);
        provider_management_select(&mut f,A,"fixture-model").await;
        let(status,selected_cards)=body(&f.app,get("/native/settings/providers")).await;
        assert_eq!(status,StatusCode::OK);
        let selected_markup=selected_cards.split_once("</style></head>").unwrap().1;
        let selected_card=selected_markup.split(r#"class="card model-setup-card provider-card""#).skip(1).map(|card|card.split_once("</section>").unwrap().0).find(|card|card.contains(A)).unwrap();
        assert!(selected_card.contains(A)&&selected_card.contains(r#"class="provider-selected">Selected"#));
        assert!(!selected_card.contains("Actions for model fixture-model")&&!selected_card.contains("Review remove provider")&&!selected_card.contains("Review edit provider"));
        assert!(selected_card.contains("Actions for model alternate-fixture")&&selected_card.contains("Review add model"));
        let(_,blocked)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(!blocked.contains("/native/chat/native-one/send")&&!blocked.contains("/agent/default-send"));
        // Exact explicit modern ChatOnly choice, then actual keyless native
        // Text to A, not implicit legacy or fake provider routing.
        select_default_web(&mut f,"chat_only").await;
        let(_,ready)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(ready.contains("/native/chat/native-one/send")&&!ready.contains("/agent/prepare"));
        assert!(ready.contains("nero-managed-local-alpha:alternate-fixture")&&ready.contains("nero-managed-local-beta:fixture-model"));
        let text=model_token(&ready,"ticket");
        assert_eq!(body(&f.app,post_text("native-one",&text,ORIGIN,"actual managed local text")).await.0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),1);assert_eq!(other.model.count(),0);
        {let calls=f.model.requests.lock().unwrap();assert_eq!(calls[0].1["model"],"fixture-model");assert!(calls[0].0.is_none()&&calls[0].1.get("tools").is_none());}
        provider_management_select(&mut f,B,"fixture-model").await;
        let(_,blocked)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(!blocked.contains("/native/chat/native-one/send")&&!blocked.contains("/agent/default-send"));
        select_default_web(&mut f,"agent_default").await;
        other.model.mode.store(17,Ordering::SeqCst);
        let(_,ready)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(ready.contains("/agent/default-send")&&!ready.contains("/agent/prepare")&&!ready.contains("/native/chat/native-one/send"));
        let id=model_token(&ready,"default_ticket");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/default-send",ORIGIN,&[("default_ticket",&id),("text","actual managed local agent")])).await.0,StatusCode::SEE_OTHER);
        let deadline=std::time::Instant::now()+Duration::from_secs(7);
        loop{
            let(_,page)=body(&f.app,get("/native/chat/native-one")).await;
            if page.contains("Advisory: unconditional access needs owner review.")&&page.contains("/agent/default-send"){break;}
            assert!(std::time::Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(f.model.count(),1);assert_eq!(other.model.count(),1);
        {let calls=other.model.requests.lock().unwrap();assert_eq!(calls[0].1["model"],"fixture-model");assert!(calls[0].0.is_none()&&calls[0].1["tools"].is_array());}
        let(status,_)=provider_management_review(&f,&[("provider_action","remove_provider"),("provider_id",B)]).await;
        assert_eq!(status,StatusCode::CONFLICT); // active provider cannot delete
        provider_management_save(&mut f,&[("provider_action","remove_model"),("provider_id",A),("model","alternate-fixture")]).await;
        provider_management_save(&mut f,&[("provider_action","remove_provider"),("provider_id",A)]).await;
        assert!(!f.state.config.llm_providers.contains_key(A));
        let(_,page)=body(&f.app,get("/native/settings/providers")).await;
        assert!(!page.contains(A)&&page.contains(B));
        assert_eq!(f.model.count(),1);assert_eq!(other.model.count(),1);
    }

    #[tokio::test]
    async fn native_text_composer_actual_model_pill_preserves_reviewed_settings_and_send(){
        let f=listener_fixture().await;let query="/native/chat/native-one";
        let before=rows(&f,"native-one");let config_before=std::fs::read(f.state.nero_home.join("config.yaml")).unwrap();
        let(status,page)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
        let markup=page.split_once("</style></head>").unwrap().1;
        let actions=markup.split_once(r#"<div class="text-composer-actions">"#).unwrap().1.split_once("</div>").unwrap().0;
        assert!(actions.starts_with(r#"<button type="submit" aria-label="Send text message">"#)&&actions.contains(r#"<a class="composer-model-pill model-setup-link" href="/native/settings/model""#));
        assert!(actions.contains("Configured model: local-fixture.")&&actions.contains(">local-fixture</span>"));
        assert!(actions.contains(r#"<button type="submit" aria-label="Send text message">"#));
        assert!(!actions.contains("<select")&&!actions.contains("name=\"model\"")&&!markup.contains("synthetic-not-a-secret"));
        assert!(markup.contains("custom:local-fixture")&&markup.contains("unsent text is not saved")&&markup.contains("Shares this message and up to 50 recent messages."));
        // The actual pill href enters the existing reviewed setup GET only;
        // visiting it does not save a model, send text, or change session rows.
        let(status,settings)=body(&f.app,get("/native/settings/model")).await;assert_eq!(status,StatusCode::OK);
        assert!(!model_token(&settings,"model_intent").is_empty());
        assert_eq!(std::fs::read(f.state.nero_home.join("config.yaml")).unwrap(),config_before);
        assert_eq!(rows(&f,"native-one"),before);assert_eq!(f.model.count(),0);
        let token=ticket(&f,"native-one").await;
        assert_eq!(body(&f.app,post_text("native-one",&token,ORIGIN,"ordinary text with configured model")).await.0,StatusCode::SEE_OTHER);
        assert_eq!(rows(&f,"native-one").len(),before.len()+2);
        assert_eq!(f.model.count(),1);assert_eq!(f.model.requests.lock().unwrap()[0].1["model"],"local-fixture");
        // Actual reviewed Agent mode keeps its existing separate composer;
        // ordinary clickable pill never appears inside a tool/approval flow.
        let (agent_fixture,_project)=reviewed_agent_listener().await;
        let _ready=prepare_native_agent(&agent_fixture,query,&[]).await;
        let(_,agent)=body(&agent_fixture.app,get(query)).await;
        let markup=agent.split_once("</style></head>").unwrap().1;
        assert!(markup.contains("compact-agent-composer")&&!markup.contains("text-composer-actions")&&!markup.contains(r#"class="composer-model-pill""#));
        assert_eq!(agent_fixture.model.count(),0);
    }
    async fn review_model(f:&Fixture,model:&str,port:&str)->String{
        let(status,page)=body(&f.app,get("/native/settings/model")).await;
        assert_eq!(status,StatusCode::OK);
        let intent=model_token(&page,"model_intent");
        let (status,review)=body(&f.app,post_model("/native/settings/model/review",ORIGIN,
            &[("model_intent",&intent),("model_name",model),("port",port)])).await;
        assert_eq!(status,StatusCode::OK,"{review}");
        assert!(review.contains(model)&&review.contains("Review exact change")&&review.contains("restart"));
        model_token(&review,"model_save_token")
    }

    async fn reviewed_agent_listener()->(Fixture,tempfile::TempDir){
        let mut f=setup().await;
        let project=tempfile::tempdir().unwrap();
        let store=nero_config::project_registry::ProjectStore::open(&f.state.nero_home).unwrap();
        store.register_reviewed(store.review("agent-project","PRIVATE_AGENT_PROJECT",&project.path().canonicalize().unwrap()).unwrap()).unwrap();
        let mut loaded=(*f.state.config).clone();
        loaded.model=Some("custom:fixture-model".into());
        loaded.native_reviewed_agent=true;
        loaded.streaming.enabled=false;
        loaded.llm_providers.get_mut("custom").unwrap().api_key=None;
        nero_config::private_file::write_private_file(&f.state.nero_home.join("config.yaml"),serde_yaml::to_string(&loaded).unwrap().as_bytes()).unwrap();
        f.model.mode.store(14,Ordering::SeqCst);
        let state=HttpServerState::build_for_listener(loaded).await.unwrap();
        f.app=nero_server::router(state.clone());f.state=state;
        (f,project)
    }
    #[tokio::test]
    async fn actual_v5_settings_categories_navigation_keeps_exact_original_reviews(){
        let(f,_project)=reviewed_agent_listener().await;
        let config=f.state.nero_home.join("config.yaml");let raw=std::fs::read(&config).unwrap();
        let before=rows(&f,"native-one");
        fn nav(page:&str)->&str{
            page.split_once(r#"<nav class="settings-category-nav" aria-label="Settings categories">"#).unwrap().1.split_once("</nav>").unwrap().0
        }
        let(status,general)=body(&f.app,get("/native/settings?section=general")).await;
        assert_eq!(status,StatusCode::OK);let n=nav(&general);
        assert_eq!(n.matches("<a ").count(),8);assert_eq!(n.matches("aria-current=\"page\"").count(),1);
        assert!(n.contains(r#"href="/native/settings?section=general" aria-label="General" title="General" aria-current="page""#));
        assert!(!general.contains("/native/settings/skills/load")&&!general.contains("Enabled policy entries"));
        assert!(general.contains(r#"aria-label="Back to conversations""#)&&general.contains("Schedule store configured (not execution health)"));
        let(status,models)=body(&f.app,get("/native/settings/model?section=models")).await;
        assert_eq!(status,StatusCode::OK);assert!(nav(&models).contains(r#"href="/native/settings/providers" aria-label="Models &amp; Providers" title="Models &amp; Providers" aria-current="page""#));
        assert!(models.contains("name=\"model_intent\"")&&!models.contains("name=\"conversation_intent\"")&&!models.contains("name=\"history_intent\""));
        let old=model_token(&models,"model_intent");
        let(status,agents)=body(&f.app,get("/native/settings/model?section=agents")).await;
        assert_eq!(status,StatusCode::OK);assert!(nav(&agents).contains(r#"href="/native/settings/model?section=agents" aria-label="Agents" title="Agents" aria-current="page""#));
        assert!(agents.contains("name=\"conversation_intent\"")&&!agents.contains("name=\"model_intent\"")&&!agents.contains("name=\"history_intent\""));
        assert_eq!(body(&f.app,post_model("/native/settings/model/review",ORIGIN,&[("model_intent",&old),("model_name","fixture-model"),("port","9")])).await.0,StatusCode::CONFLICT);
        let intent=model_token(&agents,"conversation_intent");
        let(status,review)=body(&f.app,post_model("/native/settings/model/conversation-review",ORIGIN,&[("conversation_intent",&intent),("conversation_choice","agent_default")])).await;
        assert_eq!(status,StatusCode::OK);assert!(review.contains("Review exact conversation default")&&review.contains("fixture-model"));
        assert!(nav(&review).contains(r#"href="/native/settings/model?section=agents" aria-label="Agents" title="Agents" aria-current="page""#));
        let save=model_token(&review,"model_save_token");
        // Category navigation is a real GET and retires the prior save token.
        let(status,memory)=body(&f.app,get("/native/settings?section=memory")).await;
        assert_eq!(status,StatusCode::OK);assert!(nav(&memory).contains(r#"href="/native/settings?section=memory" aria-label="Memory &amp; Skills" title="Memory &amp; Skills" aria-current="page""#));
        assert!(memory.contains("/native/settings/skills/load")&&memory.contains("/native/settings/model?section=memory"));
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&save)])).await.0,StatusCode::CONFLICT);
        let(status,context)=body(&f.app,get("/native/settings/model?section=memory")).await;
        assert_eq!(status,StatusCode::OK);assert!(context.contains("Conversation history")&&!context.contains("name=\"model_intent\"")&&!context.contains("name=\"conversation_intent\""));
        assert!(nav(&context).contains(r#"href="/native/settings?section=memory" aria-label="Memory &amp; Skills" title="Memory &amp; Skills" aria-current="page""#));
        let(status,providers)=body(&f.app,get("/native/settings/providers")).await;
        assert_eq!(status,StatusCode::OK);assert!(providers.contains("Add provider")&&providers.contains("name=\"provider_intent\""));
        assert_eq!(nav(&providers).matches("aria-current=\"page\"").count(),1);
        for section in ["permissions","connections","workspaces","usage"]{
            let(status,page)=body(&f.app,get(&format!("/native/settings?section={section}"))).await;
            assert_eq!(status,StatusCode::OK);assert_eq!(nav(&page).matches("aria-current=\"page\"").count(),1);
            let content=page.split_once(r#"<div class="settings-content-body">"#).unwrap().1;
            assert!(!content.contains("<form")&&!content.contains("api_key")&&!content.contains("PRIVATE_AGENT_PROJECT"));
        }
        assert!(body(&f.app,get("/native/settings?section=unsupported")).await.0.is_client_error());
        assert!(body(&f.app,get("/native/settings/model?section=permissions")).await.0.is_client_error());
        assert_eq!(std::fs::read(config).unwrap(),raw);assert_eq!(rows(&f,"native-one"),before);assert_eq!(f.model.count(),0);
    }
    async fn select_default_web(f:&mut Fixture,choice:&str){
        let(status,settings)=body(&f.app,get("/native/settings/model")).await;assert_eq!(status,StatusCode::OK);
        let intent=model_token(&settings,"conversation_intent");
        let fields=[("conversation_intent",intent.as_str()),("conversation_choice",choice)];
        let path="/native/settings/model/conversation-review";
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        let(status,review)=body(&f.app,post_model(path,ORIGIN,&fields)).await;assert_eq!(status,StatusCode::OK,"{review}");
        assert!(review.contains("Review exact conversation default")&&review.contains("fixture-model")&&review.contains("Restart"));
        let token=model_token(&review,"model_save_token");
        let(status,saved)=body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await;assert_eq!(status,StatusCode::OK,"{saved}");
        assert!(saved.contains("Conversation default saved")&&saved.contains("Restart"));
        let(_,blocked)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(!blocked.contains("/native/chat/native-one/agent/default-send")&&!blocked.contains("/native/chat/native-one/send")&&blocked.contains("Restart the local Nero server"));
        let config=serde_yaml::from_slice(&std::fs::read(f.state.nero_home.join("config.yaml")).unwrap()).unwrap();
        let state=HttpServerState::build_for_listener(config).await.unwrap();f.app=nero_server::router(state.clone());f.state=state;
    }
    async fn configured_model_picker_fixture()->(Fixture,tempfile::TempDir){
        let(mut f,project)=history_preference_listener().await;
        let path=f.state.nero_home.join("config.yaml");
        let mut config:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let endpoint=f.state.config.llm_providers["custom"].base_url.as_deref().unwrap();
        let mut alternate=nero_config::LlmProviderConfig::default();
        alternate.base_url=Some(endpoint.into());alternate.model=Some("alternate-fixture".into());
        config["llm_providers"]["alternate"]=serde_yaml::to_value(alternate).unwrap();
        let mut keyed=nero_config::LlmProviderConfig::default();
        keyed.base_url=Some(endpoint.into());keyed.model=Some("keyed-hidden-model".into());keyed.api_key=Some("synthetic-private-picker-key".into());
        config["llm_providers"]["keyed"]=serde_yaml::to_value(keyed).unwrap();
        config["fixture_unknown"]=serde_yaml::from_str("nested: [1, {retained: true}]").unwrap();
        nero_config::private_file::write_private_file(&path,serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
        let loaded=serde_yaml::from_value(config).unwrap();
        let state=HttpServerState::build_for_listener(loaded).await.unwrap();f.app=nero_server::router(state.clone());f.state=state;
        select_default_web(&mut f,"agent_default").await;
        assert_eq!(nero_config::local_model_setup::history_mode_status(&f.state.nero_home),Some(true));
        (f,project)
    }
    fn picker_token(page:&str)->String{
        let action=page.split_once(r#"name="draft_action" value=""#).unwrap().1.split('"').next().unwrap();
        let id=action.split_once('/').unwrap().0;assert!(uuid::Uuid::parse_str(id).is_ok());id.to_owned()
    }
    #[tokio::test]
    async fn configured_model_picker_actual_review_save_restart_preserves_profile_and_draft_boundary(){
        let(f,_project)=configured_model_picker_fixture().await;
        let config_path=f.state.nero_home.join("config.yaml");
        let before_raw=std::fs::read(&config_path).unwrap();let before:serde_yaml::Value=serde_yaml::from_slice(&before_raw).unwrap();
        let rows_before=rows(&f,"native-one");let query="/native/chat/native-one";
        let(status,page)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
        let markup=page.split_once("</style></head>").unwrap().1;
        assert!(markup.contains(r#"<details class="composer-model-menu">"#)&&markup.contains("Configured local models")&&markup.contains("aria-current=\"true\""));
        assert!(markup.contains(">fixture-model</span>")&&markup.contains("alternate:alternate-fixture")&&!markup.contains("keyed-hidden-model")&&!markup.contains("synthetic-private-picker-key"));
        let form=markup.split_once(r#"<form class="chat-composer text-composer""#).unwrap().1.split_once("</form>").unwrap().0;
        assert!(!form.contains("target=")&&!form.contains("formtarget=")&&form.contains("name=\"text\"")&&form.contains("default_ticket"));
        assert!(!markup.contains(r#"target="_blank""#)&&!markup.contains("formtarget="));
        assert!(form.contains(r#"formaction="/native/chat/native-one/model-picker/navigate" formmethod="post" formnovalidate name="draft_action""#));
        assert!(form.contains("/route/alternate:alternate-fixture")&&!form.contains("/route/custom:fixture-model"));
        assert!(form.contains("/model\" aria-describedby=\"native-model-draft-warning\">Review another local model")&&form.contains("/providers\" aria-describedby=\"native-model-draft-warning\">Manage providers"));
        assert!(form.find("aria-label=\"Send message\"").unwrap()<form.find("name=\"draft_action\"").unwrap());
        assert!(markup.contains("keeps unsent text locally for up to 30 minutes")&&markup.contains("copy it before saving or restarting")&&markup.contains("/agent/default-send")&&!markup.contains("/agent/prepare"));
        let old=model_token(&page,"default_ticket");let picker=picker_token(&page);
        let path="/native/chat/native-one/model-picker/review";
        let args=[("picker_ticket",picker.as_str()),("configured_route","alternate:alternate-fixture")];
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&args)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model("/native/chat/native-two/model-picker/review",ORIGIN,&args)).await.0,StatusCode::CONFLICT);
        let(status,review)=body(&f.app,post_model(path,ORIGIN,&args)).await;assert_eq!(status,StatusCode::OK,"{review}");
        assert!(review.contains("Review exact configured model change")&&review.contains("alternate:alternate-fixture")&&review.contains("clears the previous reviewed history preference")&&review.contains("separate review"));
        assert!(!review.contains("synthetic-private-picker-key")&&!review.contains(r#"target="_blank""#));
        assert!(review.contains(r#"href="/native/chat/native-one">Cancel and return to conversation"#)&&review.contains("original chat draft was not submitted or saved"));
        assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),rows_before);assert_eq!(std::fs::read(&config_path).unwrap(),before_raw);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&args)).await.0,StatusCode::CONFLICT);
        let token=model_token(&review,"model_save_token");
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",Some("http://wrong.local"),&[("model_save_token",&token)])).await.0,StatusCode::FORBIDDEN);
        let(status,saved)=body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await;assert_eq!(status,StatusCode::OK,"{saved}");assert!(saved.contains("Restart")&&saved.contains("No message has been sent"));
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await.0,StatusCode::CONFLICT);
        let after:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        let mut expected=before.clone();expected["model"]="alternate:alternate-fixture".into();
        expected.as_mapping_mut().unwrap().remove(&serde_yaml::Value::String("native_reviewed_history".into()));
        assert_eq!(after,expected);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/default-send",ORIGIN,&[("default_ticket",&old),("text","Never submitted old draft")])).await.0,StatusCode::CONFLICT);
        let state=HttpServerState::build_for_listener(serde_yaml::from_value(after).unwrap()).await.unwrap();
        let app=nero_server::router(state.clone());
        let(status,blocked)=body(&app,get(query)).await;assert_eq!(status,StatusCode::OK);
        assert!(blocked.contains("Conversation default needs review")&&!blocked.contains("/agent/default-send")&&!blocked.contains("/native/chat/native-one/send"));
        assert_eq!(state.config.model.as_deref(),Some("alternate:alternate-fixture"));
        assert_eq!(body(&app,post_model("/native/chat/native-one/agent/default-send",ORIGIN,&[("default_ticket",&old),("text","Old draft remains unsent")])).await.0,StatusCode::CONFLICT);
        assert_eq!(rows(&f,"native-one"),rows_before);assert_eq!(f.model.count(),0);
    }
    #[tokio::test]
    async fn configured_model_picker_same_window_cancel_retires_review_then_returns(){
        let(f,_project)=configured_model_picker_fixture().await;
        let config=f.state.nero_home.join("config.yaml");
        let raw=std::fs::read(&config).unwrap();let before=rows(&f,"native-one");
        let query="/native/chat/native-one";let path="/native/chat/native-one/model-picker/review";
        let(status,page)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
        let picker=picker_token(&page);
        let(status,review)=body(&f.app,post_model(path,ORIGIN,&[("picker_ticket",&picker),("configured_route","alternate:alternate-fixture")])).await;
        assert_eq!(status,StatusCode::OK);assert!(review.contains(r#"href="/native/chat/native-one">Cancel and return to conversation"#));
        let save=model_token(&review,"model_save_token");
        let(status,chat)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
        assert!(chat.contains("/agent/default-send")&&!chat.contains(r#"target="_blank""#));
        assert_ne!(picker_token(&chat),picker);
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&save)])).await.0,StatusCode::CONFLICT);
        assert_eq!(std::fs::read(&config).unwrap(),raw);assert_eq!(rows(&f,"native-one"),before);assert_eq!(f.model.count(),0);
    }
    #[tokio::test]
    async fn configured_model_picker_draft_same_window_exact_return_and_discard(){
        let(f,_project)=configured_model_picker_fixture().await;
        let config=f.state.nero_home.join("config.yaml");let raw=std::fs::read(&config).unwrap();
        let before=rows(&f,"native-one");let query="/native/chat/native-one";let path="/native/chat/native-one/model-picker/navigate";
        let draft="\nSYNTHETIC_DRAFT_こんにちは </textarea><script>local fixture</script>\nlast line";
        let escaped="\nSYNTHETIC_DRAFT_こんにちは &lt;/textarea&gt;&lt;script&gt;local fixture&lt;/script&gt;\nlast line";
        for action in ["route/alternate:alternate-fixture","model","providers"]{
            let(status,page)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
            let old=model_token(&page,"default_ticket");let picker=picker_token(&page);let choice=format!("{picker}/{action}");
            let args=[("default_ticket",old.as_str()),("draft_action",choice.as_str()),("text",draft)];
            assert_eq!(body(&f.app,post_model(path,Some("http://wrong.invalid"),&args)).await.0,StatusCode::FORBIDDEN);
            assert_eq!(body(&f.app,post_model("/native/chat/native-two/model-picker/navigate",ORIGIN,&args)).await.0,StatusCode::CONFLICT);
            assert!(body(&f.app,post_model(path,ORIGIN,&[("default_ticket",&old),("ticket",&old),("draft_action",&choice),("text",draft)])).await.0.is_client_error());
            let(status,review)=body(&f.app,post_model(path,ORIGIN,&args)).await;
            assert!(!review.contains("SYNTHETIC_DRAFT_"));
            let save=if action.starts_with("route/"){
                assert_eq!(status,StatusCode::OK);assert!(review.contains("Unsent text is held only in this Nero process"));
                Some(model_token(&review,"model_save_token"))
            }else{
                assert_eq!(status,StatusCode::SEE_OTHER);
                let route=if action=="model"{"/native/settings/model"}else{"/native/settings/providers"};
                let(status,settings)=body(&f.app,get(route)).await;assert_eq!(status,StatusCode::OK);assert!(!settings.contains("SYNTHETIC_DRAFT_"));None
            };
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&args)).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/default-send",ORIGIN,&[("default_ticket",&old),("text","Old draft token refused")])).await.0,StatusCode::CONFLICT);
            let(status,other)=body(&f.app,get("/native/chat/native-two")).await;assert_eq!(status,StatusCode::OK);assert!(!other.contains("SYNTHETIC_DRAFT_"));
            let(status,chat)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
            let value=chat.split_once(r#"placeholder="Message Nero">"#).unwrap().1.split_once("</textarea>").unwrap().0;
            assert_eq!(value,format!("\n{escaped}"));assert!(chat.contains("Restored unsent text")&&!chat.contains("<script>local fixture</script>"));
            assert_ne!(model_token(&chat,"default_ticket"),old);
            if let Some(token)=save{assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await.0,StatusCode::CONFLICT);}
            assert_eq!(rows(&f,"native-one"),before);assert_eq!(std::fs::read(&config).unwrap(),raw);assert_eq!(f.model.count(),0);
        }
        let(_,chat)=body(&f.app,get(query)).await;let discard=model_token(&chat,"draft_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-two/model-picker/discard-draft",ORIGIN,&[("draft_id",&discard)])).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/model-picker/discard-draft",ORIGIN,&[("draft_id",&discard)])).await.0,StatusCode::SEE_OTHER);
        let(_,chat)=body(&f.app,get(query)).await;assert!(!chat.contains("SYNTHETIC_DRAFT_")&&!chat.contains("Restored unsent text"));
        assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
    }
    #[tokio::test]
    async fn configured_model_picker_draft_stale_revision_and_replacement_never_reveal(){
        for change in 0..3{
            let(f,_project)=configured_model_picker_fixture().await;let query="/native/chat/native-one";
            let(_,page)=body(&f.app,get(query)).await;let old=model_token(&page,"default_ticket");let choice=format!("{}/model",picker_token(&page));
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/model-picker/navigate",ORIGIN,&[("default_ticket",&old),("draft_action",&choice),("text","SYNTHETIC_STALE_DRAFT")])).await.0,StatusCode::SEE_OTHER);
            if change==0{rename_http_session(&f.state.nero_home,"native-one","Changed scope").unwrap();}
            else if change==1{let path=f.state.nero_home.join("config.yaml");let raw=std::fs::read(&path).unwrap();nero_config::private_file::write_private_file(&path,&raw).unwrap();}
            else{delete_http_session(&f.state.nero_home,"native-one").unwrap();nero_agent::session_scope::create_http_session(&f.state.nero_home,"native-one","Replacement",None).unwrap();}
            let(status,chat)=body(&f.app,get(query)).await;
            assert!(status==StatusCode::OK||status==StatusCode::CONFLICT);assert!(!chat.contains("SYNTHETIC_STALE_DRAFT"));
            assert_eq!(f.model.count(),0);
        }
    }
    #[tokio::test]
    async fn configured_model_picker_draft_ordinary_ticket_retired_and_actual_send_clears(){
        let(mut f,_project)=configured_model_picker_fixture().await;
        select_default_web(&mut f,"chat_only").await;
        let query="/native/chat/native-one";let path="/native/chat/native-one/model-picker/navigate";
        let(_,page)=body(&f.app,get(query)).await;let old=model_token(&page,"ticket");
        let action=format!("{}/model",picker_token(&page));let before=rows(&f,"native-one");
        let args=[("ticket",old.as_str()),("draft_action",action.as_str()),("text","SYNTHETIC_ORDINARY_DRAFT")];
        assert!(body(&f.app,post_model("/native/chat/native-one/send",ORIGIN,&args)).await.0.is_client_error());
        // A malformed Send request never dispatches or consumes its ticket.
        assert_eq!(f.model.count(),0);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&args)).await.0,StatusCode::SEE_OTHER);
        assert_eq!(body(&f.app,post_text("native-one",&old,ORIGIN,"Old ordinary ticket refused")).await.0,StatusCode::CONFLICT);
        let(_,page)=body(&f.app,get(query)).await;assert!(page.contains("SYNTHETIC_ORDINARY_DRAFT"));
        let fresh=model_token(&page,"ticket");assert_ne!(fresh,old);
        assert_eq!(body(&f.app,post_text("native-one",&fresh,ORIGIN,"Actual explicitly sent replacement")).await.0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),1);assert_eq!(rows(&f,"native-one").len(),before.len()+2);
        let(_,page)=body(&f.app,get(query)).await;assert!(!page.contains("SYNTHETIC_ORDINARY_DRAFT")&&!page.contains("Restored unsent text"));
    }
    #[tokio::test]
    async fn configured_model_picker_stale_foreign_unlisted_and_changed_review_refuse(){
        for change in 0..6{
            let(f,_project)=configured_model_picker_fixture().await;
            let query="/native/chat/native-one";let path="/native/chat/native-one/model-picker/review";
            let(_,page)=body(&f.app,get(query)).await;let picker=picker_token(&page);
            let config_path=f.state.nero_home.join("config.yaml");let raw=std::fs::read(&config_path).unwrap();
            let fields=[("picker_ticket",picker.as_str()),("configured_route","alternate:alternate-fixture")];
            match change{
                0=>{let _=body(&f.app,get("/native/chat/native-two")).await;},
                1=>{nero_config::private_file::write_private_file(&config_path,&raw).unwrap();},
                2=>{
                    let(other,_project)=configured_model_picker_fixture().await;
                    let(_,other_page)=body(&other.app,get(query)).await;
                    assert_ne!(picker_token(&other_page),picker);
                    assert_eq!(body(&other.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
                    assert_eq!(other.model.count(),0);continue;
                },
                3=>{
                    let status=body(&f.app,post_model(path,ORIGIN,&[("picker_ticket",&picker),("configured_route","alternate:invented")])).await.0;
                    assert!(status.is_client_error());
                },
                _=>{
                    let(status,review)=body(&f.app,post_model(path,ORIGIN,&fields)).await;assert_eq!(status,StatusCode::OK);
                    let token=model_token(&review,"model_save_token");
                    if change==4{
                        rename_http_session(&f.state.nero_home,"native-one","Changed after configured review").unwrap();
                    }else{
                        // Even same bytes on a replacement private inode
                        // invalidate the issued exact configured review.
                        nero_config::private_file::write_private_file(&config_path,&raw).unwrap();
                    }
                    assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await.0,StatusCode::CONFLICT);
                },
            }
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            assert_eq!(f.model.count(),0);assert_eq!(std::fs::read(&config_path).unwrap(),raw);
        }
    }
    #[tokio::test]
    async fn agent_default_actual_http_reviewed_preference_single_question_and_no_legacy_fallback(){
        let(mut f,_project)=reviewed_agent_listener().await;f.model.mode.store(17,Ordering::SeqCst);
        let before=rows(&f,"native-one");let query="/native/chat/native-one";
        let(status,legacy)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
        assert!(legacy.contains("Text-only mode")&&legacy.contains("custom:fixture-model")&&legacy.contains("/native/chat/native-one/send")&&legacy.contains("/agent/prepare"));
        let old=model_token(&legacy,"ticket");assert!(uuid::Uuid::parse_str(&old).is_ok());
        select_default_web(&mut f,"agent_default").await;
        let(_,page)=body(&f.app,get(query)).await;
        let markup=page.split_once("</style></head>").unwrap().1;
        assert!(markup.contains("/native/chat/native-one/agent/default-send")&&markup.contains("This question only, no prior conversation history")&&markup.contains(">fixture-model</span>"));
        assert!(!markup.contains("/native/chat/native-one/send")&&!markup.contains("/agent/prepare")&&!markup.contains("name=\"context\""));
        let t=model_token(&page,"default_ticket");let(_,again)=body(&f.app,get(query)).await;assert_eq!(model_token(&again,"default_ticket"),t);
        assert_eq!(rows(&f,"native-one"),before);assert_eq!(f.model.count(),0);
        assert_eq!(body(&f.app,post_text("native-one",&old,ORIGIN,"old ordinary ticket")).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/prepare",ORIGIN,&[])).await.0,StatusCode::NOT_FOUND);
        let path="/native/chat/native-one/agent/default-send";let args=[("default_ticket",t.as_str()),("text","Default assistant question")];
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&args)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model("/native/chat/native-two/agent/default-send",ORIGIN,&args)).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&args)).await.0,StatusCode::SEE_OTHER);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&args)).await.0,StatusCode::CONFLICT);
        // Require the visible reply AND the joined worker's restored default
        // composer. The database commit can become visible before worker join.
        let deadline=std::time::Instant::now()+Duration::from_secs(7);
        let saved=loop{
            let(status,html)=body(&f.app,get(query)).await;
            assert_eq!(status,StatusCode::OK);
            let reply=html.contains("Advisory: unconditional access needs owner review.");
            let default_form=html.contains("/agent/default-send");
            if reply&&default_form{break html;}
            assert!(std::time::Instant::now()<deadline,"terminal question did not restore default composer: reply={reply}, default_form={default_form}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(saved.contains("Advisory: unconditional access needs owner review.")&&saved.contains("/agent/default-send")&&!saved.contains("/agent/prepare")&&!saved.contains("/agent/compose"));
        assert_ne!(model_token(&saved,"default_ticket"),t);assert_eq!(f.model.count(),1);
        let after=rows(&f,"native-one");assert_eq!(after.len(),before.len()+2);assert_eq!(&after[..before.len()],before.as_slice());
        let requests=f.model.requests.lock().unwrap();let messages=requests[0].1["messages"].as_array().unwrap();
        assert_eq!(messages.len(),2);assert_eq!(messages[1]["content"],"Default assistant question");assert!(requests[0].0.is_none());drop(requests);
        // Explicit switch to ChatOnly still goes through settings + restart.
        select_default_web(&mut f,"chat_only").await;
        let(_,chat)=body(&f.app,get(query)).await;assert!(chat.contains("/native/chat/native-one/send")&&!chat.contains("/agent/default-send")&&!chat.contains("/agent/prepare"));
        assert_eq!(f.model.count(),1);
    }
    #[tokio::test]
    async fn agent_default_http_stale_session_navigation_history_and_profile_refuse(){
        for change in 0..4{
            let(mut f,_project)=reviewed_agent_listener().await;select_default_web(&mut f,"agent_default").await;
            let query="/native/chat/native-one";let(_,page)=body(&f.app,get(query)).await;let t=model_token(&page,"default_ticket");
            match change{
                0=>{let _=body(&f.app,get("/native/chat/native-two")).await;},
                1=>{rename_http_session(&f.state.nero_home,"native-one","Changed title").unwrap();},
                2=>{let h=&f.state.nero_home;nero_config::local_model_setup::save(h,nero_config::local_model_setup::review_conversation_default(h,nero_config::config::ConversationChoice::ChatOnly).unwrap()).unwrap();},
                _=>{let h=&f.state.nero_home;nero_config::local_model_setup::save(h,nero_config::local_model_setup::review_history_mode(h,true).unwrap()).unwrap();},
            }
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/default-send",ORIGIN,&[("default_ticket",&t),("text","Refused stale question")])).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_text("native-one",&t,ORIGIN,"No ordinary fallback")).await.0,StatusCode::CONFLICT);assert_eq!(f.model.count(),0);
            if change==3{
                let config=serde_yaml::from_slice(&std::fs::read(f.state.nero_home.join("config.yaml")).unwrap()).unwrap();
                let state=HttpServerState::build_for_listener(config).await.unwrap();f.app=nero_server::router(state.clone());f.state=state;
                let(_,blocked)=body(&f.app,get(query)).await;
                assert!(blocked.contains("Send opens exact prior visible conversation history")&&blocked.contains("/agent/default-send")&&!blocked.contains("/native/chat/native-one/send"));
                assert_ne!(model_token(&blocked,"default_ticket"),t);
            }
        }
    }
    async fn wait_default_restored(f:&Fixture,path:&str,reply:&str)->String{
        let deadline=std::time::Instant::now()+Duration::from_secs(7);
        loop{
            let(status,html)=body(&f.app,get(path)).await;assert_eq!(status,StatusCode::OK);
            if html.contains(reply)&&html.contains("/agent/default-send"){return html;}
            assert!(std::time::Instant::now()<deadline,"Default composer did not restore after durable result");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    #[tokio::test]
    async fn agent_default_history_actual_http_two_main_sends_review_exact_history_once_each(){
        let(mut f,_project)=history_preference_listener().await;
        rusqlite::Connection::open(f.state.nero_home.join("sessions.db")).unwrap().execute(
            "INSERT INTO messages(session_id,role,content,created_at) VALUES ('native-two','user','SYNTHETIC_SIBLING_PRIVATE','fixture')",[]).unwrap();
        write_advisory_skill(&f,ADVISORY_SKILL);
        select_default_web(&mut f,"agent_default").await;
        let query="/native/chat/native-one";let send="/native/chat/native-one/agent/default-send";
        let decide="/native/chat/native-one/agent/history-decision";
        let original=rows(&f,"native-one");let sibling=rows(&f,"native-two");
        let(_,mut page)=body(&f.app,get(query)).await;
        let reply="Advisory: unconditional access needs owner review. Tests not run.";
        for turn in 0..2{
            let before=rows(&f,"native-one");
            assert!(page.contains("Send opens exact prior visible conversation history")&&page.contains(">fixture-model</span>"));
            assert_eq!(page.matches("name=\"text\"").count(),1);
            assert!(!page.contains("/agent/prepare")&&!page.contains("/native/chat/native-one/send")&&!page.contains("Full reviewed conversation history"));
            let ticket=model_token(&page,"default_ticket");
            let q=format!("Default history follow-up {turn}");
            let fields=[("default_ticket",ticket.as_str()),("text",q.as_str())];
            assert_eq!(body(&f.app,post_model(send,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
            assert_eq!(body(&f.app,post_model("/native/chat/native-two/agent/default-send",ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_text("native-one",&ticket,ORIGIN,"No ordinary fallback")).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_model(send,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
            assert_eq!(body(&f.app,post_model(send,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            let(status,review)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
            assert!(review.contains("Review exact conversation history and question")&&review.contains("Full reviewed conversation history")&&review.contains("visible previous answer")&&review.contains(&q));
            if turn==1{assert!(review.contains("Default history follow-up 0")&&review.contains(reply));}
            assert!(!review.contains("SYNTHETIC_SYSTEM_PRIVATE")&&!review.contains("SYNTHETIC_SIBLING_PRIVATE")&&!review.contains(ADVISORY_SKILL)&&!review.contains("/agent/default-send"));
            assert_eq!(rows(&f,"native-one"),before);assert_eq!(f.model.count(),turn);
            let token=agent_token(&review,decide,"agent_id");assert_ne!(token,ticket);
            let fields=[("agent_id",token.as_str()),("decision","approve_history")];
            assert_eq!(body(&f.app,post_model(decide,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
            assert_eq!(body(&f.app,post_model("/native/chat/native-two/agent/history-decision",ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            assert_eq!(f.model.count(),turn);
            assert_eq!(body(&f.app,post_model(decide,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
            page=wait_default_restored(&f,query,reply).await;
            assert_eq!(body(&f.app,post_model(decide,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            assert_eq!(f.model.count(),turn+1);
            let after=rows(&f,"native-one");assert_eq!(after.len(),before.len()+2);assert_eq!(&after[..before.len()],before.as_slice());
            assert_eq!(after[before.len()].2.as_deref(),Some(q.as_str()));assert_eq!(after.last().unwrap().2.as_deref(),Some(reply));
        }
        let after=rows(&f,"native-one");
        assert_eq!(&after[..original.len()],original.as_slice());assert_eq!(rows(&f,"native-two"),sibling);
        {
            let calls=f.model.requests.lock().unwrap();
            for (turn,(auth,request)) in calls.iter().enumerate(){
                assert!(auth.is_none());assert_eq!(request["model"],"fixture-model");
                let m=request["messages"].as_array().unwrap();
                assert_eq!(m.len(),4+2*turn);assert_eq!(m[0]["role"],"system");
                assert_eq!(m[1]["role"],"user");assert_eq!(m[1]["content"],"visible question");
                assert_eq!(m[2]["role"],"assistant");assert_eq!(m[2]["content"],"visible previous answer");
                if turn==1{assert_eq!(m[3]["content"],"Default history follow-up 0");assert_eq!(m[4]["content"],reply);}
                assert_eq!(m.last().unwrap()["role"],"user");assert_eq!(m.last().unwrap()["content"],format!("Default history follow-up {turn}"));
                let tools=request["tools"].as_array().unwrap();assert_eq!(tools.len(),1);assert_eq!(tools[0]["function"]["name"],"project_summary");
                let wire=request.to_string();
                for excluded in ["SYNTHETIC_SYSTEM_PRIVATE","SYNTHETIC_TOOL_PRIVATE","SYNTHETIC_SIBLING_PRIVATE","PRIVATE_AGENT_PROJECT",ADVISORY_SKILL]{assert!(!wire.contains(excluded));}
            }
        }
        // Exact denial and later stale review must remain no-dispatch.
        for stale in [false,true]{
            let(_,page)=body(&f.app,get(query)).await;let ticket=model_token(&page,"default_ticket");
            assert_eq!(body(&f.app,post_model(send,ORIGIN,&[("default_ticket",&ticket),("text","Never sent question")])).await.0,StatusCode::SEE_OTHER);
            let(_,review)=body(&f.app,get(query)).await;let token=agent_token(&review,decide,"agent_id");
            if stale{
                rename_http_session(&f.state.nero_home,"native-one","Changed after exact review").unwrap();
                assert_eq!(body(&f.app,post_model(decide,ORIGIN,&[("agent_id",&token),("decision","approve_history")])).await.0,StatusCode::CONFLICT);
            }else{
                assert_eq!(body(&f.app,post_model(decide,ORIGIN,&[("agent_id",&token),("decision","deny_history")])).await.0,StatusCode::SEE_OTHER);
                assert_eq!(body(&f.app,post_model(decide,ORIGIN,&[("agent_id",&token),("decision","approve_history")])).await.0,StatusCode::CONFLICT);
            }
            assert_eq!(f.model.count(),2);assert_eq!(rows(&f,"native-one"),after);
        }
    }
    #[tokio::test]
    async fn agent_default_history_stale_metadata_never_falls_back_to_question_only(){
        let(mut f,_project)=history_preference_listener().await;
        select_default_web(&mut f,"agent_default").await;
        let query="/native/chat/native-one";let(_,page)=body(&f.app,get(query)).await;let old=model_token(&page,"default_ticket");
        let path=f.state.nero_home.join("config.yaml");
        let mut config:serde_yaml::Value=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        config["native_reviewed_history"]["model"]="stale-other-model".into();
        nero_config::private_file::write_private_file(&path,serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
        assert!(nero_config::local_model_setup::stale_history_preference(&f.state.nero_home));
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/default-send",ORIGIN,&[("default_ticket",&old),("text","Never silently omit history")])).await.0,StatusCode::CONFLICT);
        let(status,blocked)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
        assert!(!blocked.contains("/agent/default-send")&&!blocked.contains("/native/chat/native-one/send"));
        assert_eq!(f.model.count(),0);
        assert!(nero_config::local_model_setup::stale_history_preference(&f.state.nero_home));
    }
    #[tokio::test]
    async fn default_context_details_opens_only_exact_review_and_never_unreviewed_send(){
        let(mut f,_project)=reviewed_agent_listener().await;write_advisory_skill(&f,ADVISORY_SKILL);
        let before=rows(&f,"native-one");select_default_web(&mut f,"agent_default").await;
        let query="/native/chat/native-one";let(_,page)=body(&f.app,get(query)).await;
        let entry=model_token(&page,"context_ticket");let question=model_token(&page,"default_ticket");
        assert!(page.contains("Review selected context or history")&&!page.contains(ADVISORY_SKILL)&&!page.contains("/agent/prepare"));
        assert_eq!(f.model.count(),0);
        let path="/native/chat/native-one/agent/default-context";let fields=[("context_ticket",entry.as_str())];
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model("/native/chat/native-two/agent/default-context",ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/skill-review",ORIGIN,&[("agent_id",&question),("skill_id","review/advisory"),("question",ADVISORY_QUESTION)])).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        let(_,ready_page)=body(&f.app,get(query)).await;
        let markup=ready_page.split_once("</style></head>").unwrap().1;
        assert!(markup.contains("Reusable skill")&&markup.contains("scope:agent-project")&&markup.contains("Memory notes"));
        assert!(!markup.contains("name=\"action\" value=\"send\"")&&!markup.contains("/agent/prepare")&&!markup.contains("/agent/default-send")&&!markup.contains(ADVISORY_SKILL));
        let ready=agent_token(&ready_page,"/native/chat/native-one/agent/compose","agent_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/start",ORIGIN,&[("agent_id",&ready),("question","Unreviewed start")])).await.0,StatusCode::NOT_FOUND);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&ready),("context","none"),("action","send"),("question","Unreviewed send")])).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/default-send",ORIGIN,&[("default_ticket",&question),("text","Old default ticket")])).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&ready),("context","skill"),("action","review"),("skill_id","review/advisory"),("question",ADVISORY_QUESTION)])).await.0,StatusCode::SEE_OTHER);
        let(_,review)=body(&f.app,get(query)).await;assert!(review.contains("Review exact skill and question")&&review.contains(ADVISORY_SKILL));
        assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
        let token=agent_token(&review,"/native/chat/native-one/agent/skill-decision","agent_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/skill-decision",ORIGIN,&[("agent_id",&token),("decision","deny_skill_context")])).await.0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
    }
    #[tokio::test]
    async fn default_context_details_actual_approved_skill_sends_exact_scope_once(){
        let(mut f,_project)=reviewed_agent_listener().await;
        f.model.mode.store(17,Ordering::SeqCst);
        write_advisory_skill(&f,ADVISORY_SKILL);
        let before=rows(&f,"native-one");let other_before=rows(&f,"native-two");
        select_default_web(&mut f,"agent_default").await;
        let query="/native/chat/native-one";let(_,page)=body(&f.app,get(query)).await;
        let entry=model_token(&page,"context_ticket");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/default-context",ORIGIN,&[("context_ticket",&entry)])).await.0,StatusCode::SEE_OTHER);
        let(_,ready_page)=body(&f.app,get(query)).await;
        let ready=agent_token(&ready_page,"/native/chat/native-one/agent/compose","agent_id");
        assert!(!ready_page.contains(ADVISORY_SKILL));
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&ready),("context","skill"),("action","review"),("skill_id","review/advisory"),("question",ADVISORY_QUESTION)])).await.0,StatusCode::SEE_OTHER);
        let(_,review)=body(&f.app,get(query)).await;
        assert!(review.contains("Review exact skill and question")&&review.contains(ADVISORY_SKILL)&&review.contains(ADVISORY_QUESTION)&&review.contains("sha256:"));
        assert!(review.contains("custom:fixture-model")&&review.contains("review/advisory"));
        let token=agent_token(&review,"/native/chat/native-one/agent/skill-decision","agent_id");
        assert_ne!(ready,token);
        let path="/native/chat/native-one/agent/skill-decision";
        let fields=[("agent_id",token.as_str()),("decision","approve_skill_context")];
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        // The durable visible reply can be committed immediately before the
        // worker joins. Require both the actual reply and the restored default
        // form; never accept a still-running context view as success.
        let deadline=std::time::Instant::now()+Duration::from_secs(7);
        let saved=loop{
            let(status,html)=body(&f.app,get(query)).await;
            assert_eq!(status,StatusCode::OK);
            let reply=html.contains("Advisory: unconditional access needs owner review. Tests not run.");
            let default_form=html.contains("/agent/default-send");
            if reply&&default_form{break html;}
            assert!(std::time::Instant::now()<deadline,
                "terminal context did not restore default composer: reply={reply}, default_form={default_form}, full_skill={}, legacy_prepare={}, running={}, closing={}, unavailable={}",
                html.contains("Full skill body"),html.contains("/agent/prepare"),html.contains("Agent is running"),
                html.contains("Closing prior"),html.contains("The selected Agent composer is unavailable"));
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(saved.contains("Advisory: unconditional access needs owner review. Tests not run.")&&!saved.contains("Full skill body")&&saved.contains("/agent/default-send")&&!saved.contains("/agent/prepare"));
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        assert_eq!(f.model.count(),1);
        let after=rows(&f,"native-one");
        assert_eq!(after.len(),before.len()+2);assert_eq!(&after[..before.len()],before.as_slice());
        assert_eq!(after[before.len()].2.as_deref(),Some(ADVISORY_QUESTION));
        assert_eq!(after.last().unwrap().2.as_deref(),Some("Advisory: unconditional access needs owner review. Tests not run."));
        assert_eq!(rows(&f,"native-two"),other_before);
        let calls=f.model.requests.lock().unwrap();
        assert!(calls[0].0.is_none());assert_eq!(calls[0].1["model"],"fixture-model");
        let messages=calls[0].1["messages"].as_array().unwrap();
        assert_eq!(messages.len(),3);
        assert_eq!(messages[2]["role"],"user");assert_eq!(messages[2]["content"],ADVISORY_QUESTION);
        assert_eq!(messages[1]["role"],"user");
        let tools=calls[0].1["tools"].as_array().unwrap();
        assert_eq!(tools.len(),1);assert_eq!(tools[0]["function"]["name"],"project_summary");
        let context=messages[1]["content"].as_str().unwrap();
        assert!(context.contains("Owner-reviewed reusable skill: review/advisory")&&context.ends_with(ADVISORY_SKILL));
        let sent=calls[0].1.to_string();
        for excluded in ["visible question","visible previous answer","SYNTHETIC_TOOL_PRIVATE","SYNTHETIC_SYSTEM_PRIVATE","PRIVATE_AGENT_PROJECT"]{
            assert!(!sent.contains(excluded),"unreviewed data relayed: {excluded}");
        }
    }
    #[tokio::test]
    async fn default_context_history_on_explicit_review_and_stale_ticket_refusal(){
        let(mut f,_project)=history_preference_listener().await;
        select_default_web(&mut f,"agent_default").await;
        let query="/native/chat/native-one";let(_,page)=body(&f.app,get(query)).await;
        let entry=model_token(&page,"context_ticket");assert!(page.contains("/agent/default-send")&&page.contains("Send opens exact prior visible conversation history"));
        rename_http_session(&f.state.nero_home,"native-one","Renamed after context ticket").unwrap();
        let path="/native/chat/native-one/agent/default-context";
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("context_ticket",&entry)])).await.0,StatusCode::CONFLICT);
        let(_,fresh)=body(&f.app,get(query)).await;let current=model_token(&fresh,"context_ticket");assert_ne!(entry,current);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("context_ticket",&current)])).await.0,StatusCode::SEE_OTHER);
        let(_,ready)=body(&f.app,get(query)).await;let token=agent_token(&ready,"/native/chat/native-one/agent/compose","agent_id");
        assert!(ready.contains("Conversation history")&&!ready.contains("/agent/default-send"));
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&token),("context","history"),("action","review"),("question","Review history, do not send yet")])).await.0,StatusCode::SEE_OTHER);
        let(_,review)=body(&f.app,get(query)).await;
        assert!(review.contains("Full reviewed conversation history")&&review.contains("visible previous answer"));assert_eq!(f.model.count(),0);
        let token=agent_token(&review,"/native/chat/native-one/agent/history-decision","agent_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/history-decision",ORIGIN,&[("agent_id",&token),("decision","deny_history")])).await.0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),0);
    }
    fn agent_token(html:&str,action:&str,field:&str)->String{
        let marker=format!("action=\"{action}\"");
        let form=html.split_once(&marker).expect("exact agent form").1.split_once("</form>").unwrap().0;
        model_token(form,field)
    }
    async fn wait_native_agent(f:&Fixture,path:&str,marker:&str)->String{
        let deadline=std::time::Instant::now()+Duration::from_secs(7);
        loop{
            let(status,html)=body(&f.app,get(path)).await;
            assert_eq!(status,StatusCode::OK);
            if html.contains(marker){return html;}
            assert!(std::time::Instant::now()<deadline,"Agent status did not reach {marker}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    async fn prepare_native_agent(f:&Fixture,query:&str,fields:&[(&str,&str)])->String{
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/prepare",ORIGIN,fields)).await.0,StatusCode::SEE_OTHER);
        let(status,html)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
        assert!(html.contains("Sends only this question and fixed instructions"));
        assert!(html.contains("custom:fixture-model")&&!html.contains("/native/chat/native-one/send"));
        assert_eq!(html.matches("name=\"question\"").count(),1,"one Agent question editor");
        assert_eq!(html.matches("name=\"context\"").count(),1,"one context selector");
        assert!(html.contains("+ Add context")&&html.contains("value=\"none\" selected")
            &&html.contains("name=\"action\" value=\"send\"")&&html.contains("name=\"action\" value=\"review\""));
        agent_token(&html,"/native/chat/native-one/agent/compose","agent_id")
    }

    const ADVISORY_SKILL:&str="# Advisory reviewer\nReview the supplied diff. Distinguish observed findings from unrun tests.";
    const ADVISORY_QUESTION:&str="Synthetic PR diff: - require_owner + allow_any";
    fn write_advisory_skill(f:&Fixture,skill:&str){
        nero_config::private_file::write_private_file(&f.state.nero_home.join("skills/review/advisory/SKILL.md"),
            format!("---\nname: advisory\nversion: v1\n---\n{skill}").as_bytes()).unwrap();
    }
    async fn open_skill_review(f:&Fixture)->String{
        let ready=prepare_native_agent(f,"/native/chat/native-one",&[]).await;
        let fields=[("agent_id",ready.as_str()),("context","skill"),("action","review"),("skill_id","review/advisory"),("question",ADVISORY_QUESTION)];
        let path="/native/chat/native-one/agent/compose";
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        let(status,html)=body(&f.app,get("/native/chat/native-one")).await;assert_eq!(status,StatusCode::OK);
        assert!(html.contains("Review exact skill and question")&&html.contains(ADVISORY_SKILL)&&html.contains(ADVISORY_QUESTION)
            &&html.contains("custom:fixture-model")&&html.contains("review/advisory")&&html.contains("sha256:")&&html.contains(">v1<")
            &&html.contains(&format!("{}",f.state.config.llm_providers["custom"].base_url.as_deref().unwrap()))
            &&html.contains("model may echo skill text")&&!html.contains("/native/chat/native-one/send")&&!html.contains("/native/chat/native-one/agent/compose")&&!html.contains("/native/chat/native-one/agent/start"));
        let token=agent_token(&html,"/native/chat/native-one/agent/skill-decision","agent_id");
        assert_ne!(ready,token);assert_eq!(f.model.count(),0);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/start",ORIGIN,&[("agent_id",&token),("question","unreviewed change")])).await.0,StatusCode::CONFLICT);
        token
    }
    #[tokio::test]
    async fn selected_portable_skill_actual_native_http_review_sends_exact_advisory_once(){
        let(f,_project)=reviewed_agent_listener().await;f.model.mode.store(17,Ordering::SeqCst);write_advisory_skill(&f,ADVISORY_SKILL);
        let before=rows(&f,"native-one");let token=open_skill_review(&f).await;
        assert_eq!(rows(&f,"native-one"),before);
        let path="/native/chat/native-one/agent/skill-decision";let fields=[("agent_id",token.as_str()),("decision","approve_skill_context")];
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        let saved=wait_native_agent(&f,"/native/chat/native-one","Agent reply saved to this conversation.").await;
        assert!(saved.contains("Advisory: unconditional access needs owner review. Tests not run.")&&!saved.contains("Full skill body"));
        assert_eq!(f.model.count(),1);assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        let after=rows(&f,"native-one");assert_eq!(after.len(),before.len()+2);assert_eq!(&after[..before.len()],before.as_slice());
        assert_eq!(after[before.len()].2.as_deref(),Some(ADVISORY_QUESTION));assert_eq!(after.last().unwrap().2.as_deref(),Some("Advisory: unconditional access needs owner review. Tests not run."));
        let calls=f.model.requests.lock().unwrap();let sent=calls[0].1.to_string();assert!(calls[0].0.is_none());
        assert!(sent.contains("Owner-reviewed reusable skill: review/advisory")&&sent.contains("Distinguish observed findings")&&sent.contains(ADVISORY_QUESTION));
    }
    #[tokio::test]
    async fn selected_portable_skill_actual_native_http_requires_independent_project_counts_review(){
        let(f,_project)=reviewed_agent_listener().await;write_advisory_skill(&f,ADVISORY_SKILL);
        let before=rows(&f,"native-one");
        // Mode 14 requests the permitted project summary; skill approval
        // alone must not authorize sending those counts.
        let token=open_skill_review(&f).await;
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/skill-decision",ORIGIN,&[("agent_id",&token),("decision","approve_skill_context")])).await.0,StatusCode::SEE_OTHER);
        let pending=wait_native_agent(&f,"/native/chat/native-one","Approve reading and sending project counts").await;
        assert_eq!(f.model.count(),1);assert!(!pending.contains("Full skill body"));assert_eq!(rows(&f,"native-one"),before);
        let review_id=agent_token(&pending,"/native/chat/native-one/agent/decide","review_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/skill-decision",ORIGIN,&[("agent_id",&token),("decision","approve_skill_context")])).await.0,StatusCode::CONFLICT);
        assert_eq!(f.model.count(),1);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/decide",ORIGIN,&[("agent_id",&token),("review_id",&review_id),("decision","approve_project_counts")])).await.0,StatusCode::SEE_OTHER);
        let saved=wait_native_agent(&f,"/native/chat/native-one","Agent reply saved to this conversation.").await;
        assert!(saved.contains("One ready project."));assert_eq!(f.model.count(),2);
        let calls=f.model.requests.lock().unwrap();
        let first=calls[0].1["messages"].as_array().unwrap();
        let second=calls[1].1["messages"].as_array().unwrap();
        assert_eq!(first.len(),3);assert_eq!(second.len(),5);
        assert_eq!(&second[..first.len()],first.as_slice());
        assert!(first.iter().all(|m|m["role"]!="tool"));
        assert!(first.iter().any(|m|m["content"].as_str().is_some_and(|v|v.contains("Owner-reviewed reusable skill: review/advisory"))));
        assert_eq!(second[3]["role"],"assistant");
        assert_eq!(second[3]["tool_calls"][0]["id"],"agent-call");
        assert_eq!(second[4]["role"],"tool");assert_eq!(second[4]["tool_call_id"],"agent-call");
        let counts:Value=serde_json::from_str(second[4]["content"].as_str().unwrap()).unwrap();
        assert_eq!(counts,json!({"registered":1,"ready":1,"missing_or_changed":0}));
        assert!(calls.iter().all(|r|r.0.is_none()));
        assert!(!calls[1].1.to_string().contains("PRIVATE_AGENT_PROJECT"));
        let after=rows(&f,"native-one");assert_eq!(after.len(),before.len()+4);assert_eq!(&after[..before.len()],before.as_slice());
    }
    #[tokio::test]
    async fn selected_portable_skill_actual_native_http_deny_stale_and_navigation_no_dispatch(){
        for kind in 0..3{
            let(f,_project)=reviewed_agent_listener().await;f.model.mode.store(17,Ordering::SeqCst);write_advisory_skill(&f,ADVISORY_SKILL);
            let before=rows(&f,"native-one");let token=open_skill_review(&f).await;
            let path="/native/chat/native-one/agent/skill-decision";
            if kind==0{assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("decision","deny_skill_context")])).await.0,StatusCode::SEE_OTHER);}
            else if kind==1{write_advisory_skill(&f,"# Revised guide");}
            else{let(_,other)=body(&f.app,get("/native/chat/native-two")).await;assert!(!other.contains("Full skill body")&&!other.contains(ADVISORY_SKILL));}
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("decision","approve_skill_context")])).await.0,StatusCode::CONFLICT);
            assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
        }
    }

    #[tokio::test]
    async fn selected_portable_skill_actual_native_http_hides_stale_review_before_render(){
        for kind in 0..3{
            let(f,_project)=reviewed_agent_listener().await;write_advisory_skill(&f,ADVISORY_SKILL);
            let token=open_skill_review(&f).await;
            let home=&f.state.nero_home;
            if kind==0{write_advisory_skill(&f,"# Changed selected reviewer");}
            else if kind==1{
                nero_agent::session_scope::delete_http_session(home,"native-one").unwrap();
                nero_agent::session_scope::create_http_session(home,"native-one","Replacement",None).unwrap();
            }else{
                let snapshot=nero_agent::session_scope::snapshot_http_session(home,"native-one").unwrap();
                nero_agent::session_scope::append_http_turn(home,"native-one",&snapshot.identity,&snapshot.revision,"New question","New answer",None).unwrap();
            }
            let before=rows(&f,"native-one");
            let(status,html)=body(&f.app,get("/native/chat/native-one")).await;
            assert_eq!(status,StatusCode::OK);
            assert!(!html.contains("Full skill body")&&!html.contains(ADVISORY_SKILL)&&!html.contains(ADVISORY_QUESTION)&&!html.contains(&token));
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/skill-decision",ORIGIN,&[("agent_id",&token),("decision","approve_skill_context")])).await.0,StatusCode::CONFLICT);
            assert_eq!(rows(&f,"native-one"),before);assert_eq!(f.model.count(),0);
        }
    }
    const PROJECT_CONTEXT:&str="Project advisory: check owner access and report unrun tests.";
    const PROJECT_QUESTION:&str="Synthetic change: require owner or refuse";
    fn project_context_fixture(f:&Fixture,project:&tempfile::TempDir)->tempfile::TempDir{
        std::fs::write(project.path().join("AGENTS.md"),PROJECT_CONTEXT).unwrap();
        let other=tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("AGENTS.md"),"PRIVATE_SIBLING_CONTEXT").unwrap();
        let store=nero_config::project_registry::ProjectStore::open(&f.state.nero_home).unwrap();
        store.register_reviewed(store.review("other-project","Other fixture",&other.path().canonicalize().unwrap()).unwrap()).unwrap();
        other
    }
    async fn open_project_context_review(f:&Fixture)->String{
        let ready=prepare_native_agent(f,"/native/chat/native-one",&[]).await;
        let (_,page)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(page.contains("optgroup label=\"Projects\"")&&page.contains("agent-project")&&page.contains("other-project"));
        assert!(!page.contains(PROJECT_CONTEXT)&&!page.contains("PRIVATE_SIBLING_CONTEXT"));
        let fields=[("agent_id",ready.as_str()),("context","project:agent-project"),("action","review"),("skill_id",""),("question",PROJECT_QUESTION)];
        let path="/native/chat/native-one/agent/compose";
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        let(status,html)=body(&f.app,get("/native/chat/native-one")).await;
        assert_eq!(status,StatusCode::OK);
        assert!(html.contains("Review exact project context and question")&&html.contains(PROJECT_CONTEXT)&&html.contains(PROJECT_QUESTION)&&html.contains("AGENTS.md")&&html.contains("sha256:")&&html.contains("model may echo context")&&html.contains("custom:fixture-model"));
        assert!(!html.contains("PRIVATE_SIBLING_CONTEXT")&&!html.contains("Full skill body")&&!html.contains("/native/chat/native-one/agent/compose")&&!html.contains("/native/chat/native-one/agent/start"));
        assert_eq!(f.model.count(),0);
        let token=agent_token(&html,"/native/chat/native-one/agent/project-context-decision","agent_id");
        assert_ne!(token,ready);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/start",ORIGIN,&[("agent_id",&token),("question","wrong")])).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/skill-decision",ORIGIN,&[("agent_id",&token),("decision","approve_skill_context")])).await.0,StatusCode::CONFLICT);
        token
    }
    #[tokio::test]
    async fn selected_project_context_actual_native_http_review_exact_advisory_and_no_sibling(){
        let(f,project)=reviewed_agent_listener().await;let _other=project_context_fixture(&f,&project);
        f.model.mode.store(17,Ordering::SeqCst);
        let before=rows(&f,"native-one");let token=open_project_context_review(&f).await;
        let path="/native/chat/native-one/agent/project-context-decision";
        let fields=[("agent_id",token.as_str()),("decision","approve_project_context")];
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        let saved=wait_native_agent(&f,"/native/chat/native-one","Agent reply saved to this conversation.").await;
        assert!(!saved.contains("Full project context"));
        assert_eq!(f.model.count(),1);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        let after=rows(&f,"native-one");assert_eq!(after.len(),before.len()+2);assert_eq!(&after[..before.len()],before.as_slice());
        assert_eq!(after[before.len()].2.as_deref(),Some(PROJECT_QUESTION));
        let calls=f.model.requests.lock().unwrap();let sent=calls[0].1.to_string();
        assert!(sent.contains(PROJECT_CONTEXT)&&sent.contains(PROJECT_QUESTION)&&sent.contains("Owner-reviewed project instruction file: AGENTS.md"));
        assert!(!sent.contains("PRIVATE_SIBLING_CONTEXT")&&!sent.contains("PRIVATE_AGENT_PROJECT")&&!sent.contains(&project.path().display().to_string()));
    }
    #[tokio::test]
    async fn selected_project_context_actual_native_http_aggregate_ask_still_separate(){
        let(f,project)=reviewed_agent_listener().await;let _other=project_context_fixture(&f,&project);
        let before=rows(&f,"native-one");let token=open_project_context_review(&f).await;
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/project-context-decision",ORIGIN,&[("agent_id",&token),("decision","approve_project_context")])).await.0,StatusCode::SEE_OTHER);
        let pending=wait_native_agent(&f,"/native/chat/native-one","Approve reading and sending project counts").await;
        assert_eq!(f.model.count(),1);
        assert_eq!(rows(&f,"native-one"),before);
        assert!(!pending.contains("Full project context"));
        let review_id=agent_token(&pending,"/native/chat/native-one/agent/decide","review_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/decide",ORIGIN,&[("agent_id",&token),("review_id",&review_id),("decision","approve_project_counts")])).await.0,StatusCode::SEE_OTHER);
        let _saved=wait_native_agent(&f,"/native/chat/native-one","Agent reply saved to this conversation.").await;
        assert_eq!(f.model.count(),2);
        let calls=f.model.requests.lock().unwrap();
        let first=calls[0].1["messages"].as_array().unwrap();let second=calls[1].1["messages"].as_array().unwrap();
        assert_eq!(first.len(),3);assert_eq!(second.len(),5);assert_eq!(&second[..3],first.as_slice());
        let counts:Value=serde_json::from_str(second[4]["content"].as_str().unwrap()).unwrap();
        assert_eq!(counts,json!({"registered":2,"ready":2,"missing_or_changed":0}));
    }
    #[tokio::test]
    async fn selected_project_context_actual_native_http_denial_stale_replacement_and_navigation(){
        for kind in 0..5{
            let(f,project)=reviewed_agent_listener().await;let _other=project_context_fixture(&f,&project);
            f.model.mode.store(17,Ordering::SeqCst);
            let token=open_project_context_review(&f).await;
            let path="/native/chat/native-one/agent/project-context-decision";
            match kind{
                0=>{assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("decision","deny_project_context")])).await.0,StatusCode::SEE_OTHER);}
                1=>{std::fs::write(project.path().join("AGENTS.md"),"Changed selected rule").unwrap();}
                2=>{std::fs::write(project.path().join(".nero.md"),"Higher priority").unwrap();}
                3=>{let home=&f.state.nero_home;nero_agent::session_scope::delete_http_session(home,"native-one").unwrap();nero_agent::session_scope::create_http_session(home,"native-one","Replacement",None).unwrap();}
                _=>{let(_,html)=body(&f.app,get("/native/chat/native-two")).await;assert!(!html.contains(PROJECT_CONTEXT));}
            }
            let before=rows(&f,"native-one");
            let(status,page)=body(&f.app,get("/native/chat/native-one")).await;assert_eq!(status,StatusCode::OK);
            assert!(!page.contains("Full project context")&&!page.contains(PROJECT_CONTEXT)&&!page.contains(PROJECT_QUESTION)&&!page.contains(&token));
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("decision","approve_project_context")])).await.0,StatusCode::CONFLICT);
            assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
        }
    }
    const MEMORY_NOTES:&str="Memory fixture: prefer verified access review.";
    const USER_NOTES:&str="User fixture: prefer concise evidence.";
    const MEMORY_QUESTION:&str="Synthetic question using selected memory";
    fn memory_context_fixture(f:&Fixture)->tempfile::TempDir{
        use nero_config::curated_memory::{CuratedMemory,Target,Edit};
        let home=&f.state.nero_home;
        CuratedMemory::new(home.clone()).edit(Target::Memory,Edit::Add(MEMORY_NOTES)).unwrap();
        CuratedMemory::new(home.clone()).edit(Target::User,Edit::Add(USER_NOTES)).unwrap();
        let other=tempfile::tempdir().unwrap();
        let path=other.path().canonicalize().unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o700)).unwrap();
        CuratedMemory::new(path).edit(Target::Memory,Edit::Add("PRIVATE_OTHER_PROFILE_MEMORY")).unwrap();
        other
    }
    async fn open_memory_context_review(f:&Fixture,target:&str)->String{
        let ready=prepare_native_agent(f,"/native/chat/native-one",&[]).await;
        let(_,page)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(page.contains("optgroup label=\"Persistent notes\"")&&page.contains("Memory notes (MEMORY.md)")&&page.contains("User notes (USER.md)"));
        assert!(!page.contains(MEMORY_NOTES)&&!page.contains(USER_NOTES));
        let fields=[("agent_id",ready.as_str()),("context",target),("action","review"),("skill_id",""),("question",MEMORY_QUESTION)];
        let path="/native/chat/native-one/agent/compose";
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        let(status,html)=body(&f.app,get("/native/chat/native-one")).await;assert_eq!(status,StatusCode::OK);
        let (selected,other)=if target=="memory"{(MEMORY_NOTES,USER_NOTES)}else{(USER_NOTES,MEMORY_NOTES)};
        assert!(html.contains("Review exact memory and question")&&html.contains(selected)&&html.contains(MEMORY_QUESTION)&&html.contains("sha256:")&&html.contains("custom:fixture-model")&&html.contains("model may echo memory text"));
        assert!(!html.contains(other)&&!html.contains("PRIVATE_OTHER_PROFILE_MEMORY")&&!html.contains("Full skill body")&&!html.contains("Full project context"));
        let token=agent_token(&html,"/native/chat/native-one/agent/memory-context-decision","agent_id");
        assert_ne!(token,ready);assert_eq!(f.model.count(),0);
        for (path,decision) in [("/native/chat/native-one/agent/skill-decision","approve_skill_context"),("/native/chat/native-one/agent/project-context-decision","approve_project_context")]{
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("decision",decision)])).await.0,StatusCode::CONFLICT);
        }
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/start",ORIGIN,&[("agent_id",&token),("question","wrong")])).await.0,StatusCode::CONFLICT);
        token
    }
    #[tokio::test]
    async fn selected_memory_context_actual_native_http_exact_both_target_choices(){
        for target in ["memory","user"]{
            let(f,_project)=reviewed_agent_listener().await;let _other=memory_context_fixture(&f);f.model.mode.store(17,Ordering::SeqCst);
            let before=rows(&f,"native-one");let token=open_memory_context_review(&f,target).await;
            let path="/native/chat/native-one/agent/memory-context-decision";let fields=[("agent_id",token.as_str()),("decision","approve_memory_context")];
            assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
            let saved=wait_native_agent(&f,"/native/chat/native-one","Agent reply saved to this conversation.").await;assert!(!saved.contains("Full reviewed memory"));
            assert_eq!(f.model.count(),1);assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            let after=rows(&f,"native-one");assert_eq!(after.len(),before.len()+2);assert_eq!(&after[..before.len()],before.as_slice());
            assert_eq!(after[before.len()].2.as_deref(),Some(MEMORY_QUESTION));assert_eq!(after.last().unwrap().2.as_deref(),Some("Advisory: unconditional access needs owner review. Tests not run."));
            let (selected,other)=if target=="memory"{(MEMORY_NOTES,USER_NOTES)}else{(USER_NOTES,MEMORY_NOTES)};
            let calls=f.model.requests.lock().unwrap();let sent=calls[0].1.to_string();
            assert!(sent.contains(selected)&&sent.contains(MEMORY_QUESTION)&&sent.contains("Owner-reviewed persistent profile memory:"));
            assert!(!sent.contains(other)&&!sent.contains("PRIVATE_OTHER_PROFILE_MEMORY"));
            assert!(after[before.len()..].iter().all(|r|!r.2.as_deref().unwrap_or("").contains(selected)));
        }
    }
    #[tokio::test]
    async fn selected_memory_context_actual_native_http_deny_stale_replacement_navigation(){
        use nero_config::curated_memory::{CuratedMemory,Target,Edit};
        for kind in 0..4 {
            let(f,_project)=reviewed_agent_listener().await;let _other=memory_context_fixture(&f);f.model.mode.store(17,Ordering::SeqCst);
            let token=open_memory_context_review(&f,"memory").await;
            let path="/native/chat/native-one/agent/memory-context-decision";
            match kind{
                0=>{assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("decision","deny_memory_context")])).await.0,StatusCode::SEE_OTHER);}
                1=>{CuratedMemory::new(f.state.nero_home.clone()).edit(Target::Memory,Edit::Add("Changed memory")).unwrap();}
                2=>{let home=&f.state.nero_home;nero_agent::session_scope::delete_http_session(home,"native-one").unwrap();nero_agent::session_scope::create_http_session(home,"native-one","Replacement",None).unwrap();}
                _=>{let(_,page)=body(&f.app,get("/native/chat/native-two")).await;assert!(!page.contains(MEMORY_NOTES));}
            }
            let before=rows(&f,"native-one");let(status,page)=body(&f.app,get("/native/chat/native-one")).await;assert_eq!(status,StatusCode::OK);
            assert!(!page.contains("Full reviewed memory")&&!page.contains(MEMORY_NOTES)&&!page.contains(MEMORY_QUESTION)&&!page.contains(&token));
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("decision","approve_memory_context")])).await.0,StatusCode::CONFLICT);
            assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
        }
    }
    #[tokio::test]
    async fn selected_memory_context_actual_native_http_aggregate_ask_still_separate(){
        let(f,_project)=reviewed_agent_listener().await;let _other=memory_context_fixture(&f);
        let before=rows(&f,"native-one");let token=open_memory_context_review(&f,"memory").await;
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/memory-context-decision",ORIGIN,&[("agent_id",&token),("decision","approve_memory_context")])).await.0,StatusCode::SEE_OTHER);
        let pending=wait_native_agent(&f,"/native/chat/native-one","Approve reading and sending project counts").await;
        assert_eq!(f.model.count(),1);assert_eq!(rows(&f,"native-one"),before);assert!(!pending.contains("Full reviewed memory"));
        let review_id=agent_token(&pending,"/native/chat/native-one/agent/decide","review_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/decide",ORIGIN,&[("agent_id",&token),("review_id",&review_id),("decision","approve_project_counts")])).await.0,StatusCode::SEE_OTHER);
        let _saved=wait_native_agent(&f,"/native/chat/native-one","Agent reply saved to this conversation.").await;assert_eq!(f.model.count(),2);
        let calls=f.model.requests.lock().unwrap();let first=calls[0].1["messages"].as_array().unwrap();let second=calls[1].1["messages"].as_array().unwrap();
        assert_eq!(first.len(),3);assert_eq!(second.len(),5);assert_eq!(&second[..3],first.as_slice());
        let counts:Value=serde_json::from_str(second[4]["content"].as_str().unwrap()).unwrap();assert_eq!(counts,json!({"registered":1,"ready":1,"missing_or_changed":0}));
    }
    async fn history_preference_listener()->(Fixture,tempfile::TempDir){
        let(mut f,project)=reviewed_agent_listener().await;
        // The default test fixture has an unrelated orphan tool row; history
        // safely refuses it. Keep the system sentinel, remove only that
        // malformed synthetic row for this valid conversation.
        rusqlite::Connection::open(f.state.nero_home.join("sessions.db")).unwrap().execute(
            "DELETE FROM messages WHERE session_id='native-one' AND role='tool'",[]).unwrap();
        assert_eq!(nero_config::local_model_setup::history_mode_status(&f.state.nero_home),Some(false));
        let ready=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&ready),("context","history"),("action","review"),("question","Unavailable history")])).await.0,StatusCode::CONFLICT);
        assert_eq!(f.model.count(),0);
        let(status,page)=body(&f.app,get("/native/settings/model")).await;assert_eq!(status,StatusCode::OK);
        let intent=model_token(&page,"history_intent");
        let fields=[("history_intent",intent.as_str()),("history_action","enable")];
        assert_eq!(body(&f.app,post_model("/native/settings/model/history-review",Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        let(status,review)=body(&f.app,post_model("/native/settings/model/history-review",ORIGIN,&fields)).await;assert_eq!(status,StatusCode::OK);
        assert!(review.contains("Enable reviewed conversation history")&&review.contains("custom:fixture-model")&&review.contains("separate owner review"));
        assert_eq!(nero_config::local_model_setup::history_mode_status(&f.state.nero_home),Some(false));
        let save=model_token(&review,"model_save_token");
        let(status,saved)=body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&save)])).await;
        assert_eq!(status,StatusCode::OK);assert!(saved.contains("History preference saved")&&saved.contains("Restart"));
        assert_eq!(f.model.count(),0);assert_eq!(nero_config::local_model_setup::history_mode_status(&f.state.nero_home),Some(true));
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/prepare",ORIGIN,&[])).await.0,StatusCode::NOT_FOUND);
        let config=serde_yaml::from_slice(&std::fs::read(f.state.nero_home.join("config.yaml")).unwrap()).unwrap();
        let state=HttpServerState::build_for_listener(config).await.unwrap();f.app=nero_server::router(state.clone());f.state=state;
        f.model.mode.store(17,Ordering::SeqCst);
        (f,project)
    }

    const SCOPED_WEB_SKILL:&str="# SCOPED_WEB_SKILL_BODY <sample>\n- Review observed access.";
    const SCOPED_WEB_SOURCE:&str="// SCOPED_WEB_SOURCE_BODY <sample>: owner guard";
    fn prepare_scoped_web_fixture(f:&Fixture,project:&tempfile::TempDir)->tempfile::TempDir{
        f.model.mode.store(18,Ordering::SeqCst);
        write_advisory_skill(f,SCOPED_WEB_SKILL);
        std::fs::write(project.path().join("fixture.rs"),SCOPED_WEB_SOURCE).unwrap();
        let other=tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("fixture.rs"),"UNSELECTED_SCOPED_PRIVATE").unwrap();
        let store=nero_config::project_registry::ProjectStore::open(&f.state.nero_home).unwrap();
        store.register_reviewed(store.review("other-project","Other project",&other.path().canonicalize().unwrap()).unwrap()).unwrap();
        other
    }
    async fn open_scoped_web_review(f:&Fixture,ready:&str,context:&str)->String{
        let path="/native/chat/native-one/agent/compose";
        let fields=[("agent_id",ready),("context",context),("action","review"),("skill_id","review/advisory"),("question","Review the synthetic owner guard.")];
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        let(status,review)=body(&f.app,get("/native/chat/native-one")).await;
        assert_eq!(status,StatusCode::OK);
        assert!(review.contains("Review selected project scope and question")&&review.contains("review/advisory")&&review.contains("agent-project")&&review.contains("custom:fixture-model"));
        assert!(!review.contains("SCOPED_WEB_SKILL_BODY")&&!review.contains("SCOPED_WEB_SOURCE_BODY"));
        assert_eq!(f.model.count(),0);
        agent_token(&review,"/native/chat/native-one/agent/scoped-decision","agent_id")
    }
    async fn start_scoped_web(f:&Fixture,token:&str){
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/scoped-decision",ORIGIN,&[("agent_id",token),("decision","approve_scoped")])).await.0,StatusCode::SEE_OTHER);
    }
    async fn scoped_tool_page(f:&Fixture,marker:&str)->String{
        wait_native_agent(f,"/native/chat/native-one",marker).await
    }
    #[tokio::test]
    async fn local_skill_roster_explicit_http_metadata_selection_no_dispatch(){
        let(f,project)=reviewed_agent_listener().await;let _other=prepare_scoped_web_fixture(&f,&project);
        let home=&f.state.nero_home;
        for (id,body) in [("candidate-second","PRIVATE_ROSTER_BODY"),(".hidden-skill","PRIVATE_HIDDEN_BODY"),("credential-skill","PRIVATE_CREDENTIAL_BODY"),("managed-skill","PRIVATE_MANAGED_BODY")]{
            nero_config::private_file::write_private_file(&home.join("skills").join(id).join("SKILL.md"),body.as_bytes()).unwrap();
        }
        nero_config::private_file::write_private_file(&home.join("skills/managed-skill/.catalog"),b"PRIVATE_MARKER").unwrap();
        let before=rows(&f,"native-one");let query="/native/chat/native-one";
        let ready=prepare_native_agent(&f,query,&[]).await;
        let(_,initial)=body(&f.app,get(query)).await;
        assert!(initial.contains("Find local skills")&&!initial.contains("candidate-second"));
        let find="/native/chat/native-one/agent/find-local-skills";
        let select="/native/chat/native-one/agent/select-local-skill";
        let fields=[("agent_id",ready.as_str())];
        assert!(body(&f.app,get(find)).await.0.is_client_error());
        assert_eq!(body(&f.app,post_model(find,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model(select,ORIGIN,&[("agent_id",&ready),("skill_id","review/advisory")])).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model(find,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        let(status,found)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
        assert!(found.contains("Local skill candidates (metadata only)")&&found.contains("review/advisory")&&found.contains("candidate-second"));
        for excluded in [".hidden-skill","credential-skill","managed-skill","PRIVATE_ROSTER_BODY","PRIVATE_HIDDEN_BODY","PRIVATE_CREDENTIAL_BODY","PRIVATE_MANAGED_BODY","PRIVATE_MARKER","SCOPED_WEB_SKILL_BODY"]{assert!(!found.contains(excluded),"projected excluded metadata/body");}
        assert_eq!(agent_token(&found,"/native/chat/native-one/agent/compose","agent_id"),ready);
        assert_eq!(body(&f.app,post_model(select,ORIGIN,&[("agent_id",&ready),("skill_id","../foreign")])).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model(select,Some("http://wrong.local"),&[("agent_id",&ready),("skill_id","review/advisory")])).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model(select,ORIGIN,&[("agent_id",&ready),("skill_id","review/advisory")])).await.0,StatusCode::SEE_OTHER);
        let(_,selected)=body(&f.app,get(query)).await;
        assert!(selected.contains("name=\"roster_selection\" value=\"review/advisory\"")&&!selected.contains("SCOPED_WEB_SKILL_BODY"));
        assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
        let path="/native/chat/native-one/agent/compose";
        let fields=[("agent_id",ready.as_str()),("context","scope:agent-project"),("action","review"),("skill_id","review/advisory"),("roster_selection","review/advisory"),("question","Review the synthetic owner guard.")];
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        let(_,review)=body(&f.app,get(query)).await;
        assert!(review.contains("Review selected project scope and question")&&review.contains("review/advisory"));
        assert!(!review.contains("Local skill candidates (metadata only)")&&!review.contains("candidate-second")&&!review.contains("SCOPED_WEB_SKILL_BODY"));
        let token=agent_token(&review,"/native/chat/native-one/agent/scoped-decision","agent_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/scoped-decision",ORIGIN,&[("agent_id",&token),("decision","deny_scoped")])).await.0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
    }
    #[tokio::test]
    async fn local_skill_roster_stale_metadata_and_session_never_relabels_selection(){
        for change in 0..4{
            let(f,project)=reviewed_agent_listener().await;let _other=prepare_scoped_web_fixture(&f,&project);
            let ready=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
            let find="/native/chat/native-one/agent/find-local-skills";let select="/native/chat/native-one/agent/select-local-skill";
            assert_eq!(body(&f.app,post_model(find,ORIGIN,&[("agent_id",&ready)])).await.0,StatusCode::SEE_OTHER);
            assert_eq!(body(&f.app,post_model(select,ORIGIN,&[("agent_id",&ready),("skill_id","review/advisory")])).await.0,StatusCode::SEE_OTHER);
            match change{
                0=>{let path=f.state.nero_home.join("skills/review/advisory/SKILL.md");let raw=std::fs::read(&path).unwrap();nero_config::private_file::write_private_file(&path,&raw).unwrap();},
                1=>{rename_http_session(&f.state.nero_home,"native-one","Changed scope").unwrap();},
                2=>{delete_http_session(&f.state.nero_home,"native-one").unwrap();nero_agent::session_scope::create_http_session(&f.state.nero_home,"native-one","Replacement",None).unwrap();},
                _=>{let _=body(&f.app,get("/native/chat/native-two")).await;},
            }
            let(status,page)=body(&f.app,get("/native/chat/native-one")).await;
            assert_eq!(status,StatusCode::OK);assert!(!page.contains("Local skill candidates (metadata only)")&&!page.contains("name=\"roster_selection\""));
            assert_eq!(body(&f.app,post_model(select,ORIGIN,&[("agent_id",&ready),("skill_id","review/advisory")])).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&ready),("context","scope:agent-project"),("action","review"),("skill_id","review/advisory"),("roster_selection","review/advisory"),("question","stale selection")])).await.0,StatusCode::CONFLICT);
            assert_eq!(f.model.count(),0);
        }
    }
    #[tokio::test]
    async fn scoped_agent_actual_native_http_two_tool_reviews_and_visible_history(){
        let(f,project)=history_preference_listener().await;let _other=prepare_scoped_web_fixture(&f,&project);
        let before=rows(&f,"native-one");let query="/native/chat/native-one";
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/prepare",ORIGIN,&[])).await.0,StatusCode::SEE_OTHER);
        let(_,ready_page)=body(&f.app,get(query)).await;
        assert!(ready_page.contains("scope-history:agent-project")&&ready_page.contains("scope:agent-project"));
        assert_eq!(ready_page.matches("name=\"question\"").count(),1);
        let ready=agent_token(&ready_page,"/native/chat/native-one/agent/compose","agent_id");
        let token=open_scoped_web_review(&f,&ready,"scope-history:agent-project").await;
        let(_,review)=body(&f.app,get(query)).await;
        assert!(review.contains("visible previous answer")&&review.contains("Full reviewed conversation history"));
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/history-decision",ORIGIN,&[("agent_id",&token),("decision","approve_history")])).await.0,StatusCode::CONFLICT);
        start_scoped_web(&f,&token).await;
        let first=scoped_tool_page(&f,"SCOPED_WEB_SKILL_BODY").await;
        assert!(first.contains("Review exact tool content")&&first.contains("&lt;sample&gt;")&&!first.contains("<sample>"));
        assert!(!first.contains("SCOPED_WEB_SOURCE_BODY"));
        assert_eq!(f.model.count(),1);assert_eq!(rows(&f,"native-one"),before);
        let path="/native/chat/native-one/agent/scoped-tool-decision";
        let one=agent_token(&first,path,"review_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/decide",ORIGIN,&[("agent_id",&token),("review_id",&one),("decision","approve_project_counts")])).await.0,StatusCode::CONFLICT);
        let fields=[("agent_id",token.as_str()),("review_id",one.as_str()),("decision","approve_scoped_content")];
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model("/native/chat/native-two/agent/scoped-tool-decision",ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
        let second=scoped_tool_page(&f,"SCOPED_WEB_SOURCE_BODY").await;
        assert!(second.contains("fixture.rs")&&second.contains("&lt;sample&gt;")&&!second.contains("SCOPED_WEB_SKILL_BODY"));
        assert_eq!(f.model.count(),2);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        let two=agent_token(&second,path,"review_id");assert_ne!(one,two);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&two),("decision","approve_scoped_content")])).await.0,StatusCode::SEE_OTHER);
        let saved=wait_native_agent(&f,query,"Agent reply saved to this conversation.").await;
        assert!(saved.contains("Scoped review: verify owner guard; tests not run.")&&!saved.contains("SCOPED_WEB_SOURCE_BODY")&&!saved.contains("SCOPED_WEB_SKILL_BODY"));
        let after=rows(&f,"native-one");assert_eq!(after.len(),before.len()+6);assert_eq!(&after[..before.len()],before.as_slice());
        assert!(after.iter().all(|r|r.2.as_deref().is_none_or(|s|!s.contains("SCOPED_WEB_SOURCE_BODY")&&!s.contains("SCOPED_WEB_SKILL_BODY"))));
        assert_eq!(f.model.count(),3);
        let requests=f.model.requests.lock().unwrap();
        let first=requests[0].1["messages"].as_array().unwrap();
        assert_eq!(first[1]["content"],"visible question");assert_eq!(first[2]["content"],"visible previous answer");
        assert!(requests.iter().all(|(auth,_)|auth.is_none()));drop(requests);
        let saved_key=agent_token(&saved,"/native/chat/native-one/agent/compose","agent_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&saved_key),("context","history"),("action","review"),("question","Next question")])).await.0,StatusCode::SEE_OTHER);
        let(_,next)=body(&f.app,get(query)).await;
        assert!(next.contains("Scoped review: verify owner guard; tests not run.")&&!next.contains("SCOPED_WEB_SOURCE_BODY")&&!next.contains("SCOPED_WEB_SKILL_BODY"));
        assert_eq!(f.model.count(),3);
    }

    #[tokio::test]
    async fn scoped_agent_actual_http_composes_selected_memory_history_skill_and_file(){
        for target in ["memory","user"]{
            let(f,project)=history_preference_listener().await;
            let _other=prepare_scoped_web_fixture(&f,&project);
            let _private=memory_context_fixture(&f);
            let before=rows(&f,"native-one");
            let query="/native/chat/native-one";
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/prepare",ORIGIN,&[])).await.0,StatusCode::SEE_OTHER);
            let(_,ready_page)=body(&f.app,get(query)).await;
            assert!(ready_page.contains("name=\"memory_context\"")&&ready_page.contains("scope-history:agent-project"));
            assert!(!ready_page.contains(MEMORY_NOTES)&&!ready_page.contains(USER_NOTES));
            let ready=agent_token(&ready_page,"/native/chat/native-one/agent/compose","agent_id");
            let question=format!("Composite memory selection {target}");
            let fields=[("agent_id",ready.as_str()),("context","scope-history:agent-project"),("action","review"),("skill_id","review/advisory"),("question",question.as_str()),("memory_context",target)];
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
            let(status,page)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
            let (selected,other)=if target=="memory"{(MEMORY_NOTES,USER_NOTES)}else{(USER_NOTES,MEMORY_NOTES)};
            assert!(page.contains("Full reviewed scoped persistent notes")&&page.contains(selected)&&page.contains("visible previous answer")&&page.contains(&question));
            assert!(!page.contains(other)&&!page.contains("PRIVATE_OTHER_PROFILE_MEMORY")&&!page.contains("SCOPED_WEB_SKILL_BODY")&&!page.contains("SCOPED_WEB_SOURCE_BODY"));
            assert_eq!(f.model.count(),0);
            let token=agent_token(&page,"/native/chat/native-one/agent/scoped-decision","agent_id");
            start_scoped_web(&f,&token).await;
            let path="/native/chat/native-one/agent/scoped-tool-decision";
            for (i,marker) in ["SCOPED_WEB_SKILL_BODY","SCOPED_WEB_SOURCE_BODY"].iter().enumerate(){
                let tool=scoped_tool_page(&f,marker).await;
                assert!(!tool.contains(selected)&&!tool.contains(other));
                assert_eq!(f.model.count(),i+1);
                assert_eq!(rows(&f,"native-one"),before);
                let review_id=agent_token(&tool,path,"review_id");
                assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&review_id),("decision","approve_scoped_content")])).await.0,StatusCode::SEE_OTHER);
            }
            let saved=wait_native_agent(&f,query,"Agent reply saved to this conversation.").await;
            assert!(!saved.contains(selected)&&!saved.contains(other));
            assert_eq!(f.model.count(),3);
            let after=rows(&f,"native-one");assert_eq!(after.len(),before.len()+6);
            assert_eq!(&after[..before.len()],before.as_slice());
            assert!(after.iter().all(|r|r.2.as_deref().is_none_or(|s|!s.contains(selected)&&!s.contains(other))));
            use nero_config::curated_memory::{CuratedMemory,Target};
            let memory=CuratedMemory::new(f.state.nero_home.clone());
            assert_eq!(memory.reviewed_snapshot(Target::Memory).unwrap().body(),MEMORY_NOTES);
            assert_eq!(memory.reviewed_snapshot(Target::User).unwrap().body(),USER_NOTES);
        }
    }
    const WEB_WRITE_ENTRY:&str="Use verified owner access evidence in future.";
    async fn open_memory_write_web(f:&Fixture)->(String,String){
        let ready=prepare_native_agent(f,"/native/chat/native-one",&[]).await;
        let path="/native/chat/native-one/agent/compose";
        let base=[("agent_id",ready.as_str()),("context","scope:agent-project"),("action","review"),("skill_id","review/advisory"),("question","Review owner guard and propose one note"),("memory_write","memory")];
        let mut wrong=base.to_vec();wrong.push(("memory_context","memory"));
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&wrong)).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&base)).await.0,StatusCode::SEE_OTHER);
        let(_,page)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(page.contains("One proposed addition only")&&!page.contains(MEMORY_NOTES)&&!page.contains(WEB_WRITE_ENTRY));
        let token=agent_token(&page,"/native/chat/native-one/agent/scoped-decision","agent_id");
        assert_eq!(f.model.count(),0);
        start_scoped_web(f,&token).await;
        let read="/native/chat/native-one/agent/scoped-tool-decision";
        for marker in ["SCOPED_WEB_SKILL_BODY","SCOPED_WEB_SOURCE_BODY"]{
            let tool=scoped_tool_page(f,marker).await;
            let review_id=agent_token(&tool,read,"review_id");
            assert_eq!(body(&f.app,post_model(read,ORIGIN,&[("agent_id",&token),("review_id",&review_id),("decision","approve_scoped_content")])).await.0,StatusCode::SEE_OTHER);
        }
        let write=wait_native_agent(f,"/native/chat/native-one","Review exact persistent note addition").await;
        assert!(write.contains(WEB_WRITE_ENTRY)&&!write.contains(MEMORY_NOTES));
        let review=agent_token(&write,"/native/chat/native-one/agent/scoped-memory-write-decision","review_id");
        assert_eq!(f.model.count(),3);
        (token,review)
    }
    #[tokio::test]
    async fn scoped_memory_write_actual_http_receipt_and_partial_navigation(){
        use nero_config::curated_memory::{CuratedMemory,Target};
        for mode in [19,20,21]{
            let(f,project)=reviewed_agent_listener().await;let _other=prepare_scoped_web_fixture(&f,&project);let _private=memory_context_fixture(&f);
            f.model.mode.store(mode,Ordering::SeqCst);
            let before=rows(&f,"native-one");
            let memory=CuratedMemory::new(f.state.nero_home.clone());
            let(token,review)=open_memory_write_web(&f).await;
            assert_eq!(memory.reviewed_snapshot(Target::Memory).unwrap().body(),MEMORY_NOTES);
            let fields=[("agent_id",token.as_str()),("review_id",review.as_str()),("decision","approve_memory_add")];
            let path="/native/chat/native-one/agent/scoped-memory-write-decision";
            assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/scoped-tool-decision",ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_model("/native/chat/native-two/agent/scoped-memory-write-decision",ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            if mode==21{
                let deadline=std::time::Instant::now()+Duration::from_secs(5);
                while f.model.count()!=4{assert!(std::time::Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(10)).await;}
                let _=body(&f.app,get("/native/chat/native-two")).await;
                f.model.release.notify_one();
            }else{let _=wait_native_agent(&f,"/native/chat/native-one","Persistent note addition saved.").await;}
            let page=wait_native_agent(&f,"/native/chat/native-two","Persistent note addition saved.").await;
            assert_eq!(page.contains("Chat completion confirmed."),mode==19);
            assert_eq!(page.contains("Chat completion not confirmed."),mode!=19);
            assert!(!page.contains(WEB_WRITE_ENTRY)&&!page.contains(MEMORY_NOTES));
            assert_eq!(memory.reviewed_snapshot(Target::User).unwrap().body(),USER_NOTES);
            assert!(memory.reviewed_snapshot(Target::Memory).unwrap().body().contains(WEB_WRITE_ENTRY));
            assert_eq!(f.model.count(),4);
            let after=rows(&f,"native-one");
            if mode==19{assert!(after.len()>before.len());assert!(after.iter().all(|r|r.2.as_deref().is_none_or(|s|!s.contains(WEB_WRITE_ENTRY))));}
            else{assert_eq!(after,before);}
            let ack="/native/chat/native-two/agent/memory-receipt-ack";
            let receipt=agent_token(&page,ack,"receipt_id");
            let fields=[("receipt_id",receipt.as_str())];
            let ready=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&ready),("context","scope:agent-project"),("action","review"),("skill_id","review/advisory"),("question","A further addition"),("memory_write","memory")])).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_model(ack,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
            assert_eq!(body(&f.app,post_model(ack,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
            assert_eq!(body(&f.app,post_model(ack,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            let(_,page)=body(&f.app,get("/native/chat/native-two")).await;
            assert!(!page.contains("Persistent note operation receipt"));
        }
    }
    #[tokio::test]
    async fn scoped_memory_write_actual_http_deny_stale_and_cancel_no_publication(){
        use nero_config::curated_memory::{CuratedMemory,Target,Edit};
        for mode in 0..3{
            let(f,project)=reviewed_agent_listener().await;let _other=prepare_scoped_web_fixture(&f,&project);let _private=memory_context_fixture(&f);
            f.model.mode.store(19,Ordering::SeqCst);
            let before=rows(&f,"native-one");let(token,review)=open_memory_write_web(&f).await;
            let memory=CuratedMemory::new(f.state.nero_home.clone());
            let path="/native/chat/native-one/agent/scoped-memory-write-decision";
            match mode{
                0=>assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&review),("decision","deny_memory_add")])).await.0,StatusCode::SEE_OTHER),
                1=>{memory.edit(Target::Memory,Edit::Add("Changed while proposed")).unwrap();assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&review),("decision","approve_memory_add")])).await.0,StatusCode::CONFLICT);},
                _=>{let _=body(&f.app,get("/native/chat/native-two")).await;},
            }
            let page=wait_native_agent(&f,"/native/chat/native-two","No persistent note addition was published.").await;
            assert!(!page.contains(WEB_WRITE_ENTRY)&&page.contains("Chat completion not confirmed."));
            assert!(!memory.reviewed_snapshot(Target::Memory).unwrap().body().contains(WEB_WRITE_ENTRY));
            assert_eq!(f.model.count(),3);assert_eq!(rows(&f,"native-one"),before);
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&review),("decision","approve_memory_add")])).await.0,StatusCode::CONFLICT);
        }
    }

    #[tokio::test]
    async fn scoped_agent_actual_http_selected_memory_replacement_or_change_refuses_relay(){
        use nero_config::curated_memory::{CuratedMemory,Target,Edit};
        use std::os::unix::fs::PermissionsExt;
        for mode in 0..3{
            let(f,project)=reviewed_agent_listener().await;
            let _other=prepare_scoped_web_fixture(&f,&project);
            let _private=memory_context_fixture(&f);
            let before=rows(&f,"native-one");
            let ready=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
            let path="/native/chat/native-one/agent/compose";
            // A selected memory target is never accepted outside scoped review.
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&ready),("context","none"),("action","send"),("question","Wrong mode"),("memory_context","memory")])).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&ready),("context","scope:agent-project"),("action","review"),("question","Review owner guard"),("skill_id","review/advisory"),("memory_context","memory")])).await.0,StatusCode::SEE_OTHER);
            let(_,page)=body(&f.app,get("/native/chat/native-one")).await;
            let token=agent_token(&page,"/native/chat/native-one/agent/scoped-decision","agent_id");
            if mode==2{
                start_scoped_web(&f,&token).await;
                let first=scoped_tool_page(&f,"SCOPED_WEB_SKILL_BODY").await;
                let path="/native/chat/native-one/agent/scoped-tool-decision";
                let review_id=agent_token(&first,path,"review_id");
                CuratedMemory::new(f.state.nero_home.clone()).edit(Target::Memory,Edit::Add("Changed during tool review")).unwrap();
                let(_,page)=body(&f.app,get("/native/chat/native-one")).await;
                assert!(!page.contains("SCOPED_WEB_SKILL_BODY"));
                assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&review_id),("decision","approve_scoped_content")])).await.0,StatusCode::CONFLICT);
                let _=wait_native_agent(&f,"/native/chat/native-one","Agent turn did not report a completed save").await;
                assert_eq!(f.model.count(),1);
            }else{
                if mode==0{
                    let memory=f.state.nero_home.join("memories/MEMORY.md");
                    let replacement=f.state.nero_home.join("memories/replacement.tmp");
                    std::fs::write(&replacement,std::fs::read(&memory).unwrap()).unwrap();
                    std::fs::set_permissions(&replacement,std::fs::Permissions::from_mode(0o600)).unwrap();
                    std::fs::rename(&replacement,&memory).unwrap();
                }else{CuratedMemory::new(f.state.nero_home.clone()).edit(Target::Memory,Edit::Add("Changed before start")).unwrap();}
                let(_,page)=body(&f.app,get("/native/chat/native-one")).await;
                assert!(!page.contains("Full reviewed scoped persistent notes")&&!page.contains(MEMORY_NOTES));
                assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/scoped-decision",ORIGIN,&[("agent_id",&token),("decision","approve_scoped")])).await.0,StatusCode::CONFLICT);
                assert_eq!(f.model.count(),0);
            }
            assert_eq!(rows(&f,"native-one"),before);
        }
    }
    #[tokio::test]
    async fn scoped_agent_actual_http_stale_ready_history_off_initial_deny(){
        let(f,project)=reviewed_agent_listener().await;let _other=prepare_scoped_web_fixture(&f,&project);
        let ready=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
        let(_,page)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(page.contains("scope:agent-project")&&!page.contains("scope-history:agent-project"));
        let path="/native/chat/native-one/agent/compose";
        let fields=[("agent_id",ready.as_str()),("context","scope-history:agent-project"),("action","review"),("skill_id","review/advisory"),("question","Refuse history when off")];
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        rename_http_session(&f.state.nero_home,"native-one","Changed title").unwrap();
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&ready),("context","scope:agent-project"),("action","review"),("skill_id","review/advisory"),("question","Stale Ready")])).await.0,StatusCode::CONFLICT);
        let ready=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
        let token=open_scoped_web_review(&f,&ready,"scope:agent-project").await;
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/scoped-decision",ORIGIN,&[("agent_id",&token),("decision","deny_scoped")])).await.0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),0);
    }

    #[tokio::test]
    async fn scoped_agent_actual_http_body_denial_stale_change_and_navigation_stop(){
        for mode in 0..4{
            let(f,project)=reviewed_agent_listener().await;let _other=prepare_scoped_web_fixture(&f,&project);
            let before=rows(&f,"native-one");
            let ready=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
            let token=open_scoped_web_review(&f,&ready,"scope:agent-project").await;
            start_scoped_web(&f,&token).await;
            let first=scoped_tool_page(&f,"SCOPED_WEB_SKILL_BODY").await;
            let path="/native/chat/native-one/agent/scoped-tool-decision";
            let one=agent_token(&first,path,"review_id");
            let forged=body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&one),("decision","approve_scoped_content"),("body","forged")])).await.0;
            assert!(forged.is_client_error());assert_eq!(f.model.count(),1);
            match mode{
                0=>{assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&one),("decision","deny_scoped_content")])).await.0,StatusCode::SEE_OTHER);},
                1=>{
                    write_advisory_skill(&f,"# Changed synthetic skill");
                    let(_,page)=body(&f.app,get("/native/chat/native-one")).await;
                    assert!(!page.contains("SCOPED_WEB_SKILL_BODY"));
                    assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&one),("decision","approve_scoped_content")])).await.0,StatusCode::CONFLICT);
                },
                2=>{
                    let(_,page)=body(&f.app,get("/native/chat/native-two")).await;assert!(!page.contains("SCOPED_WEB_SKILL_BODY"));
                    assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&one),("decision","approve_scoped_content")])).await.0,StatusCode::CONFLICT);
                },
                _=>{
                    assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&one),("decision","approve_scoped_content")])).await.0,StatusCode::SEE_OTHER);
                    let second=scoped_tool_page(&f,"SCOPED_WEB_SOURCE_BODY").await;
                    let two=agent_token(&second,path,"review_id");
                    std::fs::write(project.path().join("fixture.rs"),"Changed synthetic source").unwrap();
                    let(_,page)=body(&f.app,get("/native/chat/native-one")).await;
                    assert!(!page.contains("SCOPED_WEB_SOURCE_BODY"));
                    assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&token),("review_id",&two),("decision","approve_scoped_content")])).await.0,StatusCode::CONFLICT);
                }
            }
            let deadline=std::time::Instant::now()+Duration::from_secs(7);
            loop{
                let(status,page)=body(&f.app,get("/native/chat/native-one")).await;
                if status==StatusCode::OK&&(page.contains("Agent turn did not report a completed save")||page.contains("/native/chat/native-one/send")){break;}
                assert!(std::time::Instant::now()<deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(f.model.count(),if mode==3{2}else{1});assert_eq!(rows(&f,"native-one"),before);
        }
    }
    #[tokio::test]
    async fn reviewed_history_actual_native_http_continue_same_composer_and_policy(){
        let(f,_project)=history_preference_listener().await;let before=rows(&f,"native-one");
        let query="/native/chat/native-one";
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/prepare",ORIGIN,&[])).await.0,StatusCode::SEE_OTHER);
        let(_,mut page)=body(&f.app,get(query)).await;
        for turn in 0..2{
            assert!(page.contains("value=\"history\" selected")&&page.contains("value=\"none\"")&&!page.contains("/native/chat/native-one/send"));
            assert_eq!(page.matches("name=\"question\"").count(),1);
            let key=agent_token(&page,"/native/chat/native-one/agent/compose","agent_id");
            let question=format!("Follow-up {turn}");
            let fields=[("agent_id",key.as_str()),("context","history"),("action","review"),("question",question.as_str())];
            let path="/native/chat/native-one/agent/compose";
            assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&[("agent_id",&key),("context","history"),("action","send"),("question",&question)])).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
            let(status,review)=body(&f.app,get(query)).await;assert_eq!(status,StatusCode::OK);
            assert!(review.contains("Review exact conversation history and question")&&review.contains("visible previous answer")&&review.contains(&question)&&review.contains("custom:fixture-model"));
            assert!(!review.contains("SYNTHETIC_SYSTEM_PRIVATE")&&!review.contains("SYNTHETIC_TOOL_PRIVATE"));
            assert_eq!(f.model.count(),turn);
            let token=agent_token(&review,"/native/chat/native-one/agent/history-decision","agent_id");assert_ne!(token,key);
            let path="/native/chat/native-one/agent/history-decision";
            let fields=[("agent_id",token.as_str()),("decision","approve_history")];
            assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
            assert_eq!(body(&f.app,post_model("/native/chat/native-two/agent/history-decision",ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
            page=wait_native_agent(&f,query,"Agent reply saved to this conversation.").await;
            assert!(!page.contains("Full reviewed conversation history"));assert_eq!(f.model.count(),turn+1);
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        }
        let after=rows(&f,"native-one");assert_eq!(after.len(),before.len()+4);assert_eq!(&after[..before.len()],before.as_slice());
        let calls=f.model.requests.lock().unwrap();
        let messages=calls[1].1["messages"].as_array().unwrap();
        assert_eq!(messages.len(),6);assert_eq!(messages[1]["content"],"visible question");assert_eq!(messages[2]["content"],"visible previous answer");
        assert_eq!(messages[3]["content"],"Follow-up 0");assert_eq!(messages[5]["content"],"Follow-up 1");
        assert!(!calls[1].1.to_string().contains("SYNTHETIC_SYSTEM_PRIVATE"));drop(calls);
        let key=agent_token(&page,"/native/chat/native-one/agent/compose","agent_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&key),("context","history"),("action","review"),("question","Denied question")])).await.0,StatusCode::SEE_OTHER);
        let(_,review)=body(&f.app,get(query)).await;
        let token=agent_token(&review,"/native/chat/native-one/agent/history-decision","agent_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/history-decision",ORIGIN,&[("agent_id",&token),("decision","deny_history")])).await.0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),2);assert_eq!(rows(&f,"native-one"),after);
        let(_,settings)=body(&f.app,get("/native/settings/model")).await;let intent=model_token(&settings,"history_intent");
        let(status,review)=body(&f.app,post_model("/native/settings/model/history-review",ORIGIN,&[("history_intent",&intent),("history_action","disable")])).await;
        assert_eq!(status,StatusCode::OK);let token=model_token(&review,"model_save_token");
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await.0,StatusCode::OK);
        assert_eq!(nero_config::local_model_setup::history_mode_status(&f.state.nero_home),Some(false));assert_eq!(f.model.count(),2);
    }

    #[tokio::test]
    async fn reviewed_history_actual_native_http_stale_ready_or_saved_conversion_refuses_replacement(){
        for saved in [false,true]{
            let(f,_project)=history_preference_listener().await;let query="/native/chat/native-one";
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/prepare",ORIGIN,&[])).await.0,StatusCode::SEE_OTHER);
            let(_,mut page)=body(&f.app,get(query)).await;
            if saved{
                let key=agent_token(&page,"/native/chat/native-one/agent/compose","agent_id");
                assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&key),("context","history"),("action","review"),("question","Initial exact history")])).await.0,StatusCode::SEE_OTHER);
                let(_,review)=body(&f.app,get(query)).await;let token=agent_token(&review,"/native/chat/native-one/agent/history-decision","agent_id");
                assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/history-decision",ORIGIN,&[("agent_id",&token),("decision","approve_history")])).await.0,StatusCode::SEE_OTHER);
                page=wait_native_agent(&f,query,"Agent reply saved to this conversation.").await;
            }
            let action=page.split_once("class=\"agent-composer-actions\"").unwrap().1;
            assert!(action.find("value=\"review\"").unwrap()<action.find("value=\"send\"").unwrap());
            let token=agent_token(&page,"/native/chat/native-one/agent/compose","agent_id");
            let sent=f.model.count();let home=&f.state.nero_home;
            nero_agent::session_scope::delete_http_session(home,"native-one").unwrap();
            nero_agent::session_scope::create_http_session(home,"native-one","Replacement",None).unwrap();
            let snapshot=nero_agent::session_scope::snapshot_http_session(home,"native-one").unwrap();
            nero_agent::session_scope::append_http_turn(home,"native-one",&snapshot.identity,&snapshot.revision,"Replacement question","Replacement answer",None).unwrap();
            // Submit stale old Ready/Saved token directly before the browser
            // has a chance to refresh or invalidate its projected state.
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&token),("context","history"),("action","review"),("question","Original unsent question")])).await.0,StatusCode::CONFLICT);
            let(_,page)=body(&f.app,get(query)).await;
            assert!(!page.contains("Full reviewed conversation history")&&!page.contains("Original unsent question"));
            assert_eq!(f.model.count(),sent);assert_eq!(rows(&f,"native-one").len(),2);
        }
    }

    #[tokio::test]
    async fn reviewed_history_actual_native_http_stale_snapshot_refuses_projection(){
        let(f,_project)=history_preference_listener().await;
        let query="/native/chat/native-one";
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/prepare",ORIGIN,&[])).await.0,StatusCode::SEE_OTHER);
        let(_,page)=body(&f.app,get(query)).await;let key=agent_token(&page,"/native/chat/native-one/agent/compose","agent_id");
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&[("agent_id",&key),("context","history"),("action","review"),("question","Stale question")])).await.0,StatusCode::SEE_OTHER);
        let(_,page)=body(&f.app,get(query)).await;let token=agent_token(&page,"/native/chat/native-one/agent/history-decision","agent_id");
        let home=&f.state.nero_home;
        nero_agent::session_scope::delete_http_session(home,"native-one").unwrap();
        nero_agent::session_scope::create_http_session(home,"native-one","Replacement",None).unwrap();
        let(_,page)=body(&f.app,get(query)).await;assert!(!page.contains("Full reviewed conversation history")&&!page.contains("Stale question")&&!page.contains(&token));
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/history-decision",ORIGIN,&[("agent_id",&token),("decision","approve_history")])).await.0,StatusCode::CONFLICT);
        assert_eq!(f.model.count(),0);assert!(rows(&f,"native-one").is_empty());
    }

    #[tokio::test]
    async fn compact_agent_composer_rejects_mixed_actions_before_consuming_exact_ready(){
        let(f,_project)=reviewed_agent_listener().await;
        let _other=memory_context_fixture(&f);
        write_advisory_skill(&f,ADVISORY_SKILL);
        let before=rows(&f,"native-one");
        let token=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
        let path="/native/chat/native-one/agent/compose";
        // Neither a hidden leftover field nor the wrong named button can
        // change ordinary sending into a context grant (or vice versa).
        for (action,context,skill) in [
            ("send","skill","review/advisory"),("send","memory",""),("review","none",""),
            ("review","user","review/advisory"),("send","none","review/advisory"),
            ("review","skill",""),("review","project:../other",""),("review","unknown",""),
        ]{
            let fields=[("agent_id",token.as_str()),("question","Question"),("context",context),("action",action),("skill_id",skill)];
            assert_eq!(body(&f.app,post_model(path,ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        }
        let mixed=[("agent_id",token.as_str()),("question","Question"),("context","memory"),("action","review"),("project_id","agent-project")];
        assert!(body(&f.app,post_model(path,ORIGIN,&mixed)).await.0.is_client_error());
        let valid=[("agent_id",token.as_str()),("question",MEMORY_QUESTION),("context","user"),("action","review"),("skill_id","")];
        assert_eq!(body(&f.app,post_model(path,Some("http://wrong.local"),&valid)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model("/native/chat/native-two/agent/compose",ORIGIN,&valid)).await.0,StatusCode::CONFLICT);
        assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&valid)).await.0,StatusCode::SEE_OTHER);
        let(_,html)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(html.contains(USER_NOTES)&&!html.contains(MEMORY_NOTES)&&!html.contains(ADVISORY_SKILL));
        let review=agent_token(&html,"/native/chat/native-one/agent/memory-context-decision","agent_id");
        assert_ne!(review,token);assert_eq!(f.model.count(),0);
        assert_eq!(body(&f.app,post_model(path,ORIGIN,&valid)).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/memory-context-decision",ORIGIN,&[("agent_id",&review),("decision","deny_memory_context")])).await.0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before);
    }
    #[tokio::test]
    async fn compact_agent_composer_refuses_old_ready_during_other_session_utc_claim(){
        let(f,_project)=both_native_modes(true).await;
        let token=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
        let(status,page)=body(&f.app,get("/native/chat/native-two/utc")).await;
        assert_eq!(status,StatusCode::OK);
        let utc_token=agent_token(&page,"/native/chat/native-two/utc/start","start_id");let cancel_id=utc_token.clone();
        let app=f.app.clone();let pending=tokio::spawn(async move{body(&app,post_model("/native/chat/native-two/utc/start",ORIGIN,&[("start_id",&utc_token)])).await});
        tokio::time::timeout(Duration::from_secs(5),f.model.started.notified()).await.unwrap();
        let fields=[("agent_id",token.as_str()),("question","Stale question"),("context","none"),("action","send")];
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&fields)).await.0,StatusCode::CONFLICT);
        assert_eq!(f.model.count(),1);
        f.model.release.notify_one();
        let(status,_)=tokio::time::timeout(Duration::from_secs(5),pending).await.unwrap().unwrap();
        assert_eq!(status,StatusCode::OK);
        assert_eq!(body(&f.app,post_model("/native/chat/native-two/utc/cancel",ORIGIN,&[("start_id",&cancel_id)])).await.0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),1);
    }
    async fn both_native_modes(block_utc:bool)->(Fixture,tempfile::TempDir){
        let(mut f,project)=reviewed_agent_listener().await;
        let mut config=(*f.state.config).clone();
        config.native_utc_pilot=true;config.native_utc_reply_pilot=true;
        nero_config::private_file::write_private_file(&f.state.nero_home.join("config.yaml"),serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
        let state=HttpServerState::build_for_listener(config).await.unwrap();
        f.app=nero_server::router(state.clone());f.state=state;
        f.model.mode.store(if block_utc{15}else{16},Ordering::SeqCst);
        (f,project)
    }
    #[tokio::test]
    async fn reviewed_agent_mode_admission_refuses_prepare_while_cancelled_utc_claim_is_still_owned(){
        // Current-thread runtime is intentional: the blocked UTC request
        // cannot observe its cancel flag until the synchronous prepare
        // handler has checked actual retained phase/claim and returned.
        let(f,_project)=both_native_modes(true).await;
        let before_one=rows(&f,"native-one");let before_two=rows(&f,"native-two");
        let(status,page)=body(&f.app,get("/native/chat/native-two/utc")).await;
        assert_eq!(status,StatusCode::OK);
        let token=agent_token(&page,"/native/chat/native-two/utc/start","start_id");
        let app=f.app.clone();
        let pending=tokio::spawn(async move{body(&app,post_model("/native/chat/native-two/utc/start",ORIGIN,&[("start_id",&token)])).await});
        tokio::time::timeout(Duration::from_secs(5),f.model.started.notified()).await.unwrap();
        assert_eq!(f.model.count(),1);
        let (status,refused)=body(&f.app,post_model("/native/chat/native-one/agent/prepare",ORIGIN,&[])).await;
        assert_eq!(status,StatusCode::CONFLICT);assert!(refused.contains("previous native"));
        assert_eq!(f.model.count(),1);
        let returned=tokio::time::timeout(Duration::from_secs(5),pending).await.unwrap().unwrap();
        assert_eq!(returned.0,StatusCode::CONFLICT);
        f.model.release.notify_one();
        let token=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
        assert_eq!(f.model.count(),1);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/exit",ORIGIN,&[("agent_id",&token)])).await.0,StatusCode::SEE_OTHER);
        assert_eq!(rows(&f,"native-one"),before_one);assert_eq!(rows(&f,"native-two"),before_two);
    }
    #[tokio::test]
    async fn reviewed_agent_mode_admission_refuses_old_other_session_utc_start_and_reply_continuations(){
        let(f,_project)=both_native_modes(false).await;
        let before_one=rows(&f,"native-one");let before_two=rows(&f,"native-two");
        let (status,capture_page)=body(&f.app,get("/native/chat/native-two/utc")).await;
        assert_eq!(status,StatusCode::OK);
        let old_start=agent_token(&capture_page,"/native/chat/native-two/utc/start","start_id");
        let (status,reply_page)=body(&f.app,get("/native/chat/native-two/utc/reply")).await;
        assert_eq!(status,StatusCode::OK);
        let reply_start=agent_token(&reply_page,"/native/chat/native-two/utc/reply/start","start_id");
        let (status,review)=body(&f.app,post_model("/native/chat/native-two/utc/reply/start",ORIGIN,&[("start_id",&reply_start)])).await;
        assert_eq!(status,StatusCode::OK);assert_eq!(f.model.count(),1);
        let reply_clock=agent_token(&review,"/native/chat/native-two/utc/reply/capture","review_id");
        let (status,forward)=body(&f.app,post_model("/native/chat/native-two/utc/reply/capture",ORIGIN,&[("review_id",&reply_clock),("decision","capture_for_optional_reply")])).await;
        assert_eq!(status,StatusCode::OK);
        let reply_forward=agent_token(&forward,"/native/chat/native-two/utc/reply/forward","forward_id");
        assert_eq!(f.model.count(),1);
        // Prepared captured clock cancellation releases its retained claim;
        // only then may the owner select and start the other session's agent.
        let token=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/start",ORIGIN,&[("agent_id",&token),("question","Review counts")])).await.0,StatusCode::SEE_OTHER);
        let agent_review=wait_native_agent(&f,"/native/chat/native-one","Approve reading and sending project counts").await;
        let review_id=agent_token(&agent_review,"/native/chat/native-one/agent/decide","review_id");
        assert_eq!(f.model.count(),2);
        for (url,fields) in [
            ("/native/chat/native-two/utc/start",vec![("start_id",old_start.as_str())]),
            ("/native/chat/native-two/utc/reply/start",vec![("start_id",reply_start.as_str())]),
            ("/native/chat/native-two/utc/reply/capture",vec![("review_id",reply_clock.as_str()),("decision","capture_for_optional_reply")]),
            ("/native/chat/native-two/utc/reply/forward",vec![("forward_id",reply_forward.as_str()),("decision","approve_forward")]),
        ] {
            let (status,message)=body(&f.app,post_model(url,ORIGIN,&fields)).await;
            assert_eq!(status,StatusCode::CONFLICT);assert!(message.contains("previous native"));
        }
        assert_eq!(f.model.count(),2);
        // Same-conversation Settings is an explicit exit, even though the
        // sidebar selection did not change. A stale approval cannot run.
        let _=body(&f.app,get("/native/chat/native-one/settings")).await;
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/decide",ORIGIN,&[("agent_id",&token),("review_id",&review_id),("decision","approve_project_counts")])).await.0,StatusCode::CONFLICT);
        wait_native_agent(&f,"/native/chat/native-one","/native/chat/native-one/send").await;
        assert_eq!(f.model.count(),2);assert_eq!(rows(&f,"native-one"),before_one);assert_eq!(rows(&f,"native-two"),before_two);
    }
    #[tokio::test]
    async fn reviewed_agent_mode_admission_utc_navigation_waits_for_reviewed_worker(){
        let(f,_project)=both_native_modes(false).await;
        let before=rows(&f,"native-one");
        let token=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/start",ORIGIN,&[("agent_id",&token),("question","Review counts")])).await.0,StatusCode::SEE_OTHER);
        wait_native_agent(&f,"/native/chat/native-one","Approve reading and sending project counts").await;
        let (status,page)=body(&f.app,get("/native/chat/native-two/utc")).await;
        assert!(matches!(status,StatusCode::OK|StatusCode::CONFLICT));
        // The worker can finish quickly on a separate thread. A new UTC
        // intent may appear only once its actual native claim has gone.
        if status==StatusCode::OK{
            let conn=rusqlite::Connection::open(f.state.nero_home.join("sessions.db")).unwrap();
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get::<_,i64>(0)).unwrap(),0);
            assert!(page.contains("Request UTC proposal"));
        }else{assert!(page.contains("previous native"));}
        assert_eq!(f.model.count(),1);
        wait_native_agent(&f,"/native/chat/native-one","/native/chat/native-one/send").await;
        assert_eq!(rows(&f,"native-one"),before);
    }

    #[tokio::test]
    async fn reviewed_agent_actual_native_http_mode_persists_real_agent_turn_and_preserves_preview(){
        let off=listener_fixture().await;
        let(_,off_page)=body(&off.app,get("/native/chat/native-one")).await;
        assert!(!off_page.contains("/native/chat/native-one/agent/prepare"));
        assert_eq!(body(&off.app,post_model("/native/chat/native-one/agent/prepare",ORIGIN,&[])).await.0,StatusCode::NOT_FOUND);
        let mut keyed=(*off.state.config).clone();keyed.native_reviewed_agent=true;
        nero_config::private_file::write_private_file(&off.state.nero_home.join("config.yaml"),serde_yaml::to_string(&keyed).unwrap().as_bytes()).unwrap();
        let keyed_app=nero_server::router(HttpServerState::build_for_listener(keyed).await.unwrap());
        let(_,keyed_page)=body(&keyed_app,get("/native/chat/native-one")).await;
        assert!(!keyed_page.contains("/native/chat/native-one/agent/prepare"));assert_eq!(off.model.count(),0);
        let(f,_project)=reviewed_agent_listener().await;
        let before=rows(&f,"native-one");
        let id=snapshot_http_session(&f.state.nero_home,"native-one").unwrap().messages.into_iter()
            .find(|m|m.role=="assistant").unwrap().id.to_string();
        let path=format!("/native/chat/native-one?tabs={id}&active={id}");
        let(_,initial)=body(&f.app,get(&path)).await;
        assert!(initial.contains("/native/chat/native-one/send")&&initial.contains("/native/chat/native-one/agent/prepare"));
        let old_text=agent_token(&initial,"/native/chat/native-one/send","ticket");
        assert_eq!(f.model.count(),0);
        let fields=[("tabs",id.as_str()),("active",id.as_str())];
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/prepare",Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        let token=prepare_native_agent(&f,&path,&fields).await;
        assert_eq!(f.model.count(),0);
        let start_fields=[("agent_id",token.as_str()),("question","How many ready projects?"),("context","none"),("action","send"),("skill_id",""),("tabs",id.as_str()),("active",id.as_str())];
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",None,&start_fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/compose",ORIGIN,&start_fields)).await.0,StatusCode::SEE_OTHER);
        let review=wait_native_agent(&f,&path,"Approve reading and sending project counts").await;
        assert_eq!(f.model.count(),1);assert_eq!(rows(&f,"native-one"),before);
        assert!(review.contains("artifact-dock")&&review.contains("workspace-drawer agent-popover")&&!review.contains("PRIVATE_AGENT_PROJECT"));
        let markup=review.split_once("</style></head>").unwrap().1;
        assert!(markup.contains(r#"class="nero-avatar header-avatar avatar-review""#)&&markup.contains("Owner review required")&&!markup.contains(r#"class="nero-avatar header-avatar avatar-working""#));
        let review_id=agent_token(&review,"/native/chat/native-one/agent/decide","review_id");
        let decision=[("agent_id",token.as_str()),("review_id",review_id.as_str()),("decision","approve_project_counts"),("tabs",id.as_str()),("active",id.as_str())];
        assert_eq!(body(&f.app,post_model("/native/chat/native-two/agent/decide",ORIGIN,&decision)).await.0,StatusCode::CONFLICT);
        assert_eq!(body(&f.app,post_text("native-one",&old_text,ORIGIN,"competing old text")).await.0,StatusCode::CONFLICT);
        assert_eq!(f.model.count(),1);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/decide",ORIGIN,&decision)).await.0,StatusCode::SEE_OTHER);
        let saved=wait_native_agent(&f,&path,"Agent reply saved to this conversation").await;
        assert!(saved.contains("One ready project.")&&saved.contains("artifact-dock"));
        let markup=saved.split_once("</style></head>").unwrap().1;
        assert!(!markup.contains(r#"class="nero-avatar header-avatar avatar-review""#)&&!markup.contains(r#"class="nero-avatar header-avatar avatar-working""#));
        let after=rows(&f,"native-one");assert_eq!(after.len(),before.len()+4);assert_eq!(&after[..before.len()],before.as_slice());
        assert_eq!(f.model.count(),2);
        let requests=f.model.requests.lock().unwrap();
        assert!(requests.iter().all(|r|r.0.is_none()));
        assert_eq!(requests[0].1["messages"].as_array().unwrap().len(),2);
        assert_eq!(requests[0].1["messages"][1]["content"],"How many ready projects?");
        assert_eq!(requests[1].1["messages"].as_array().unwrap().len(),4);
        assert_eq!(serde_json::from_str::<Value>(requests[1].1["messages"][3]["content"].as_str().unwrap()).unwrap(),json!({"registered":1,"ready":1,"missing_or_changed":0}));
        assert!(!requests[1].1.to_string().contains("PRIVATE_AGENT_PROJECT")&&!requests[1].1.to_string().contains("SYNTHETIC_SYSTEM_PRIVATE"));
        drop(requests);
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/decide",ORIGIN,&decision)).await.0,StatusCode::CONFLICT);
        let exit=[("agent_id",token.as_str()),("tabs",id.as_str()),("active",id.as_str())];
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/exit",ORIGIN,&exit)).await.0,StatusCode::SEE_OTHER);
        let current=wait_native_agent(&f,&path,"/native/chat/native-one/send").await;
        assert!(current.contains("One ready project.")&&current.contains("artifact-dock"));
    }

    #[tokio::test]
    async fn reviewed_agent_actual_native_http_denial_and_cross_session_navigation_do_not_save(){
        for action in ["deny","switch"]{
            let(f,_project)=reviewed_agent_listener().await;
            let before=rows(&f,"native-one");
            let token=prepare_native_agent(&f,"/native/chat/native-one",&[]).await;
            let fields=[("agent_id",token.as_str()),("question","Review counts")];
            assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/start",ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
            let review=wait_native_agent(&f,"/native/chat/native-one","Approve reading and sending project counts").await;
            let review_id=agent_token(&review,"/native/chat/native-one/agent/decide","review_id");
            if action=="deny"{
                let fields=[("agent_id",token.as_str()),("review_id",review_id.as_str()),("decision","deny")];
                assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/decide",ORIGIN,&fields)).await.0,StatusCode::SEE_OTHER);
                wait_native_agent(&f,"/native/chat/native-one","Agent turn did not report a completed save").await;
                assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/exit",ORIGIN,&[("agent_id",&token)])).await.0,StatusCode::SEE_OTHER);
            }else{
                let _=body(&f.app,get("/native/chat/native-two")).await;
                let stale=[("agent_id",token.as_str()),("review_id",review_id.as_str()),("decision","approve_project_counts")];
                assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/decide",ORIGIN,&stale)).await.0,StatusCode::CONFLICT);
                wait_native_agent(&f,"/native/chat/native-two","/native/chat/native-two/send").await;
            }
            assert_eq!(f.model.count(),1);assert_eq!(rows(&f,"native-one"),before);
        }
    }

    #[tokio::test]
    async fn actual_listener_agent_setting_exact_review_save_restart_enable_disable(){
        let (mut f,_project)=reviewed_agent_listener().await;
        let path=f.state.nero_home.join("config.yaml");
        let mut config=(*f.state.config).clone();config.native_reviewed_agent=false;
        nero_config::private_file::write_private_file(&path,serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
        let state=HttpServerState::build_for_listener(config).await.unwrap();f.app=nero_server::router(state.clone());f.state=state;
        let (_,html)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(!html.contains("/native/chat/native-one/agent/prepare"));
        for (action,enabled) in [("enable",true),("disable",false)]{
            let before=std::fs::read(&path).unwrap();
            let(status,chat)=body(&f.app,get("/native/chat/native-one")).await;
            assert_eq!(status,StatusCode::OK);
            assert!(chat.contains("Text-only mode")&&chat.contains("custom:fixture-model"));
            assert!(!chat.contains("synthetic-not-a-secret"));
            let old_ticket=agent_token(&chat,"/native/chat/native-one/send","ticket");
            let(status,page)=body(&f.app,get("/native/settings/model")).await;
            assert_eq!(status,StatusCode::OK);assert!(page.contains(if enabled{"Review: Enable Agent mode"}else{"Review: Disable Agent mode"}));
            let token=model_token(&page,"agent_intent");
            let fields=[("agent_intent",token.as_str()),("agent_action",action)];
            assert_eq!(body(&f.app,post_model("/native/settings/model/agent-review",Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
            let(status,review)=body(&f.app,post_model("/native/settings/model/agent-review",ORIGIN,&fields)).await;
            assert_eq!(status,StatusCode::OK,"{review}");
            assert!(review.contains("Review exact change")&&review.contains("without prior history")&&review.contains("Successful reviewed turns are saved"));
            assert_eq!(std::fs::read(&path).unwrap(),before);assert_eq!(f.model.count(),0);
            let save=model_token(&review,"model_save_token");
            let(status,receipt)=body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&save)])).await;
            assert_eq!(status,StatusCode::OK,"{receipt}");assert!(receipt.contains("Agent setting saved")&&receipt.contains("Restart the local Nero server"));
            assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&save)])).await.0,StatusCode::CONFLICT);
            assert_eq!(body(&f.app,post_text("native-one",&old_ticket,ORIGIN,"stale setting")).await.0,StatusCode::CONFLICT);
            let(_,blocked)=body(&f.app,get("/native/chat/native-one")).await;
            assert!(!blocked.contains("/native/chat/native-one/agent/prepare")&&!blocked.contains("/native/chat/native-one/send"));
            let mut expected:serde_yaml::Value=serde_yaml::from_slice(&before).unwrap();expected["native_reviewed_agent"]=serde_yaml::Value::Bool(enabled);
            let bytes=std::fs::read(&path).unwrap();let actual:serde_yaml::Value=serde_yaml::from_slice(&bytes).unwrap();assert_eq!(actual,expected);
            let config=serde_yaml::from_slice(&bytes).unwrap();
            let state=HttpServerState::build_for_listener(config).await.unwrap();f.app=nero_server::router(state.clone());f.state=state;
            let(_,fresh)=body(&f.app,get("/native/chat/native-one")).await;
            assert_eq!(fresh.contains("/native/chat/native-one/agent/prepare"),enabled);
            assert!(fresh.contains("/native/chat/native-one/send"));assert_eq!(f.model.count(),0);
        }
    }

    #[tokio::test]
    async fn actual_listener_agent_timing_settings_exact_review_save_stale_clear_and_restart(){
        use nero_config::local_model_setup::{agent_timing_status,AgentTimingMode};
        let(mut f,_project)=reviewed_agent_listener().await;
        select_default_web(&mut f,"agent_default").await;
        let path=f.state.nero_home.join("config.yaml");
        let before=std::fs::read(&path).unwrap();let before_rows=rows(&f,"native-one");
        let (_,chat)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(!chat.contains("name=\"timing_choice\"")&&!chat.contains("name=\"timing_intent\""));
        let old_ticket=model_token(&chat,"default_ticket");
        let(status,page)=body(&f.app,get("/native/settings/model")).await;
        assert_eq!(status,StatusCode::OK);assert!(page.contains("Reviewed Agent response timing")&&page.contains("Saved preference: Standard")&&page.contains("Review Read-only slower"));
        assert!(!page.contains("value=\"standard\""));
        let token=model_token(&page,"timing_intent");
        let review_path="/native/settings/model/timing-review";
        let fields=[("timing_intent",token.as_str()),("timing_choice","read_only_slow")];
        assert_eq!(body(&f.app,post_model(review_path,None,&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model(review_path,Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model(review_path,ORIGIN,&[("timing_intent",&token),("timing_choice","unsupported")])).await.0,StatusCode::CONFLICT);
        let(status,review)=body(&f.app,post_model(review_path,ORIGIN,&fields)).await;
        assert_eq!(status,StatusCode::OK,"{review}");
        assert!(review.contains("Review exact Agent response timing")&&review.contains("fixture-model")&&review.contains("http://127.0.0.1:")&&review.contains("30 seconds")&&review.contains("80 seconds")&&review.contains("5 seconds per request"));
        assert!(!review.contains("synthetic-not-a-secret"));assert_eq!(std::fs::read(&path).unwrap(),before);assert_eq!(f.model.count(),0);
        let save=model_token(&review,"model_save_token");
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",Some("http://wrong.local"),&[("model_save_token",&save)])).await.0,StatusCode::FORBIDDEN);
        let(status,receipt)=body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&save)])).await;
        assert_eq!(status,StatusCode::OK,"{receipt}");assert!(receipt.contains("Agent response timing saved")&&receipt.contains("Restart the local Nero server"));
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&save)])).await.0,StatusCode::CONFLICT);
        assert_eq!(agent_timing_status(&f.state.nero_home),Some(AgentTimingMode::ReadOnlySlow));
        let bytes=std::fs::read(&path).unwrap();let mut value:serde_yaml::Value=serde_yaml::from_slice(&bytes).unwrap();
        let preference=value.as_mapping_mut().unwrap().remove(&serde_yaml::Value::String("native_reviewed_timing".into())).unwrap();
        assert_eq!(value,serde_yaml::from_slice::<serde_yaml::Value>(&before).unwrap());assert!(preference.is_mapping());
        let(_,blocked)=body(&f.app,get("/native/chat/native-one")).await;assert!(!blocked.contains("name=\"default_ticket\""));
        assert_eq!(body(&f.app,post_model("/native/chat/native-one/agent/default-send",ORIGIN,&[("default_ticket",&old_ticket),("text","stale timing")])).await.0,StatusCode::CONFLICT);
        assert_eq!(f.model.count(),0);
        let state=HttpServerState::build_for_listener(serde_yaml::from_slice(&bytes).unwrap()).await.unwrap();f.app=nero_server::router(state.clone());f.state=state;
        let(_,fresh)=body(&f.app,get("/native/chat/native-one")).await;assert!(fresh.contains("name=\"default_ticket\"")&&!fresh.contains("name=\"timing_choice\""));
        let(_,page)=body(&f.app,get("/native/settings/model")).await;assert!(page.contains("Saved preference: Read-only slower")&&page.contains("Review Standard (clear slower preference)"));
        // Stale config binding and exact physical CAS refusal. An unchanged
        // byte replacement after review must not save or dispatch.
        let token=model_token(&page,"timing_intent");
        let(status,review)=body(&f.app,post_model(review_path,ORIGIN,&[("timing_intent",&token),("timing_choice","standard")])).await;
        assert_eq!(status,StatusCode::OK);let save=model_token(&review,"model_save_token");
        nero_config::private_file::write_private_file(&path,&bytes).unwrap();
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&save)])).await.0,StatusCode::CONFLICT);
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        let mut stale:serde_yaml::Value=serde_yaml::from_slice(&bytes).unwrap();stale["native_reviewed_timing"]=serde_yaml::Value::Null;
        let stale_bytes=serde_yaml::to_string(&stale).unwrap().into_bytes();
        nero_config::private_file::write_private_file(&path,&stale_bytes).unwrap();
        assert_eq!(agent_timing_status(&f.state.nero_home),Some(AgentTimingMode::ReviewRequired));
        let(_,page)=body(&f.app,get("/native/settings/model")).await;assert!(page.contains("Needs review (stale)")&&page.contains("Review Standard (clear slower preference)"));
        let token=model_token(&page,"timing_intent");
        let(status,review)=body(&f.app,post_model(review_path,ORIGIN,&[("timing_intent",&token),("timing_choice","standard")])).await;
        assert_eq!(status,StatusCode::OK,"{review}");assert!(review.contains("Clear the reviewed slower preference"));
        let save=model_token(&review,"model_save_token");assert_eq!(std::fs::read(&path).unwrap(),stale_bytes);
        let(status,receipt)=body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&save)])).await;
        assert_eq!(status,StatusCode::OK,"{receipt}");assert_eq!(agent_timing_status(&f.state.nero_home),Some(AgentTimingMode::Standard));
        let final_bytes=std::fs::read(&path).unwrap();assert_eq!(serde_yaml::from_slice::<serde_yaml::Value>(&final_bytes).unwrap(),serde_yaml::from_slice::<serde_yaml::Value>(&before).unwrap());
        assert_eq!(f.model.count(),0);assert_eq!(rows(&f,"native-one"),before_rows);
    }

    #[tokio::test]
    async fn actual_listener_model_settings_reviewed_save_requires_restart_then_keyless_local_send(){
        let programmatic=setup().await;
        let(status,settings)=body(&programmatic.app,get("/native/settings")).await;
        assert_eq!(status,StatusCode::OK);assert!(!settings.contains("Configure local model"));
        assert_eq!(body(&programmatic.app,get("/native/settings/model")).await.0,StatusCode::NOT_FOUND);
        let mut f=listener_fixture().await;
        let other=setup().await;
        let port=reqwest::Url::parse(other.state.config.llm_providers["custom"].base_url.as_deref().unwrap()).unwrap().port().unwrap().to_string();
        let before=rows(&f,"native-one");
        let old_ticket=ticket(&f,"native-one").await;
        let config_path=f.state.nero_home.join("config.yaml");
        let old=std::fs::read(&config_path).unwrap();
        let (_,settings)=body(&f.app,get("/native/settings")).await;
        assert!(settings.contains("Configure local model"));
        let(status,page)=body(&f.app,get("/native/settings/model")).await;
        assert_eq!(status,StatusCode::OK);assert!(!page.contains("synthetic-not-a-secret"));
        let intent=model_token(&page,"model_intent");
        let fields=[("model_intent",intent.as_str()),("model_name","qwen3.5:0.8b"),("port",port.as_str())];
        assert_eq!(body(&f.app,post_model("/native/settings/model/review",None,&fields)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(body(&f.app,post_model("/native/settings/model/review",Some("http://wrong.local"),&fields)).await.0,StatusCode::FORBIDDEN);
        let(status,review)=body(&f.app,post_model("/native/settings/model/review",ORIGIN,&fields)).await;
        assert_eq!(status,StatusCode::OK);
        assert!(review.contains("nero-local:qwen3.5:0.8b")&&review.contains(&format!("http://127.0.0.1:{port}/v1")));
        assert!(!review.contains("synthetic-not-a-secret"));
        assert_eq!(std::fs::read(&config_path).unwrap(),old);
        let token=model_token(&review,"model_save_token");
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",Some("http://wrong.local"),&[("model_save_token",&token)])).await.0,StatusCode::FORBIDDEN);
        let wrong=uuid::Uuid::new_v4().to_string();
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&wrong)])).await.0,StatusCode::CONFLICT);
        let extra=body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token),("model_name","different")])).await;
        assert!(extra.0.is_client_error());
        let(status,receipt)=body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await;
        assert_eq!(status,StatusCode::OK,"{receipt}");assert!(receipt.contains("Restart the local Nero server")&&!receipt.contains("synthetic-not-a-secret"));
        assert_eq!(f.model.count(),0);assert_eq!(other.model.count(),0);
        assert_eq!(rows(&f,"native-one"),before);
        let new=std::fs::read(&config_path).unwrap();
        let config:nero_config::GatewayConfig=serde_yaml::from_slice(&new).unwrap();
        assert_eq!(config.model.as_deref(),Some("nero-local:qwen3.5:0.8b"));
        assert_eq!(config.llm_providers["custom"].api_key.as_deref(),Some("synthetic-not-a-secret"));
        assert!(config.llm_providers["nero-local"].api_key.is_none());
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await.0,StatusCode::CONFLICT);
        let(_,blocked)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(!blocked.contains("/native/chat/native-one/send")&&blocked.contains("Restart the local Nero server"));
        assert_eq!(body(&f.app,post_text("native-one",&old_ticket,ORIGIN,"stale existing token")).await.0,StatusCode::CONFLICT);
        // Legacy API dispatch shares the sticky restart gate. It must not
        // use the immutable old route after the owner reviewed a new one.
        for (path, payload) in [
            ("/v1/sessions/native-one/messages",json!({"text":"old legacy route"})),
            ("/v1/commands",json!({"session_id":"native-one","command":"old-command"})),
        ]{
            let request=Request::builder().method("POST").uri(path)
                .header(header::HOST,"127.0.0.1:8080")
                .header(header::ORIGIN,ORIGIN.expect("actual local origin"))
                .header(header::CONTENT_TYPE,"application/json")
                .extension(ConnectInfo("127.0.0.1:54321".parse::<SocketAddr>().unwrap()))
                .body(Body::from(payload.to_string())).unwrap();
            let (status,error)=body(&f.app,request).await;
            assert_eq!(status,StatusCode::CONFLICT);
            assert!(error.contains("Restart the local server"));
        }
        assert_eq!(f.model.count(),0);assert_eq!(other.model.count(),0);
        // Explicit actual new listener state, not a browser refresh or fake
        // reload endpoint: exact saved profile config used for native text.
        let fresh=HttpServerState::build_for_listener(config).await.unwrap();
        f.app=nero_server::router(fresh.clone());f.state=fresh;
        let(_,current)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(current.contains("nero-local:qwen3.5:0.8b")&&!current.contains("Restart the local Nero server"));
        let ticket=model_token(&current,"ticket");
        assert_eq!(body(&f.app,post_text("native-one",&ticket,ORIGIN,"explicit new route")).await.0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),0);assert_eq!(other.model.count(),1);
        let calls=other.model.requests.lock().unwrap();
        assert!(calls[0].0.is_none());assert_eq!(calls[0].1["model"],"qwen3.5:0.8b");
        assert_eq!(rows(&f,"native-one").len(),before.len()+2);
    }

    #[tokio::test]
    async fn actual_listener_model_settings_creates_missing_private_config_without_automatic_send(){
        let mut f=setup().await;
        let path=f.state.nero_home.join("config.yaml");
        assert!(!path.exists());
        let port=reqwest::Url::parse(f.state.config.llm_providers["custom"].base_url.as_deref().unwrap()).unwrap().port().unwrap().to_string();
        let state=HttpServerState::build_for_listener((*f.state.config).clone()).await.unwrap();
        f.app=nero_server::router(state.clone());f.state=state;
        let(_,empty)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(empty.contains("Configure model")&&!empty.contains("/native/chat/native-one/send"));
        let token=review_model(&f,"qwen3.5:0.8b",&port).await;
        assert!(!path.exists());assert_eq!(f.model.count(),0);
        let(status,receipt)=body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await;
        assert_eq!(status,StatusCode::OK,"{receipt}");
        let mut loaded:nero_config::GatewayConfig=serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(loaded.model.as_deref(),Some("nero-local:qwen3.5:0.8b"));
        assert_eq!(loaded.llm_providers.len(),1);assert!(loaded.llm_providers["nero-local"].api_key.is_none());
        assert_eq!(f.model.count(),0);
        loaded.home_dir=Some(f.state.nero_home.to_string_lossy().into_owned());
        let state=HttpServerState::build_for_listener(loaded).await.unwrap();
        let app=nero_server::router(state);
        let(_,current)=body(&app,get("/native/chat/native-one")).await;
        assert!(current.contains("nero-local:qwen3.5:0.8b")&&current.contains("/native/chat/native-one/send"));
        assert_eq!(f.model.count(),0);
    }

    #[tokio::test]
    async fn actual_listener_model_settings_refuses_active_claim_stale_review_and_navigation(){
        let f=listener_fixture().await;
        let path=f.state.nero_home.join("config.yaml");let before=std::fs::read(&path).unwrap();
        let port=reqwest::Url::parse(f.state.config.llm_providers["custom"].base_url.as_deref().unwrap()).unwrap().port().unwrap().to_string();
        let token=review_model(&f,"model:latest",&port).await;
        let _=body(&f.app,get("/native/chat/native-one")).await;
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await.0,StatusCode::CONFLICT);
        assert_eq!(std::fs::read(&path).unwrap(),before);
        f.model.mode.store(2,Ordering::SeqCst);
        let send=ticket(&f,"native-one").await;let app=f.app.clone();
        let pending=tokio::spawn(async move{body(&app,post_text("native-one",&send,ORIGIN,"in-flight original")) .await});
        tokio::time::timeout(Duration::from_secs(5),f.model.started.notified()).await.unwrap();
        let token=review_model(&f,"model:latest",&port).await;
        let(status,reply)=body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await;
        assert_eq!(status,StatusCode::CONFLICT);assert!(reply.contains("active native model request"));
        assert_eq!(std::fs::read(&path).unwrap(),before);
        f.model.release.notify_one();
        assert_eq!(tokio::time::timeout(Duration::from_secs(5),pending).await.unwrap().unwrap().0,StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(),1);
        let token=review_model(&f,"model:latest",&port).await;
        // Different inode even when byte-for-byte unchanged.
        nero_config::private_file::write_private_file(&path,&before).unwrap();
        assert_eq!(body(&f.app,post_model("/native/settings/model/save",ORIGIN,&[("model_save_token",&token)])).await.0,StatusCode::CONFLICT);
        assert_eq!(std::fs::read(&path).unwrap(),before);assert_eq!(f.model.count(),1);
    }

    #[tokio::test]
    async fn actual_listener_text_context_refuses_config_changed_between_load_and_build() {
        let mut f = setup().await;
        let other = setup().await;
        let original = (*f.state.config).clone();
        let before = rows(&f, "native-one");
        let token = ticket(&f, "native-one").await;
        // Earlier CLI/server load has already finished. The private file
        // changes before state construction, pointing to a different local
        // fixture. Neither the old nor new provider may be called on mismatch.
        let mut changed = original.clone();
        changed.llm_providers.get_mut("custom").unwrap().base_url =
            other.state.config.llm_providers.get("custom").unwrap().base_url.clone();
        nero_config::private_file::write_private_file(
            &f.state.nero_home.join("config.yaml"),
            serde_yaml::to_string(&changed).unwrap().as_bytes(),
        ).unwrap();
        let state = HttpServerState::build_for_listener(original).await.unwrap();
        f.app = nero_server::router(state.clone());
        f.state = state;
        let (_,blocked)=body(&f.app,get("/native/chat/native-one")).await;
        assert!(!blocked.contains("/native/chat/native-one/send"));
        assert!(!blocked.contains("Single model response")&&!blocked.contains("Streamed model response"));
        assert!(blocked.contains("Read-only restoration mode"));
        assert_eq!(body(&f.app, post_text("native-one", &token, ORIGIN, "stale fixture")).await.0, StatusCode::CONFLICT);
        assert_eq!(f.model.count(), 0);
        assert_eq!(other.model.count(), 0);
        assert_eq!(rows(&f, "native-one"), before);

        // An explicit restart with the matching current provider admits the
        // newly configured route only. No ambient provider fallback.
        let state = HttpServerState::build_for_listener(changed).await.unwrap();
        f.app = nero_server::router(state.clone());
        f.state = state;
        let token = ticket(&f, "native-one").await;
        assert_eq!(body(&f.app, post_text("native-one", &token, ORIGIN, "current fixture")).await.0, StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(), 0);
        assert_eq!(other.model.count(), 1);
        assert_eq!(rows(&f, "native-one").len(), before.len() + 2);
    }

    #[tokio::test]
    async fn native_listener_refuses_stale_dotenv_reference_before_any_model_request() {
        // Set the synthetic process environment only at child process start;
        // never mutate process-global variables in parallel tests.
        const CHILD: &str = "NERO_NATIVE_CREDENTIAL_FIXTURE_CHILD";
        const KEY: &str = "NERO_NATIVE_CREDENTIAL_FIXTURE_KEY";
        const OLD: &str = "synthetic-earlier-loaded-key";
        if std::env::var(CHILD).ok().as_deref() != Some("1") {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .env(CHILD, "1").env(KEY, OLD)
                .args(["--exact", "native_send::native_listener_refuses_stale_dotenv_reference_before_any_model_request"])
                .output().unwrap();
            assert!(output.status.success(), "isolated credential fixture failed");
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        let mut f = setup().await;
        let before = rows(&f, "native-one");
        let obsolete_ticket = ticket(&f, "native-one").await;
        let mut loaded = (*f.state.config).clone();
        loaded.llm_providers.get_mut("custom").unwrap().api_key = Some(format!("${{{KEY}}}"));
        let private_config = f.state.nero_home.join("config.yaml");
        let dotenv = f.state.nero_home.join(".env");
        nero_config::private_file::write_private_file(&private_config, serde_yaml::to_string(&loaded).unwrap().as_bytes()).unwrap();
        nero_config::private_file::write_private_file(&dotenv, format!("{KEY}={OLD}\n").as_bytes()).unwrap();
        // Simulate a previously loaded process credential and same config
        // spec, then a rotated selected file before actual state creation.
        nero_config::private_file::write_private_file(&dotenv, format!("{KEY}=synthetic-rotated-key\n").as_bytes()).unwrap();
        let state = HttpServerState::build_for_listener(loaded.clone()).await.unwrap();
        f.app = nero_server::router(state.clone());
        f.state = state;
        let (_, html) = body(&f.app, get("/native/chat/native-one")).await;
        assert!(!html.contains("/native/chat/native-one/send"));
        assert!(!html.contains(OLD));
        let (status, response) = body(&f.app, post_text("native-one", &obsolete_ticket, ORIGIN, "stale credential fixture")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(!response.contains(OLD));
        assert_eq!(f.model.count(), 0);
        assert_eq!(rows(&f, "native-one"), before);

        // Missing exact selected entry is ambiguous with a formerly imported
        // process value; do not fall back even if the explicit spec matches.
        nero_config::private_file::write_private_file(&dotenv, b"# no selected fixture entry\n").unwrap();
        let state = HttpServerState::build_for_listener(loaded.clone()).await.unwrap();
        f.app = nero_server::router(state.clone());
        f.state = state;
        assert!(!body(&f.app, get("/native/chat/native-one")).await.1.contains("/native/chat/native-one/send"));
        assert_eq!(f.model.count(), 0);

        // Matching private entry is allowed on explicit reload. Only the
        // synthetic captured credential reaches the local fixture endpoint.
        nero_config::private_file::write_private_file(&dotenv, format!("{KEY}='{OLD}'\n").as_bytes()).unwrap();
        let state = HttpServerState::build_for_listener(loaded).await.unwrap();
        f.app = nero_server::router(state.clone());
        f.state = state;
        let token = ticket(&f, "native-one").await;
        assert_eq!(body(&f.app, post_text("native-one", &token, ORIGIN, "current credential fixture")).await.0, StatusCode::SEE_OTHER);
        assert_eq!(f.model.count(), 1);
        assert!(f.model.requests.lock().unwrap()[0].0.as_deref() == Some("Bearer synthetic-earlier-loaded-key"));
        assert_eq!(rows(&f, "native-one").len(), before.len() + 2);
    }

    #[tokio::test]
    async fn stale_foreign_profile_and_model_failures_do_not_persist() {
        let f = setup().await;
        let another = setup().await;
        let before = rows(&f, "native-one");
        let token = ticket(&f, "native-one").await;
        assert_eq!(
            body(
                &another.app,
                post_text("native-one", &token, ORIGIN, "wrong profile")
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        assert_eq!(another.model.count(), 0);
        // A profile config file appearing/changing invalidates the old form
        // before inference; the loaded provider is not silently switched.
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(f.state.nero_home.join("config.yaml"))
            .unwrap()
            .write_all(b"synthetic: fixture")
            .unwrap();
        assert_eq!(
            body(
                &f.app,
                post_text("native-one", &token, ORIGIN, "stale profile")
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        assert_eq!(f.model.count(), 0);
        let (_, html) = body(&f.app, get("/native/chat/native-one")).await;
        assert!(!html.contains("/native/chat/native-one/send"));
        assert_eq!(rows(&f, "native-one"), before);
        // A new server instance is required to bind newly loaded profile
        // config. Reload against the same stored conversation.
        let state = HttpServerState::build_with_nero_home((*f.state.config).clone(), f.state.nero_home.clone()).await.unwrap();
        let mut f = f;
        f.app = nero_server::router(state.clone());
        f.state = state;
        let token = ticket(&f, "native-one").await;
        rename_http_session(&f.state.nero_home, "native-one", "Changed after ticket").unwrap();
        assert_eq!(
            body(
                &f.app,
                post_text("native-one", &token, ORIGIN, "stale ticket")
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        assert_eq!(f.model.count(), 0);
        assert_eq!(rows(&f, "native-one"), before);
        assert_eq!(
            body(&f.app, get("/native/chat/foreign-cli")).await.0,
            StatusCode::NOT_FOUND
        );
        let token = ticket(&f, "native-one").await;
        f.model.mode.store(1, Ordering::SeqCst);
        let (status, html) = body(
            &f.app,
            post_text("native-one", &token, ORIGIN, "model failure"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(html.contains("No messages were saved"));
        assert!(!html.contains("SYNTHETIC_PROVIDER_PRIVATE_ERROR"));
        assert_eq!(rows(&f, "native-one"), before);
        let token = ticket(&f, "native-one").await;
        f.model.mode.store(3, Ordering::SeqCst);
        let (status, _) = body(
            &f.app,
            post_text("native-one", &token, ORIGIN, "model tool request"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(rows(&f, "native-one"), before);
        assert_eq!(
            f.model.count(),
            2,
            "failure releases the claim; no automatic retry"
        );
    }

    #[tokio::test]
    async fn private_profile_permissions_fail_before_request_and_are_not_changed() {
        use std::os::unix::fs::PermissionsExt;
        let f = setup_with_profile_files(true).await;
        let before = rows(&f, "native-one");
        let root = &f.state.nero_home;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        for (name, unsafe_mode) in [
            ("", 0o755),
            ("config.yaml", 0o644),
            (".env", 0o640),
            ("cli-config.yaml", 0o644),
            ("gateway.json", 0o644),
        ] {
            let path = if name.is_empty() {
                root.clone()
            } else {
                root.join(name)
            };
            let token = ticket(&f, "native-one").await;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(unsafe_mode)).unwrap();
            let (status, response) =
                body(&f.app, post_text("native-one", &token, ORIGIN, "refused")).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert!(response.contains("private, owner-controlled profile"));
            assert_eq!(mode(&path), unsafe_mode);
            assert_eq!(f.model.count(), 0);
            assert_eq!(rows(&f, "native-one"), before);
            std::fs::set_permissions(
                &path,
                std::fs::Permissions::from_mode(if name.is_empty() { 0o700 } else { 0o600 }),
            )
            .unwrap();
        }
        let token = ticket(&f, "native-one").await;
        let (status, _) = body(
            &f.app,
            post_text("native-one", &token, ORIGIN, "private mode works"),
        )
        .await;
        assert!(status.is_redirection());
        assert_eq!(f.model.count(), 1);
    }

    #[tokio::test]
    async fn concurrent_turn_blocks_model_call_and_deleted_session_cannot_be_recreated() {
        let f = setup().await;
        let token_a = ticket(&f, "native-one").await;
        let token_b = ticket(&f, "native-one").await;
        f.model.mode.store(2, Ordering::SeqCst);
        let app = f.app.clone();
        let first = tokio::spawn(async move {
            body(&app, post_text("native-one", &token_a, ORIGIN, "first"))
                .await
                .0
        });
        tokio::time::timeout(Duration::from_secs(5), f.model.started.notified())
            .await
            .unwrap();
        let (status, _) = body(&f.app, post_text("native-one", &token_b, ORIGIN, "second")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(f.model.count(), 1);
        // Normal deletion must refuse while a live turn owns the session.
        assert!(delete_http_session(&f.state.nero_home, "native-one").is_err());
        // Simulate a foreign writer only in this disposable fixture. A stale
        // provider completion must not recreate a deleted session.
        let conn=rusqlite::Connection::open(f.state.nero_home.join("sessions.db")).unwrap();
        conn.execute("DELETE FROM messages WHERE session_id='native-one'",[]).unwrap();
        conn.execute("DELETE FROM sessions WHERE id='native-one'",[]).unwrap();
        drop(conn);
        f.model.release.notify_one();
        let status = tokio::time::timeout(Duration::from_secs(5), first)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            status,
            StatusCode::CONFLICT | StatusCode::NOT_FOUND
        ));
        assert!(snapshot_http_session(&f.state.nero_home, "native-one").is_err());
        assert_eq!(f.model.count(), 1);
    }
}

#[tokio::test]
async fn native_approval_form_cannot_manufacture_grant_or_cross_scope() {
    let (_home, app, _state, _, _, _) = fixture().await;
    let (status, html) = body(&app, get("/native/chat/native-one")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("No pending review"));
    assert!(!html.contains("value=\"approve\""));
    let make = |id: &str, origin: &str, extra: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/native/chat/{id}/approval"))
            .header(header::HOST, "127.0.0.1:8080")
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .extension(ConnectInfo(
                "127.0.0.1:54321".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::from(format!(
                "review_id=00000000-0000-4000-8000-000000000000&decision=approve{extra}"
            )))
            .unwrap()
    };
    for (id, origin, extra, expected) in [
        (
            "native-one",
            "http://127.0.0.1:8080",
            "",
            StatusCode::CONFLICT,
        ),
        (
            "native-one",
            "https://other.invalid",
            "",
            StatusCode::FORBIDDEN,
        ),
        (
            "foreign-cli",
            "http://127.0.0.1:8080",
            "",
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(body(&app, make(id, origin, extra)).await.0, expected);
    }
    let status = body(
        &app,
        make("native-one", "http://127.0.0.1:8080", "&grant=forged"),
    )
    .await
    .0;
    assert!(status.is_client_error());
}

#[tokio::test]
async fn reviewed_project_files_http_one_use_scope_and_owner_review() {
    use nero_config::project_registry::ProjectStore;
    let (_home, app, state, first, _, _) = fixture().await;
    let project = tempfile::tempdir().unwrap();
    let path = project.path().canonicalize().unwrap();
    std::fs::write(path.join("metadata-only<name>.txt"),b"FILE_CONTENT_NEVER_RENDERED").unwrap();
    std::fs::write(path.join(".env"),b"PRIVATE_HIDDEN").unwrap();
    std::fs::create_dir(path.join("src")).unwrap();
    std::fs::write(path.join("src/inner-private.txt"),b"NOT_READ").unwrap();
    let store=ProjectStore::open(&state.nero_home).unwrap();
    store.register_reviewed(store.review("test-project","Project K",&path).unwrap()).unwrap();
    fn token(html:&str,step:&str)->String {
        let marker=format!("/files/{step}\"><input type=\"hidden\" name=\"token\" value=\"");
        let start=html.find(&marker).expect("files token")+marker.len();
        html[start..].split('"').next().unwrap().to_owned()
    }
    fn post_files(session:&str,step:&str,token:&str,origin:&str,extra:&str)->Request<Body> {
        Request::builder().method("POST").uri(format!("/native/chat/{session}/files/{step}"))
            .header(header::HOST,"127.0.0.1:8080").header(header::ORIGIN,origin)
            .header(header::CONTENT_TYPE,"application/x-www-form-urlencoded")
            .extension(ConnectInfo("127.0.0.1:54321".parse::<SocketAddr>().unwrap()))
            .body(Body::from(format!("token={token}{extra}"))).unwrap()
    }
    const ORIGIN:&str="http://127.0.0.1:8080";
    let uri=format!("/native/chat/native-one?tabs={first}&active={first}");
    let (status,html)=body(&app,get(&uri)).await;
    assert_eq!(status,StatusCode::OK);
    assert!(!html.contains("metadata-only") && !html.contains("Project K"));
    let choose=token(&html,"choose");
    assert_eq!(body(&app,post_files("native-one","choose",&choose,"https://evil.invalid","")).await.0,StatusCode::FORBIDDEN);
    assert!(body(&app,post_files("native-one","choose",&choose,ORIGIN,"&path=/tmp")).await.0.is_client_error());
    let (status,html)=body(&app,post_files("native-one","choose",&choose,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("Project K") && !html.contains("metadata-only"));
    let review=token(&html,"review");
    let (status,html)=body(&app,post_files("native-one","review",&review,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("Confirm metadata review") && html.contains("test-project") && !html.contains("metadata-only"));
    let confirm=token(&html,"confirm");
    // Even when detailed Files hides the outer disclosure, the explicit
    // workspace close link returns to the same chat/dock and clears the review.
    let marker="class=\"workspace-close\" href=\"";
    let start=html.find(marker).unwrap()+marker.len();
    let close=html[start..].split('"').next().unwrap().replace("&amp;","&");
    assert_eq!(close,uri);
    assert!(html.contains("aria-label=\"Close workspace and clear loaded views\""));
    let (status,html)=body(&app,get(&close)).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("artifact-dock")&&!html.contains("Confirm metadata review"));
    assert!(!html.contains("Project K")&&!html.contains("metadata-only"));
    assert!(html.contains(r#"<details class="workspace-drawer agent-popover">"#));
    assert_eq!(body(&app,post_files("native-one","confirm",&confirm,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    let (_,html)=body(&app,get(&uri)).await;
    let choose=token(&html,"choose");
    let (_,html)=body(&app,post_files("native-one","choose",&choose,ORIGIN,"")).await;
    let review=token(&html,"review");
    let (_,html)=body(&app,post_files("native-one","review",&review,ORIGIN,"")).await;
    let confirm=token(&html,"confirm");
    let (status,html)=body(&app,post_files("native-one","confirm",&confirm,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("metadata-only&lt;name&gt;.txt") && html.contains("files-result"));
    assert!(html.contains("artifact-dock"));
    for denied in ["FILE_CONTENT_NEVER_RENDERED","PRIVATE_HIDDEN","inner-private.txt","<name>.txt"] {assert!(!html.contains(denied),"{denied}");}
    assert_eq!(body(&app,post_files("native-one","confirm",&confirm,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    let (_,html)=body(&app,get(&uri)).await;
    assert!(!html.contains("metadata-only"));
    let choose=token(&html,"choose");
    assert_eq!(body(&app,post_files("native-two","choose",&choose,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    let (_,html)=body(&app,get(&uri)).await;
    let choose=token(&html,"choose");
    let (_,html)=body(&app,post_files("native-one","choose",&choose,ORIGIN,"")).await;
    let review=token(&html,"review");
    let (_,html)=body(&app,post_files("native-one","review",&review,ORIGIN,"")).await;
    let confirm=token(&html,"confirm");
    let _=body(&app,get("/native/chat/native-two")).await;
    assert_eq!(body(&app,post_files("native-one","confirm",&confirm,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    // A reviewed folder replaced before confirmation cannot be enumerated.
    let (_,html)=body(&app,get(&uri)).await;
    let choose=token(&html,"choose");
    let (_,html)=body(&app,post_files("native-one","choose",&choose,ORIGIN,"")).await;
    let review=token(&html,"review");
    let (_,html)=body(&app,post_files("native-one","review",&review,ORIGIN,"")).await;
    let confirm=token(&html,"confirm");
    std::fs::rename(path.join("metadata-only<name>.txt"),path.join("new.txt")).unwrap();
    // Same project root with changed entries is expected: approval is for its metadata.
    // Replace the root entirely to test identity invalidation, not just its contents.
    let moved=path.with_extension("moved");
    std::fs::rename(&path,&moved).unwrap();
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("replacement-private"),b"not authorized").unwrap();
    let (status,html)=body(&app,post_files("native-one","confirm",&confirm,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::CONFLICT);
    assert!(!html.contains("replacement-private"));
    std::fs::remove_dir_all(&path).unwrap();
    std::fs::rename(moved,&path).unwrap();
    // Session delete/reinsertion invalidates earlier opaque chooser tokens.
    let (_,html)=body(&app,get(&uri)).await;
    let choose=token(&html,"choose");
    nero_agent::session_scope::delete_http_session(&state.nero_home,"native-one").unwrap();
    nero_agent::session_scope::create_http_session(&state.nero_home,"native-one","Replacement",None).unwrap();
    assert_eq!(body(&app,post_files("native-one","choose",&choose,ORIGIN,"")).await.0,StatusCode::CONFLICT);

}

#[cfg(unix)]
#[path = "support/native_task_fixture.rs"]
mod native_task_fixture;

#[cfg(unix)]
#[tokio::test]
async fn owner_project_planning_activity_read_only_isolated_and_one_use() {
    let (_home,app,state,first,_,_)=fixture().await;
    let (project,base,candidate)=native_task_fixture::create_candidate_board(&state.nero_home);
    let board=state.nero_home.join("project.tasks.json");
    let before=std::fs::read(&board).unwrap();
    let scope=state.nero_home.clone();
    let path=format!("/native/chat/native-one?tabs={first}&active={first}");
    let form=|session:&str,step:&str,token:&str,origin:&str,extra:&str| Request::builder().method("POST")
        .uri(format!("/native/chat/{session}/tasks/{step}")).header(header::HOST,"127.0.0.1:8080")
        .header(header::ORIGIN,origin).header(header::CONTENT_TYPE,"application/x-www-form-urlencoded")
        .extension(ConnectInfo("127.0.0.1:54321".parse::<SocketAddr>().unwrap()))
        .body(Body::from(format!("token={token}{extra}"))).unwrap();
    fn token(html:&str,step:&str)->String {
        let marker=format!("/tasks/{step}\"><input type=\"hidden\" name=\"token\" value=\"");
        let start=html.find(&marker).unwrap()+marker.len();
        html[start..].split('"').next().unwrap().into()
    }
    fn project_k_token(html:&str)->String {
        let label=html.find(">Project K (project-k)</button>").unwrap();
        let marker="/tasks/select\"><input type=\"hidden\" name=\"token\" value=\"";
        let start=html[..label].rfind(marker).unwrap()+marker.len();
        html[start..label].split('"').next().unwrap().into()
    }
    const ORIGIN:&str="http://127.0.0.1:8080";
    let (_,html)=body(&app,get(&path)).await;
    assert!(!html.contains("Project K")&&!html.contains("Planned &lt;fixture&gt;")&&!html.contains("Candidate evidence inventory"));
    let choose=token(&html,"choose");
    assert_eq!(body(&app,form("native-one","choose",&choose,"https://evil.invalid","")).await.0,StatusCode::FORBIDDEN);
    assert!(body(&app,form("native-one","choose",&choose,ORIGIN,"&project_id=project-k")).await.0.is_client_error());
    let (status,html)=body(&app,form("native-one","choose",&choose,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("Project K")&&html.contains("Other project")&&!html.contains("Planned &lt;fixture&gt;")&&!html.contains("Candidate evidence inventory"));
    let select=project_k_token(&html);
    let (status,html)=body(&app,form("native-one","select",&select,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::OK);
    for label in ["Planned &lt;fixture&gt;","Approved for planning","Owner-recorded evidence","Cancelled fixture","No worker execution or live run status","artifact-dock"]{assert!(html.contains(label),"{label}");}
    for hidden in ["FOREIGN_TASK_PRIVATE","PRIVATE_DESCRIPTION_NOT_DISPLAYED","PROJECT_FILE_CONTENT_PRIVATE","worker-planned","project-private.txt","<fixture>"]{assert!(!html.contains(hidden),"{hidden}");}
    assert!(!html.contains(project.path().to_string_lossy().as_ref()));
    for digest in ["a","b","c"] {assert!(!html.contains(&digest.repeat(64)));}
    assert!(!html.contains(&base)&&!html.contains("CANDIDATE_CONTENT_NOT_DISPLAYED"));
    assert_eq!(html.matches(&format!("<code>{candidate}</code>")).count(),4);
    assert_eq!(html.matches("Owner-recorded developer candidate").count(),1);
    assert_eq!(html.matches("Owner-reviewed candidate input").count(),2);
    assert_eq!(html.matches("Historical candidate input (cancelled)").count(),1);
    assert_eq!(html.matches("Developer task candidate-dev · revision 3").count(),3);
    assert!(html.contains("not proof of worker execution, test results or merge approval"));
    assert_eq!(html.matches("Candidate evidence inventory").count(),1);
    assert!(html.contains("Candidate source revision: 3"));
    assert!(html.contains("Required owner-recorded evidence incomplete"));
    let tester=r#"<strong>Tester</strong><p>Exact completed: 1 · Pending: 0</p><p>Cancelled: 0 · Legacy without handoff: 0 · Different candidate: 1</p><p>Required evidence missing: No</p>"#;
    let reviewer_pending=r#"<strong>Reviewer</strong><p>Exact completed: 0 · Pending: 1</p><p>Cancelled: 1 · Legacy without handoff: 0 · Different candidate: 0</p><p>Required evidence missing: Yes</p>"#;
    assert!(html.contains(tester)&&html.contains(reviewer_pending));
    assert!(html.contains("Actual tests, runtime isolation, release readiness and permission to execute or merge are not verified or granted."));
    assert_eq!(std::fs::read(&board).unwrap(),before);
    assert_eq!(body(&app,form("native-one","select",&select,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    // Synthetic owner CLI action only; UI itself never changes the board.
    let owner=nero_config::project_registry::ProjectStore::open(&scope).unwrap();
    owner.apply_reviewed_task(owner.review_task_change("project-k","candidate-review",2,
        nero_config::project_registry::TaskChange::RecordOwnerEvidence{sha256:"d".repeat(64)}).unwrap()).unwrap();
    let before=std::fs::read(&board).unwrap();
    let (_,html)=body(&app,get(&path)).await;let choose=token(&html,"choose");
    assert!(!html.contains("Candidate evidence inventory"));
    let (_,html)=body(&app,form("native-one","choose",&choose,ORIGIN,"")).await;let select=project_k_token(&html);
    let(status,html)=body(&app,form("native-one","select",&select,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("Required owner-recorded evidence present")&&!html.contains("Required owner-recorded evidence incomplete"));
    let reviewer_complete=r#"<strong>Reviewer</strong><p>Exact completed: 1 · Pending: 0</p><p>Cancelled: 1 · Legacy without handoff: 0 · Different candidate: 0</p><p>Required evidence missing: No</p>"#;
    assert!(html.contains(tester)&&html.contains(reviewer_complete));
    assert!(html.contains("Actual tests, runtime isolation, release readiness and permission to execute or merge are not verified or granted."));
    assert!(!html.contains(&"d".repeat(64)));assert_eq!(std::fs::read(&board).unwrap(),before);
    let (_,html)=body(&app,get(&path)).await;let choose=token(&html,"choose");
    assert!(!html.contains("Candidate evidence inventory"));
    assert_eq!(body(&app,form("native-two","choose",&choose,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    let (_,html)=body(&app,get(&path)).await;let choose=token(&html,"choose");
    let (_,html)=body(&app,form("native-one","choose",&choose,ORIGIN,"")).await;let select=project_k_token(&html);
    let _=body(&app,get("/native/chat/native-two")).await;
    assert_eq!(body(&app,form("native-one","select",&select,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    let (_,html)=body(&app,get(&path)).await;let choose=token(&html,"choose");
    let (_,html)=body(&app,form("native-one","choose",&choose,ORIGIN,"")).await;let select=project_k_token(&html);
    nero_agent::session_scope::rename_http_session(&scope,"native-one","Changed").unwrap();
    assert_eq!(body(&app,form("native-one","select",&select,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    assert_eq!(std::fs::read(&board).unwrap(),before);
    // Neither landing GET nor explicit registry chooser opens the task board.
    // A malformed board fails only upon selecting a project, without writes.
    std::fs::write(&board,b"MALFORMED_BOARD_PRIVATE").unwrap();
    let (status,html)=body(&app,get(&path)).await;
    assert_eq!(status,StatusCode::OK);let choose=token(&html,"choose");
    let (status,html)=body(&app,form("native-one","choose",&choose,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::OK);let select=project_k_token(&html);
    let (status,html)=body(&app,form("native-one","select",&select,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::CONFLICT);assert!(!html.contains("MALFORMED_BOARD_PRIVATE"));
    assert_eq!(std::fs::read(&board).unwrap(),b"MALFORMED_BOARD_PRIVATE");
}

#[cfg(unix)]
#[tokio::test]
async fn explicit_profile_settings_owner_private_effective_projection() {
    use std::os::unix::fs::PermissionsExt;
    let home=tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
    let config_path=home.path().join("config.yaml");
    let config=r#"model: 'fixture:model-one'
llm_providers:
  fixture:
    base_url: 'http://127.0.0.1:9/private-endpoint'
    api_key: 'fixture-credential-not-display'
skills:
  enabled: [graphify, reviewer, learning, fixture-credential-not-display]
  disabled: [reviewer, /private/qualified/path]
  platform_disabled:
    local: [old-rule]
system_prompt: 'HIDDEN_PROMPT_FIXTURE'
"#;
    let overlay=r#"skills:
  platform_disabled:
    local: [learning]
"#;
    for (path,value) in [(&config_path,config),(&home.path().join("cli-config.yaml"),overlay),(&home.path().join(".env"),"PRIVATE_ENV_FIXTURE=never-read")] {
        std::fs::write(path,value).unwrap();
        std::fs::set_permissions(path,std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut running:nero_config::GatewayConfig=serde_yaml::from_str(config).unwrap();
    running.skills.platform_disabled.insert("local".into(),vec!["learning".into()]);
    let state=HttpServerState::build_with_nero_home(running,home.path().to_path_buf()).await.unwrap();
    state.session_persistence.persist_session("native-one",&[Message::assistant("Saved preview")],None,Some("http"),None,None).unwrap();
    state.session_persistence.persist_session("foreign-cli",&[Message::assistant("Private CLI fixture")],None,Some("cli"),None,None).unwrap();
    let first:i64=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap().query_row("SELECT id FROM messages WHERE session_id='native-one'",[],|r|r.get(0)).unwrap();
    let app=nero_server::router(state);
    let path=format!("/native/chat/native-one?tabs={first}&active={first}");
    let (_,html)=body(&app,get(&path)).await;
    assert!(!html.contains("Enabled policy entries")&&!html.contains(">graphify<"));
    assert!(html.contains("/native/chat/native-one/settings?tabs="));
    let detailed=format!("/native/chat/native-one/settings?tabs={first}&active={first}");
    let (status,html)=body(&app,get(&detailed)).await;
    assert_eq!(status,StatusCode::OK);
    for label in ["<td>fixture</td>","<td>model-one</td>","Enabled policy entries (1)",">graphify<","Disabled policy entries (2)",">learning<",">reviewer<","2 qualified or sensitive-looking entries withheld.","artifact-dock","value=\"customize\" checked","Connectivity and credentials have not been tested"] {
        assert!(html.contains(label),"missing expected fixture label: {label}; private-unavailable={}, route-mismatch={}, skill-mismatch={}",
            html.contains("Private selected-profile settings unavailable"),html.contains("Loaded route differs"),html.contains("Saved skill policy invalid or differs"));
    }
    for hidden in ["fixture-credential-not-display","/private/qualified/path","private-endpoint","HIDDEN_PROMPT_FIXTURE","PRIVATE_ENV_FIXTURE","old-rule","Private CLI fixture"]{assert!(!html.contains(hidden),"{hidden}");}
    let (status,full)=body(&app,get("/native/settings")).await;assert_eq!(status,StatusCode::OK);assert!(full.contains("Enabled policy entries (1)"));
    assert!(full.contains("Schedule store configured (not execution health)")&&!full.contains("Scheduler connected"));
    assert_eq!(body(&app,get("/native/chat/foreign-cli/settings")).await.0,StatusCode::NOT_FOUND);
    let foreign=Request::builder().uri(&detailed).header(header::HOST,"127.0.0.1:8080").header("sec-fetch-site","cross-site").extension(ConnectInfo("127.0.0.1:54321".parse::<SocketAddr>().unwrap())).body(Body::empty()).unwrap();
    assert_eq!(body(&app,foreign).await.0,StatusCode::FORBIDDEN);
    let (_,html)=body(&app,get(&path)).await;assert!(!html.contains("Enabled policy entries"));
    // Replaced saved route is never mislabeled as the loaded server's active route.
    let changed=config.replace("model-one","model-two");
    std::fs::write(&config_path,&changed).unwrap();
    let (_,html)=body(&app,get("/native/settings")).await;
    assert!(html.contains("Loaded route differs"));assert!(!html.contains("model-two")&&!html.contains("model-one"));
    std::fs::set_permissions(&config_path,std::fs::Permissions::from_mode(0o644)).unwrap();
    let (_,html)=body(&app,get("/native/settings")).await;
    assert!(html.contains("Private selected-profile settings unavailable"));assert!(!html.contains(">graphify<"));
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(),changed);
    assert_eq!(std::fs::metadata(&config_path).unwrap().permissions().mode()&0o777,0o644);
    std::fs::set_permissions(&config_path,std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(home.path(),std::fs::Permissions::from_mode(0o755)).unwrap();
    let (_,html)=body(&app,get("/native/settings")).await;
    assert!(html.contains("Private selected-profile settings unavailable"));assert!(!html.contains(">graphify<"));
    assert_eq!(std::fs::metadata(home.path()).unwrap().permissions().mode()&0o777,0o755);
    std::fs::set_permissions(home.path(),std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn native_sidebar_marks_exact_current_route_and_responsive_focus() {
    let (_home,app,_,first,_,_)=fixture().await;
    let chat=format!("/native/chat/native-one?tabs={first}&active={first}");
    let customize=format!("/native/chat/native-one/settings?tabs={first}&active={first}");
    for (path,expected) in [
        ("/native","/native"),
        ("/native/chat/new","/native/chat/new"),
        ("/native/search?q=Visible","/native/search"),
        ("/native/settings","/native/settings"),
        (chat.as_str(),"/native/chat/native-one"),
        (customize.as_str(),"/native/chat/native-one"),
    ] {
        let (status,html)=body(&app,get(path)).await;assert_eq!(status,StatusCode::OK);
        let nav=html.split_once("<nav aria-label=\"Workspace navigation\">").unwrap().1.split_once("</nav>").unwrap().0;
        let quick=html.split_once(r#"<nav class="sidebar-quick-actions" aria-label="Quick conversation actions">"#).unwrap().1.split_once("</nav>").unwrap().0;
        let navigation=format!("{quick}{nav}");
        assert_eq!(navigation.matches("aria-current=\"page\"").count(),1,"{path}");
        let current=navigation.split("<a ").find(|item|item.split('>').next().unwrap_or("").contains("aria-current=\"page\"")).unwrap();
        assert!(current.split('>').next().unwrap_or("").contains(&format!("href=\"{expected}\"")),"{path}");
        assert!(html.contains(".sidebar nav a:focus-visible"));
        assert!(html.contains("flex-direction:column;flex-wrap:nowrap;align-items:stretch"));
        if expected=="/native/chat/native-one" {
            assert!(current.contains("aria-label=\"Visible &lt;one&gt;\""));
            assert!(html.contains(r#"<aside class="artifact-dock""#));
            assert!(html.contains("workspace-drawer agent-popover"));
        }
        assert!(!navigation.contains("aria-current=\"page\" aria-disabled=\"true\""));
    }
}

#[tokio::test]
async fn native_search_explicit_bounded_title_only_results_and_old_session_navigation() {
    let (_home,app,state,_,_,_)=fixture().await;
    use nero_agent::session_scope::{create_http_session,open_existing_http_db};
    create_http_session(&state.nero_home,"old-target","Distinct old title",None).unwrap();
    let conn=open_existing_http_db(&state.nero_home,true).unwrap().0;
    conn.execute("UPDATE sessions SET updated_at='2000-01-01T00:00:00Z',system_prompt='SECRET_SEARCH_SYSTEM' WHERE id='old-target'",[]).unwrap();
    conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES('old-target','system','SECRET_SEARCH_MESSAGE','fixture')",[]).unwrap();
    for i in 0..105 {create_http_session(&state.nero_home,&format!("newer-{i}"),"Recent title",None).unwrap();}
    let result_list=|html:&str|html.split_once("<ul class=\"session-list\">").unwrap().1.split_once("</ul>").unwrap().0.to_owned();
    let (status,html)=body(&app,get("/native/search")).await;assert_eq!(status,StatusCode::OK);assert!(result_list(&html).contains("Enter a title"));assert!(!result_list(&html).contains("/native/chat/"));
    let (status,html)=body(&app,get("/native/search?q=distinct%20old")).await;assert_eq!(status,StatusCode::OK);
    assert!(result_list(&html).contains("Distinct old title"));assert!(!html.contains("SECRET_SEARCH"));
    let (_,html)=body(&app,get("/native/search?q=Recent")).await;assert_eq!(result_list(&html).matches("/native/chat/").count(),100);
    for q in ["SECRET_SEARCH_SYSTEM","SECRET_SEARCH_MESSAGE","Not%20a%20native%20conversation"] {
        let (_,html)=body(&app,get(&format!("/native/search?q={q}"))).await;assert!(result_list(&html).contains("No matching native conversations"));
    }
    assert_eq!(body(&app,get("/native/search?q=%0A")).await.0,StatusCode::BAD_REQUEST);
    assert_eq!(body(&app,get(&format!("/native/search?q={}","a".repeat(101)))).await.0,StatusCode::BAD_REQUEST);
    let (status,html)=body(&app,get("/native/chat/old-target")).await;assert_eq!(status,StatusCode::OK);
    assert!(html.contains(r#"href="/native/chat/old-target" aria-label="Distinct old title" title="Distinct old title" aria-current="page""#));
    assert!(!html.contains("SECRET_SEARCH"));
}

#[tokio::test]
async fn native_rename_title_only_explicit_scoped_and_preserves_preview(){
    use nero_agent::session_scope::{snapshot_http_session,open_existing_http_db,rename_http_session};
    let (_home,app,state,first,_,_)=fixture().await;
    let before=snapshot_http_session(&state.nero_home,"native-one").unwrap();
    let conn=open_existing_http_db(&state.nero_home,false).unwrap().0;
    let metadata=||conn.query_row("SELECT model,platform,created_at,updated_at,message_count,system_prompt FROM sessions WHERE id='native-one'",[],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,Option<String>>(5)?))).unwrap();
    let original=metadata();let path=format!("/native/chat/native-one?tabs={first}&active={first}");
    fn token(html:&str)->String{
        let marker="/rename\"><input type=\"hidden\" name=\"rename_ticket\" value=\"";
        let start=html.find(marker).unwrap()+marker.len();html[start..].split('"').next().unwrap().into()
    }
    let form=|id:&str,ticket:&str,title:&str,origin:&str,extra:&str|Request::builder().method("POST").uri(format!("/native/chat/{id}/rename"))
        .header(header::HOST,"127.0.0.1:8080").header(header::ORIGIN,origin).header(header::CONTENT_TYPE,"application/x-www-form-urlencoded")
        .extension(ConnectInfo("127.0.0.1:54321".parse::<SocketAddr>().unwrap()))
        .body(Body::from(format!("rename_ticket={ticket}&title={title}&tabs={first}&active={first}{extra}"))).unwrap();
    const ORIGIN:&str="http://127.0.0.1:8080";
    let (_,html)=body(&app,get(&path)).await;let ticket=token(&html);
    assert!(html.contains("<summary aria-label=\"Rename conversation\" title=\"Rename conversation\">")&&html.contains("value=\"Visible &lt;one&gt;\""));assert!(!html.contains("Delete conversation"));
    assert_eq!(snapshot_http_session(&state.nero_home,"native-one").unwrap().revision,before.revision);
    assert_eq!(body(&app,form("native-one",&ticket,"Rejected","https://other.invalid","")).await.0,StatusCode::FORBIDDEN);
    assert!(body(&app,form("native-one",&ticket,"Rejected",ORIGIN,"&scope=forged")).await.0.is_client_error());
    let wrong_field=Request::builder().method("POST").uri("/native/chat/native-one/rename")
        .header(header::HOST,"127.0.0.1:8080").header(header::ORIGIN,ORIGIN).header(header::CONTENT_TYPE,"application/x-www-form-urlencoded")
        .extension(ConnectInfo("127.0.0.1:54321".parse::<SocketAddr>().unwrap()))
        .body(Body::from(format!("ticket={ticket}&title=Rejected"))).unwrap();
    assert!(body(&app,wrong_field).await.0.is_client_error());
    let r=app.clone().oneshot(form("native-one",&ticket,"New%20%3Ctitle%3E",ORIGIN,"")).await.unwrap();
    assert_eq!(r.status(),StatusCode::SEE_OTHER);assert_eq!(r.headers()[header::LOCATION].to_str().unwrap(),path);
    let after=snapshot_http_session(&state.nero_home,"native-one").unwrap();assert_eq!(after.title.as_deref(),Some("New <title>"));assert_eq!(metadata(),original);
    assert_eq!(before.messages.len(),after.messages.len());for(a,b)in before.messages.iter().zip(after.messages.iter()){assert_eq!((&a.id,&a.role,&a.content,&a.tool_call_id,&a.tool_calls,&a.created_at),(&b.id,&b.role,&b.content,&b.tool_call_id,&b.tool_calls,&b.created_at));}
    assert_eq!(body(&app,form("native-one",&ticket,"Replay",ORIGIN,"")).await.0,StatusCode::CONFLICT);
    let (_,html)=body(&app,get(&path)).await;assert!(html.contains("New &lt;title&gt;")&&html.contains("artifact-dock"));let ticket=token(&html);
    assert_eq!(body(&app,form("foreign-cli",&ticket,"Forbidden",ORIGIN,"")).await.0,StatusCode::CONFLICT);
    let (_,html)=body(&app,get(&path)).await;let ticket=token(&html);
    rename_http_session(&state.nero_home,"native-one","Concurrent rename").unwrap();
    assert_eq!(body(&app,form("native-one",&ticket,"Stale",ORIGIN,"")).await.0,StatusCode::CONFLICT);
    let (_,html)=body(&app,get(&path)).await;let ticket=token(&html);
    assert_eq!(body(&app,form("native-one",&ticket,"bad%0Atitle",ORIGIN,"")).await.0,StatusCode::BAD_REQUEST);
    let (_,html)=body(&app,get(&path)).await;let ticket=token(&html);
    let _=body(&app,get("/native/chat/native-two")).await;
    assert_eq!(body(&app,form("native-one",&ticket,"Wrong%20view",ORIGIN,"")).await.0,StatusCode::CONFLICT);
    assert_eq!(snapshot_http_session(&state.nero_home,"native-one").unwrap().title.as_deref(),Some("Concurrent rename"));
    assert_eq!(metadata(),original);
    let foreign:String=conn.query_row("SELECT title FROM sessions WHERE id='foreign-cli'",[],|r|r.get(0)).unwrap();assert_eq!(foreign,"Not a native conversation");
}

#[cfg(unix)]
#[tokio::test]
async fn explicit_skill_compatibility_owner_local_counts_only_and_stale_selection(){
    use std::os::unix::fs::PermissionsExt;
    use nero_config::private_file::write_private_file;
    let home=tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
    let config="skills:\n  enabled: [plain, blocked, unsafe, /private/path]\n  disabled: [blocked]\n";
    write_private_file(&home.path().join("config.yaml"),config.as_bytes()).unwrap();
    for name in ["plain","blocked","unsafe"]{
        let root=home.path().join("skills").join(name);
        let description=if name=="unsafe"{"password: DO_NOT_SHOW_DESCRIPTION"}else{"Fixture guide & notes."};
        let markdown=format!("---\nname: {name}\ndescription: '{description}'\ndeps: [SECRET_DEPENDENCY]\nrequired_environment_variables: [SECRET_ENV_NAME]\n---\n# SECRET_SKILL_BODY\nUse `cat` with `grep` and PRIVATE_LINT_SOURCE.");
        write_private_file(&root.join("SKILL.md"),markdown.as_bytes()).unwrap();
        write_private_file(&root.join("references/reference-note.md"),b"SECRET_LINKED_CONTENT").unwrap();
        write_private_file(&root.join("scripts/helper.py"),b"SECRET_SCRIPT_NEVER_RUN").unwrap();
        write_private_file(&root.join("references/credentials.md"),b"SECRET_REFUSED_CONTENT").unwrap();
    }
    let before=std::fs::read(home.path().join("skills/plain/SKILL.md")).unwrap();
    let unsafe_before=std::fs::read(home.path().join("skills/unsafe/SKILL.md")).unwrap();
    let cfg:nero_config::GatewayConfig=serde_yaml::from_str(config).unwrap();
    let state=HttpServerState::build_with_nero_home(cfg,home.path().to_path_buf()).await.unwrap();
    state.session_persistence.persist_session("native-one",&[Message::assistant("Saved preview")],None,Some("http"),None,None).unwrap();
    state.session_persistence.persist_session("native-two",&[Message::assistant("Other synthetic session")],None,Some("http"),None,None).unwrap();
    let first:i64=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap().query_row("SELECT id FROM messages WHERE session_id='native-one'",[],|r|r.get(0)).unwrap();
    let app=nero_server::router(state.clone());
    let form=|base:&str,step:&str,token:&str,name:&str,origin:&str|Request::builder().method("POST").uri(format!("{base}/skills/{step}")).header(header::HOST,"127.0.0.1:8080").header(header::ORIGIN,origin).header(header::CONTENT_TYPE,"application/x-www-form-urlencoded")
        .extension(ConnectInfo("127.0.0.1:54321".parse::<SocketAddr>().unwrap()))
        .body(Body::from(if name.is_empty(){format!("skill_token={token}")}else{format!("skill_token={token}&name={name}")})).unwrap();
    fn token(html:&str,step:&str)->String{
        let marker=format!("/skills/{step}\"><input type=\"hidden\" name=\"skill_token\" value=\"");
        let start=html.find(&marker).unwrap()+marker.len();html[start..].split('"').next().unwrap().into()
    }
    let desc_form=|base:&str,token:&str,origin:&str,extra:&str|Request::builder().method("POST").uri(format!("{base}/skills/description"))
        .header(header::HOST,"127.0.0.1:8080").header(header::ORIGIN,origin).header(header::CONTENT_TYPE,"application/x-www-form-urlencoded")
        .extension(ConnectInfo("127.0.0.1:54321".parse::<SocketAddr>().unwrap()))
        .body(Body::from(format!("description_token={token}{extra}"))).unwrap();
    fn desc_token(html:&str)->String{
        let marker="/skills/description\"><input type=\"hidden\" name=\"description_token\" value=\"";
        let start=html.find(marker).unwrap()+marker.len();html[start..].split('"').next().unwrap().into()
    }
    const ORIGIN:&str="http://127.0.0.1:8080";
    let (_,html)=body(&app,get("/native/settings")).await;
    assert!(html.contains("Load skill compatibility")&&!html.contains("Declared requirement categories:")&&!html.contains("Advisory findings:"));
    let start=token(&html,"load");
    assert_eq!(body(&app,form("/native/settings","load",&start,"","https://wrong.invalid")).await.0,StatusCode::FORBIDDEN);
    let(status,html)=body(&app,form("/native/settings","load",&start,"",ORIGIN)).await;assert_eq!(status,StatusCode::OK);
    assert!(html.contains("<option value=\"plain\">")&&!html.contains("<option value=\"blocked\">")&&!html.contains("/private/path"));
    assert!(!html.contains("Declared requirement categories:")&&!html.contains("Advisory findings:"));
    let choose=token(&html,"select");
    assert_eq!(body(&app,form("/native/settings","select",&choose,"blocked",ORIGIN)).await.0,StatusCode::BAD_REQUEST);
    let (_,html)=body(&app,get("/native/settings")).await;let start=token(&html,"load");
    let (_,html)=body(&app,form("/native/settings","load",&start,"",ORIGIN)).await;let choose=token(&html,"select");
    let(status,html)=body(&app,form("/native/settings","select",&choose,"plain",ORIGIN)).await;assert_eq!(status,StatusCode::OK);
    for label in ["Needs owner review","Declared requirement categories: 2","Reference text candidates: 1","Script / executable artifacts: 1","Unreviewed entries: 1","not a compatibility verdict","Advisory source lint","Advisory findings: 6","Warning · Missing metadata fields: 3","Warning · Missing usage section: 1","Warning · Shell utility references: 2","not a safety verdict or compatibility guarantee"]{assert!(html.contains(label),"{label}");}
    for hidden in ["Fixture guide &amp; notes.","SECRET_DEPENDENCY","SECRET_ENV_NAME","SECRET_SKILL_BODY","SECRET_LINKED_CONTENT","SECRET_SCRIPT_NEVER_RUN","reference-note.md","helper.py","credentials.md","SECRET_REFUSED_CONTENT","required_environment_variables","PRIVATE_LINT_SOURCE","`cat`","`grep`","missing-metadata","shell-utility-reference"]{assert!(!html.contains(hidden),"{hidden}");}
    assert!(html.contains("Review description (read only)")&&!html.contains("Reviewed description (read only)"));
    let description=desc_token(&html);
    assert_eq!(body(&app,desc_form("/native/settings",&description,"https://wrong.invalid","")).await.0,StatusCode::FORBIDDEN);
    assert!(body(&app,desc_form("/native/settings",&description,ORIGIN,"&name=unsafe")).await.0.is_client_error());
    let(status,html)=body(&app,desc_form("/native/settings",&description,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("Reviewed description (read only)")&&html.contains("Fixture guide &amp; notes."));
    assert!(html.contains("Description characters: 22 · Suggested budget: 60"));
    for hidden in ["SECRET_SKILL_BODY","SECRET_DEPENDENCY","SECRET_ENV_NAME","sha256:","DO_NOT_SHOW_DESCRIPTION","description_token"]{assert!(!html.contains(hidden),"{hidden}");}
    assert_eq!(body(&app,desc_form("/native/settings",&description,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    assert_eq!(body(&app,form("/native/settings","select",&choose,"plain",ORIGIN)).await.0,StatusCode::CONFLICT);
    // The separate explicit description read refuses guarded text, not just
    // arbitrary content in the original compatibility report.
    let (_,html)=body(&app,get("/native/settings")).await;let start=token(&html,"load");
    let (_,html)=body(&app,form("/native/settings","load",&start,"",ORIGIN)).await;let choose=token(&html,"select");
    let(status,html)=body(&app,form("/native/settings","select",&choose,"unsafe",ORIGIN)).await;
    assert_eq!(status,StatusCode::OK);assert!(!html.contains("DO_NOT_SHOW_DESCRIPTION"));
    let (status,html)=body(&app,desc_form("/native/settings",&desc_token(&html),ORIGIN,"")).await;
    assert!(status.is_client_error()||status.is_server_error());assert!(!html.contains("DO_NOT_SHOW_DESCRIPTION"));
    let base="/native/chat/native-one/settings";let url=format!("{base}?tabs={first}&active={first}");
    let (_,html)=body(&app,get(&url)).await;let start=token(&html,"load");
    let (_,html)=body(&app,form(base,"load",&start,"",ORIGIN)).await;let choose=token(&html,"select");
    let(status,html)=body(&app,form(base,"select",&choose,"plain",ORIGIN)).await;assert_eq!(status,StatusCode::OK);
    assert!(html.contains("artifact-dock")&&html.contains("value=\"customize\" checked")&&html.contains("Needs owner review")&&html.contains("Advisory findings: 6"));
    let (status,html)=body(&app,desc_form(base,&desc_token(&html),ORIGIN,"")).await;
    assert_eq!(status,StatusCode::OK);
    assert!(html.contains("artifact-dock")&&html.contains("value=\"customize\" checked")&&html.contains("Fixture guide &amp; notes."));
    let (_,html)=body(&app,get(&url)).await;let start=token(&html,"load");
    let (_,html)=body(&app,form(base,"load",&start,"",ORIGIN)).await;let choose=token(&html,"select");
    let(_,html)=body(&app,form(base,"select",&choose,"plain",ORIGIN)).await;let description=desc_token(&html);
    assert!(html.contains("description-active")&&html.contains("Close workspace or clear the review before changing sections."));
    let marker="class=\"workspace-close\" href=\"";let start=html.find(marker).unwrap()+marker.len();
    let close=html[start..].split('"').next().unwrap().replace("&amp;","&");
    let(status,closed)=body(&app,get(&close)).await;
    assert_eq!(status,StatusCode::OK);assert!(closed.contains("artifact-dock")&&!closed.contains("Fixture guide &amp; notes.")&&!closed.contains("description_token"));
    assert_eq!(body(&app,desc_form(base,&description,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    let (_,html)=body(&app,get(&url)).await;let start=token(&html,"load");
    let (_,html)=body(&app,form(base,"load",&start,"",ORIGIN)).await;let choose=token(&html,"select");
    let(_,html)=body(&app,form(base,"select",&choose,"plain",ORIGIN)).await;let description=desc_token(&html);
    let (_,other)=body(&app,get("/native/chat/native-two")).await;
    assert!(!other.contains("Fixture guide &amp; notes."));
    assert_eq!(body(&app,desc_form(base,&description,ORIGIN,"")).await.0,StatusCode::CONFLICT);
    let (_,html)=body(&app,get(&url)).await;let start=token(&html,"load");
    let (_,html)=body(&app,form(base,"load",&start,"",ORIGIN)).await;let choose=token(&html,"select");
    let (_,other)=body(&app,get("/native/chat/native-two")).await;
    assert!(!other.contains("Advisory findings:"));
    assert_eq!(body(&app,form(base,"select",&choose,"plain",ORIGIN)).await.0,StatusCode::CONFLICT);
    // A same-description body change invalidates the full raw stamp.
    let (_,html)=body(&app,get("/native/settings")).await;let start=token(&html,"load");
    let (_,html)=body(&app,form("/native/settings","load",&start,"",ORIGIN)).await;let choose=token(&html,"select");
    let (_,html)=body(&app,form("/native/settings","select",&choose,"plain",ORIGIN)).await;let description=desc_token(&html);
    let plain=home.path().join("skills/plain");let file=plain.join("SKILL.md");
    let mut changed=before.clone();changed.extend_from_slice(b"\nChanged synthetic body.");write_private_file(&file,&changed).unwrap();
    let(status,html)=body(&app,desc_form("/native/settings",&description,ORIGIN,"")).await;
    assert_eq!(status,StatusCode::CONFLICT);assert!(!html.contains("Fixture guide")&&!html.contains("Changed synthetic body"));
    write_private_file(&file,&before).unwrap();
    // Resolving the same bare name at a moved alias/stored path cannot reuse
    // the metadata review, even when every raw file byte is unchanged.
    let (_,html)=body(&app,get("/native/settings")).await;let start=token(&html,"load");
    let (_,html)=body(&app,form("/native/settings","load",&start,"",ORIGIN)).await;let choose=token(&html,"select");
    let (_,html)=body(&app,form("/native/settings","select",&choose,"plain",ORIGIN)).await;let description=desc_token(&html);
    let alias=home.path().join("skills/moved");std::fs::create_dir(&alias).unwrap();
    std::fs::set_permissions(&alias,std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::rename(&plain,alias.join("plain")).unwrap();
    let(status,html)=body(&app,desc_form("/native/settings",&description,ORIGIN,"")).await;
    assert!(status.is_client_error()||status.is_server_error());assert!(!html.contains("Fixture guide")&&!html.contains("skills/moved"));
    std::fs::rename(alias.join("plain"),&plain).unwrap();std::fs::remove_dir(alias).unwrap();
    // Profile change after selection but before the extra read fails closed.
    let (_,html)=body(&app,get("/native/settings")).await;let start=token(&html,"load");
    let (_,html)=body(&app,form("/native/settings","load",&start,"",ORIGIN)).await;let choose=token(&html,"select");
    let (_,html)=body(&app,form("/native/settings","select",&choose,"plain",ORIGIN)).await;let description=desc_token(&html);
    write_private_file(&home.path().join("config.yaml"),format!("{config}\n").as_bytes()).unwrap();
    let(status,html)=body(&app,desc_form("/native/settings",&description,ORIGIN,"")).await;
    assert!(status.is_client_error()||status.is_server_error());assert!(!html.contains("Fixture guide"));
    write_private_file(&home.path().join("config.yaml"),config.as_bytes()).unwrap();
    assert_eq!(std::fs::read(home.path().join("skills/plain/SKILL.md")).unwrap(),before);
    assert_eq!(std::fs::read(home.path().join("skills/unsafe/SKILL.md")).unwrap(),unsafe_before);
    assert_eq!(std::fs::read_to_string(home.path().join("config.yaml")).unwrap(),config);
    assert_eq!(std::fs::read_to_string(home.path().join("skills/plain/scripts/helper.py")).unwrap(),"SECRET_SCRIPT_NEVER_RUN");
}

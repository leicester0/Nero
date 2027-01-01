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

// Actual local TCP websocket fixture; no additional client dependency,
// external connection or credentials. Fixed frames only.
async fn fixture_ws(addr:std::net::SocketAddr,path:&str)->(tokio::net::TcpStream,String){
    use tokio::io::{AsyncReadExt,AsyncWriteExt};
    let mut stream=tokio::net::TcpStream::connect(addr).await.unwrap();
    let request=format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let header=tokio::time::timeout(Duration::from_secs(3),async{
        let mut bytes=Vec::new();
        while !bytes.ends_with(b"\r\n\r\n"){
            assert!(bytes.len()<8192);
            bytes.push(stream.read_u8().await.unwrap());
        }
        String::from_utf8(bytes).unwrap()
    }).await.unwrap();
    (stream,header)
}
async fn fixture_ws_frame(stream:&mut tokio::net::TcpStream)->(u8,Vec<u8>){
    use tokio::io::AsyncReadExt;
    tokio::time::timeout(Duration::from_secs(3),async{
        let a=stream.read_u8().await.unwrap();let b=stream.read_u8().await.unwrap();
        assert_ne!(a&0x80,0,"expected final fixture frame");
        assert_eq!(b&0x80,0,"server frame not masked");
        let size=match b&0x7f{
            126=>stream.read_u16().await.unwrap() as usize,
            127=>panic!("oversized synthetic frame"),
            n=>n as usize,
        };
        assert!(size<=4096);let mut data=vec![0;size];stream.read_exact(&mut data).await.unwrap();
        (a&0x0f,data)
    }).await.unwrap()
}
async fn fixture_ws_send(stream:&mut tokio::net::TcpStream,text:&str){
    use tokio::io::AsyncWriteExt;
    assert!(text.len()<126);let mask=[1u8,2,3,4];
    let mut data=vec![0x81,0x80|text.len() as u8];data.extend(mask);
    data.extend(text.bytes().enumerate().map(|(i,b)|b^mask[i%4]));
    stream.write_all(&data).await.unwrap();
}
#[tokio::test(flavor="multi_thread",worker_threads=2)]
async fn explicit_conversation_choice_blocks_generic_rest_ws_and_existing_connections(){
    use nero_config::local_model_setup::{review_conversation_default,save,ConversationChoice};
    use nero_core::traits::AgentService;
    let t=tempfile::tempdir().unwrap();let home=t.path().canonicalize().unwrap();
    std::fs::set_permissions(&home,std::fs::Permissions::from_mode(0o700)).unwrap();
    initialize_http_db(&home).unwrap();create_http_session(&home,"owned","Owned",None).unwrap();
    let mut config=nero_config::GatewayConfig::default();
    config.home_dir=Some(home.to_string_lossy().into());
    config.model=Some("fixture:fixture".into());config.native_reviewed_agent=true;
    config.agent.background_review_enabled=false;
    config.llm_providers.insert("fixture".into(),nero_config::LlmProviderConfig{base_url:Some("http://127.0.0.1:32123/v1".into()),..Default::default()});
    nero_config::private_file::write_private_file(&home.join("config.yaml"),serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
    let factories=Arc::new(AtomicUsize::new(0));
    let provider=Arc::new(FixtureProvider{started:Notify::new(),release:Semaphore::new(0),calls:AtomicUsize::new(0)});
    let mk=|cfg:&nero_config::GatewayConfig|{
        let p=provider.clone();let n=factories.clone();
        Arc::new(LocalAgentService::new_with_provider_factory(Arc::new(cfg.clone()),Arc::new(nero_tools::ToolRegistry::new()),
            Arc::new(SessionPersistence::new(&home)),Arc::new(move|_,_|{n.fetch_add(1,Ordering::SeqCst);p.clone()})).with_http_session_scope(home.clone()))
    };
    let service=mk(&config);
    let app=nero_server::router(HttpServerState::build_with_agent_service(config.clone(),service.clone()).await.unwrap());
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let addr=listener.local_addr().unwrap();
    let serving=app.clone();let server=tokio::spawn(async move{axum::serve(listener,serving).await.unwrap();});
    // Existing legacy OnDemand mode retains generic websocket admission.
    let(mut ordinary,head)=fixture_ws(addr,"/v1/ws/owned").await;assert!(head.starts_with("HTTP/1.1 101"));
    let(mut streaming,head)=fixture_ws(addr,"/v1/ws-stream/owned").await;assert!(head.starts_with("HTTP/1.1 101"));
    assert_eq!(fixture_ws_frame(&mut ordinary).await.0,1);assert_eq!(fixture_ws_frame(&mut streaming).await.0,1);
    // Explicit selection now exists on disk: both already-connected sockets
    // must refuse their next request, even without a server restart latch.
    save(&home,review_conversation_default(&home,ConversationChoice::AgentDefault).unwrap()).unwrap();
    fixture_ws_send(&mut ordinary,"blocked legacy request").await;assert_eq!(fixture_ws_frame(&mut ordinary).await.0,8);
    fixture_ws_send(&mut streaming,"blocked legacy streaming request").await;assert_eq!(fixture_ws_frame(&mut streaming).await.0,8);
    for path in ["/v1/ws/owned","/v1/ws-stream/owned"]{let(_,head)=fixture_ws(addr,path).await;assert!(head.starts_with("HTTP/1.1 409"));}
    assert_eq!(send(&app,"blocked legacy REST").await,StatusCode::CONFLICT);
    let response=app.clone().oneshot(Request::builder().method("POST").uri("/v1/commands")
        .header("content-type","application/json").body(Body::from(json!({"session_id":"owned","command":"fixture"}).to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(),StatusCode::CONFLICT);
    // Scoped service independently rechecks before claim/provider factory.
    assert!(service.send_message("owned","direct old service",Default::default()).await.is_err());
    assert!(service.send_message_stream("owned","direct old stream",Default::default(),Arc::new(|_|{})).await.is_err());
    for choice in [ConversationChoice::AgentDefault,ConversationChoice::ChatOnly]{
        if choice==ConversationChoice::ChatOnly{save(&home,review_conversation_default(&home,choice).unwrap()).unwrap();}
        let loaded:nero_config::GatewayConfig=serde_yaml::from_slice(&std::fs::read(home.join("config.yaml")).unwrap()).unwrap();
        let service=mk(&loaded);
        let fresh=nero_server::router(HttpServerState::build_with_agent_service(loaded,service.clone()).await.unwrap());
        assert_eq!(send(&fresh,"explicit profile generic REST").await,StatusCode::CONFLICT);
        assert!(service.send_message("owned","explicit profile direct service",Default::default()).await.is_err());
    }
    assert_eq!(factories.load(Ordering::SeqCst),0);assert_eq!(provider.calls.load(Ordering::SeqCst),0);
    assert!(snapshot_http_session(&home,"owned").unwrap().messages.is_empty());
    server.abort();
}

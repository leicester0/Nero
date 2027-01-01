//! Short selected-listener mode admission. Shared across the native reviewed
//! Agent and UTC capture/reply routes. Never hold this mutex across inference.
//! Actual managers retain exact phase/worker ownership and durable claims.
use crate::HttpServerState;
use std::sync::{Arc,atomic::{AtomicUsize,Ordering}};
use axum::{extract::{Request,State},http::{Method,StatusCode},middleware::Next,response::{IntoResponse,Response}};

pub(crate) fn lock(state:&HttpServerState)->Result<std::sync::MutexGuard<'_,()>,Response>{
    state.native_mode_admission.lock().map_err(|_|conflict())
}
pub(crate) fn conflict()->Response{
    (StatusCode::CONFLICT,"Finish or close the previous native Agent or UTC operation before changing modes.").into_response()
}
/// Actual listener-owned reservation for ordinary/legacy dispatch or
/// independent local mutation. Covers the pre-claim/parse/validation
/// interval and the entire awaited operation. Acquired
/// under the same short mode mutex as reviewed Agent/UTC starts; no mutex
/// guard survives an await and abort drops the lease with the actual future.
/// The existing durable claim remains the cross-process authority.
pub(crate) struct NonSkillDispatchLease(Arc<AtomicUsize>);
impl Drop for NonSkillDispatchLease{
    fn drop(&mut self){
        // One noncloneable lease per checked increment. No wraparound.
        let _=self.0.fetch_update(Ordering::AcqRel,Ordering::Acquire,|n|n.checked_sub(1));
    }
}
pub(crate) fn reserve_non_skill_dispatch(state:&HttpServerState)->Result<NonSkillDispatchLease,Response>{
    let admission=lock(state)?;
    reserve_non_skill_while_locked(state,&admission)
}
/// An existing short synchronous mode-locked transition (e.g. reviewed
/// model save) must not recursively acquire the same mutex.
pub(crate) fn reserve_non_skill_while_locked(state:&HttpServerState,_admission:&std::sync::MutexGuard<'_,()>)->Result<NonSkillDispatchLease,Response>{
    if state.native_skill_receipts.blocked(){return Err(conflict());}
    state.native_non_skill_dispatch.fetch_update(Ordering::AcqRel,Ordering::Acquire,|n|n.checked_add(1))
        .map_err(|_|conflict())?;
    Ok(NonSkillDispatchLease(state.native_non_skill_dispatch.clone()))
}
/// Actual dashboard ingress guard. Every state-mutating method is
/// reserved before handler/body extraction and held through completion;
/// keep ordinary read-only GET/HEAD/OPTIONS (including health/list via
/// other routers) independent. POST metadata actions also reserve to
/// avoid accidentally widening authority when a handler evolves.
pub(crate) async fn dashboard_mutation_gate(State(state):State<HttpServerState>,req:Request,next:Next)->Response{
    if req.method()==Method::GET||req.method()==Method::HEAD||req.method()==Method::OPTIONS{
        return next.run(req).await;
    }
    let _mutation=match reserve_non_skill_dispatch(&state){Ok(lease)=>lease,Err(response)=>return response};
    next.run(req).await
}
pub(crate) fn non_skill_dispatch_idle(state:&HttpServerState)->bool{
    state.native_non_skill_dispatch.load(Ordering::Acquire)==0
}
pub(crate) fn utc_allowed(state:&HttpServerState)->bool{
    !state.native_skill_receipts.blocked()&&!crate::native_model_setup_web::restart_required(state)&&crate::native_reviewed_agent_web::ordinary_allowed(state)
}
pub(crate) fn utc_idle(state:&HttpServerState)->bool{
    state.native_utc.as_ref().is_none_or(|manager|manager.idle())
}
/// Include actual retained claim state, not merely a manager display phase.
/// The expiry path may drop a pending claim just after clearing its phase;
/// refusing live durable claims closes that narrow cleanup window.
pub(crate) fn agent_start_allowed(state:&HttpServerState)->bool{
    if !non_skill_dispatch_idle(state)||state.native_skill_receipts.blocked()||!utc_idle(state)||crate::native_model_setup_web::restart_required(state){return false;}
    let Ok((conn,_))=nero_agent::session_scope::open_existing_http_db(&state.nero_home,false)else{return false;};
    let claims=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",[],|r|r.get::<_,bool>(0));
    match claims{
        Ok(false)=>true,
        Ok(true)=>matches!(conn.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE expires_at>?1)",[chrono::Utc::now().timestamp()],|r|r.get::<_,bool>(0)),Ok(false)),
        Err(_)=>false,
    }
}

#[cfg(all(test,unix))]
mod tests{
    use super::*;
    use axum::{body::Body,http::{Request,StatusCode},extract::ConnectInfo,Router};
    use nero_core::{AgentError,Message,StreamChunk,traits::{AgentService,AgentOverrides,AgentReply}};
    use std::{os::unix::fs::PermissionsExt,path::{Path,PathBuf},time::Duration};
    use tokio::sync::{Notify,Semaphore};
    use tower::ServiceExt;

    /// Synthetic ingress can stop before taking a durable claim. It never
    /// performs an actual provider or tool action; its exact home contract
    /// lets this fixture measure the pre-claim interval, not model execution.
    struct BeforeClaim{
        home:PathBuf,started:Notify,release:Semaphore,calls:AtomicUsize,
    }
    #[async_trait::async_trait]
    impl AgentService for BeforeClaim{
        fn owns_native_http_turn_claims(&self,home:&Path)->bool{home==self.home}
        async fn send_message(&self,_:&str,_:&str,_:AgentOverrides)->Result<AgentReply,AgentError>{
            self.calls.fetch_add(1,Ordering::SeqCst);self.started.notify_one();
            self.release.acquire().await.unwrap().forget();
            Err(AgentError::Config("Synthetic refusal before dispatch".into()))
        }
        async fn send_message_stream(&self,session:&str,text:&str,overrides:AgentOverrides,
            _:Arc<dyn Fn(StreamChunk)+Send+Sync>)->Result<AgentReply,AgentError>{
            self.send_message(session,text,overrides).await
        }
        async fn get_session_messages(&self,_:&str)->Result<Vec<Message>,AgentError>{Ok(vec![])}
        async fn reset_session(&self,_:&str)->Result<(),AgentError>{Err(AgentError::Config("Synthetic refusal".into()))}
    }
    async fn fixture()->(tempfile::TempDir,HttpServerState,Arc<BeforeClaim>){
        let temp=tempfile::tempdir().unwrap();
        let home=temp.path().canonicalize().unwrap();
        std::fs::set_permissions(&home,std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config=nero_config::GatewayConfig::default();config.home_dir=Some(home.to_string_lossy().into());
        let endpoint=Arc::new(BeforeClaim{home:home.clone(),started:Notify::new(),release:Semaphore::new(0),calls:AtomicUsize::new(0)});
        let state=HttpServerState::build_with_agent_service(config,endpoint.clone()).await.unwrap();
        nero_agent::session_scope::create_http_session(&home,"owned","Fixture",None).unwrap();
        (temp,state,endpoint)
    }
    fn no_durable_claims(state:&HttpServerState)->bool{
        let (conn,_)=nero_agent::session_scope::open_existing_http_db(&state.nero_home,false).unwrap();
        let table=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",[],|r|r.get::<_,bool>(0)).unwrap();
        !table||conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get::<_,i64>(0)).unwrap()==0
    }
    fn assert_preclaim_blocked(state:&HttpServerState){
        let _guard=lock(state).ok().expect("mode admission");
        assert!(no_durable_claims(state),"fixture deliberately has not taken a claim");
        assert!(!non_skill_dispatch_idle(state));
        assert!(!agent_start_allowed(state),"reservation closes the actual pre-claim gap");
    }
    async fn await_idle(state:&HttpServerState){
        let deadline=std::time::Instant::now()+Duration::from_secs(3);
        while !non_skill_dispatch_idle(state){
            assert!(std::time::Instant::now()<deadline,"lease must remain until observed operation end, then release");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(agent_start_allowed(state));
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn non_skill_dispatch_actual_legacy_rest_and_command_cover_preclaim_and_abort(){
        let (_temp,state,endpoint)=fixture().await;
        let app=crate::router(state.clone());
        assert!(agent_start_allowed(&state));
        for (path,json,abort) in [
            ("/v1/sessions/owned/messages",serde_json::json!({"text":"synthetic"}),true),
            ("/v1/commands",serde_json::json!({"session_id":"owned","command":"synthetic"}),false),
        ]{
            let service=app.clone();
            let worker=tokio::spawn(async move{
                service.oneshot(Request::builder().method("POST").uri(path).header("content-type","application/json")
                    .body(Body::from(json.to_string())).unwrap()).await.unwrap()
            });
            tokio::time::timeout(Duration::from_secs(3),endpoint.started.notified()).await.unwrap();
            assert_preclaim_blocked(&state);
            if abort{worker.abort();assert!(worker.await.err().unwrap().is_cancelled());}
            else{endpoint.release.add_permits(1);assert_eq!(worker.await.unwrap().status(),StatusCode::INTERNAL_SERVER_ERROR);}
            await_idle(&state).await;
        }
        assert_eq!(endpoint.calls.load(Ordering::SeqCst),2);
        assert!(nero_agent::session_scope::snapshot_http_session(&state.nero_home,"owned").unwrap().messages.is_empty());
    }
    async fn ws_connect(addr:std::net::SocketAddr,path:&str)->tokio::net::TcpStream{
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        let mut stream=tokio::net::TcpStream::connect(addr).await.unwrap();
        let request=format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let head=tokio::time::timeout(Duration::from_secs(3),async{
            let mut head=Vec::new();
            while !head.ends_with(b"\r\n\r\n")&&head.len()<8192{head.push(stream.read_u8().await.unwrap());}
            head
        }).await.unwrap();
        assert!(head.starts_with(b"HTTP/1.1 101"));
        stream
    }
    async fn ws_frame(stream:&mut tokio::net::TcpStream,opcode:u8,payload:&[u8]){
        use tokio::io::AsyncWriteExt;
        assert!(payload.len()<126);
        let mask=[1,2,3,4];let mut frame=vec![0x80|opcode,0x80|payload.len() as u8];
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i,b)|*b^mask[i%4]));
        stream.write_all(&frame).await.unwrap();
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn non_skill_dispatch_actual_legacy_ws_and_stream_producer_hold_preclaim_until_end(){
        let (_temp,state,endpoint)=fixture().await;
        let app=crate::router(state.clone());
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let addr=listener.local_addr().unwrap();
        let server=tokio::spawn(async move{axum::serve(listener,app).await.unwrap();});
        let mut socket=ws_connect(addr,"/v1/ws/owned").await;
        ws_frame(&mut socket,1,b"fixture").await;
        tokio::time::timeout(Duration::from_secs(3),endpoint.started.notified()).await.unwrap();
        assert_preclaim_blocked(&state);
        endpoint.release.add_permits(1);await_idle(&state).await;
        ws_frame(&mut socket,8,&[]).await;drop(socket);
        let mut socket=ws_connect(addr,"/v1/ws-stream/owned").await;
        ws_frame(&mut socket,1,b"fixture stream").await;
        tokio::time::timeout(Duration::from_secs(3),endpoint.started.notified()).await.unwrap();
        assert_preclaim_blocked(&state);
        // Existing WS stream lifecycle aborts and joins its actual producer.
        ws_frame(&mut socket,8,&[]).await;drop(socket);await_idle(&state).await;
        assert_eq!(endpoint.calls.load(Ordering::SeqCst),2);
        assert!(no_durable_claims(&state));server.abort();
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_listener_mutation_actual_dashboard_pre_body_reservation_commit_or_abort(){
        use axum::body::Bytes;
        use std::convert::Infallible;
        let (_temp,state,_endpoint)=fixture().await;
        let config=state.nero_home.join("config.yaml");
        nero_config::private_file::write_private_file(&config,b"model: original-fixture\n").unwrap();
        let app=crate::router(state.clone());
        for abort in [true,false]{
            let started=Arc::new(Notify::new());
            let release=Arc::new(Semaphore::new(0));
            let announced=started.clone();
            let unpause=release.clone();
            let body=Body::from_stream(futures::stream::once(async move{
                // The actual dashboard handler waits for the remaining
                // body; no config mutation or claim has happened yet.
                announced.notify_one();
                unpause.acquire().await.unwrap().forget();
                Ok::<_,Infallible>(Bytes::from_static(br#"{"yaml_text":"model: updated-fixture\n"}"#))
            }));
            let service=app.clone();
            let worker=tokio::spawn(async move{
                service.oneshot(Request::builder().method("PUT").uri("/api/config/raw")
                    .header("content-type","application/json").body(body).unwrap()).await.unwrap()
            });
            tokio::time::timeout(Duration::from_secs(3),started.notified()).await.unwrap();
            assert_preclaim_blocked(&state);
            assert_eq!(std::fs::read(&config).unwrap(),b"model: original-fixture\n");
            // Read-only health/status/list do not acquire a mutation lease
            // or wait for this paused ingress.
            for path in ["/health","/v1/sessions","/api/sessions"]{
                let response=tokio::time::timeout(Duration::from_secs(3),app.clone().oneshot(Request::builder().uri(path)
                    .body(Body::empty()).unwrap())).await.unwrap().unwrap();
                assert_eq!(response.status(),StatusCode::OK);
            }
            if abort{
                worker.abort();assert!(worker.await.err().unwrap().is_cancelled());
                assert_eq!(std::fs::read(&config).unwrap(),b"model: original-fixture\n");
            }else{
                release.add_permits(1);
                assert_eq!(worker.await.unwrap().status(),StatusCode::OK);
                assert_eq!(std::fs::read(&config).unwrap(),b"model: updated-fixture\n");
            }
            await_idle(&state).await;
        }
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn non_skill_dispatch_actual_native_text_finishes_or_cancels_under_lease(){
        use axum::{Json,extract::State,routing::post};
        use serde_json::{json,Value};
        let temp=tempfile::tempdir().unwrap();let home=temp.path().canonicalize().unwrap();
        std::fs::set_permissions(&home,std::fs::Permissions::from_mode(0o700)).unwrap();
        let endpoint=Arc::new(BeforeClaim{home:home.clone(),started:Notify::new(),release:Semaphore::new(0),calls:AtomicUsize::new(0)});
        async fn reply(State(mock):State<Arc<BeforeClaim>>,Json(_):Json<Value>)->Json<Value>{
            mock.calls.fetch_add(1,Ordering::SeqCst);mock.started.notify_one();
            mock.release.acquire().await.unwrap().forget();
            Json(json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"fixture reply"}}]}))
        }
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let addr=listener.local_addr().unwrap();
        let app=Router::new().route("/v1/chat/completions",post(reply)).with_state(endpoint.clone());
        let server=tokio::spawn(async move{axum::serve(listener,app).await.unwrap();});
        let mut config=nero_config::GatewayConfig::default();config.model=Some("fixture:fixture-model".into());config.streaming.enabled=false;
        config.llm_providers.insert("fixture".into(),nero_config::LlmProviderConfig{base_url:Some(format!("http://{addr}/v1")),..Default::default()});
        let state=HttpServerState::build_with_nero_home(config,home.clone()).await.unwrap();
        nero_agent::session_scope::create_http_session(&home,"owned","Fixture",None).unwrap();
        let app=crate::router(state.clone());
        for abort in [false,true]{
            let snapshot=nero_agent::session_scope::snapshot_http_session(&home,"owned").unwrap();
            let ticket=crate::native_chat::composer(state.native_text.as_ref().ok().unwrap(),"owned",&snapshot).unwrap().ticket;
            let request=Request::builder().method("POST").uri("/native/chat/owned/send")
                .header("Host","127.0.0.1:8080").header("Origin","http://127.0.0.1:8080")
                .header("Content-Type","application/x-www-form-urlencoded")
                .extension(ConnectInfo("127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap()))
                .body(Body::from(format!("ticket={ticket}&text=fixture"))).unwrap();
            let app=app.clone();
            let worker=tokio::spawn(async move{app.oneshot(request).await.unwrap()});
            tokio::time::timeout(Duration::from_secs(3),endpoint.started.notified()).await.unwrap();
            assert!(!non_skill_dispatch_idle(&state));assert!(!agent_start_allowed(&state));
            if abort{worker.abort();assert!(worker.await.err().unwrap().is_cancelled());endpoint.release.add_permits(1);}
            else{endpoint.release.add_permits(1);assert_eq!(worker.await.unwrap().status(),StatusCode::SEE_OTHER);}
            await_idle(&state).await;
            assert_eq!(nero_agent::session_scope::snapshot_http_session(&home,"owned").unwrap().messages.len(),2);
        }
        assert_eq!(endpoint.calls.load(Ordering::SeqCst),2);server.abort();
    }
}

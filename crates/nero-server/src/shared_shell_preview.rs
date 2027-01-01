//! Held shared-front-end desktop preview listener. Not wired to the
//! production desktop or CLI. A fresh synthetic owner-private profile only;
//! never attach a second owner host to an existing real profile. No generic
//! command/dashboard routes or custom WebView origin. The normal native
//! router still enforces every original local/origin/approval/claim gate.
use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::{runtime::Runtime, sync::oneshot, task::JoinHandle};
use uuid::Uuid;

use crate::HttpServerState;
use nero_core::AgentError;

const BOOTSTRAP_PATH: &str = "/native/_shell/bootstrap";
const BOOTSTRAP_HEADER: &str = "x-nero-shell-bootstrap";
const COOKIE_PATH: &str = "/native";

fn unavailable() -> AgentError {
    AgentError::Config("The isolated shared-UI preview could not start safely".into())
}
fn deny() -> Response {
    let mut response = (StatusCode::FORBIDDEN, "Shared preview owner access refused.").into_response();
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
fn fresh_secret() -> String {
    // Two independent OS-random v4 UUIDs, not a user-visible identifier.
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}
fn secret_matches(actual: &[u8], expected: &[u8]) -> bool {
    if actual.len() != expected.len() { return false; }
    actual.iter().zip(expected).fold(0u8, |diff, (a,b)| diff | (a ^ b)) == 0
}
fn single_header<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

struct OwnerAdmission {
    accepting: bool,
    in_flight: usize,
    bootstrap: Option<String>,
}
struct OwnerAuth {
    addr: SocketAddr,
    cookie_name: String,
    cookie_value: String,
    admission: Mutex<OwnerAdmission>,
}
impl OwnerAuth {
    fn new(addr: SocketAddr) -> (Arc<Self>, String) {
        let bootstrap = fresh_secret();
        (Arc::new(Self {
            addr,
            // Cookies are host-, not port-scoped. A unique name and value
            // prevent accidental sharing; the isolated webview is also
            // restricted to this exact port and native-only route prefix.
            cookie_name: format!("nero_shell_{}", Uuid::new_v4().simple()),
            cookie_value: fresh_secret(),
            admission: Mutex::new(OwnerAdmission { accepting: true, in_flight: 0, bootstrap: Some(bootstrap.clone()) }),
        }), bootstrap)
    }
    fn origin(&self) -> String { format!("http://{}", self.addr) }
    fn cookie_matches(&self, headers: &HeaderMap) -> bool {
        let Some(raw) = single_header(headers, &header::COOKIE).and_then(|v|v.to_str().ok()) else { return false; };
        let mut selected = raw.split(';').filter_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            (name == self.cookie_name).then_some(value)
        });
        let Some(value) = selected.next() else { return false; };
        selected.next().is_none() && secret_matches(value.as_bytes(), self.cookie_value.as_bytes())
    }
    fn transport_ok(&self, req: &Request<Body>) -> bool {
        let peer = req.extensions().get::<ConnectInfo<SocketAddr>>();
        if !peer.is_some_and(|p|p.0.ip()==Ipv4Addr::LOCALHOST) { return false; }
        let headers = req.headers();
        if single_header(headers, &header::HOST).and_then(|h|h.to_str().ok()) != Some(self.addr.to_string().as_str()) {return false;}
        if ["forwarded", "x-forwarded-for", "x-forwarded-host", "x-forwarded-proto"].iter().any(|h|headers.contains_key(*h)) {return false;}
        let expected = self.origin();
        if headers.contains_key(header::ORIGIN) {
            if single_header(headers, &header::ORIGIN).and_then(|h|h.to_str().ok()) != Some(expected.as_str()) {return false;}
        } else if req.method()!=Method::GET {return false;}
        let fetch = HeaderName::from_static("sec-fetch-site");
        if headers.contains_key(&fetch) && !single_header(headers,&fetch).and_then(|h|h.to_str().ok()).is_some_and(|v|v=="same-origin"||v=="none") {return false;}
        true
    }
    fn pause_if_idle(&self) -> bool {
        let Ok(mut state)=self.admission.lock() else {return false;};
        if !state.accepting || state.in_flight != 0 {return false;}
        state.accepting=false;
        true
    }
    fn resume(&self) {
        if let Ok(mut state)=self.admission.lock(){state.accepting=true;}
    }
}
struct RequestLease(Arc<OwnerAuth>);
impl Drop for RequestLease {
    fn drop(&mut self){
        if let Ok(mut state)=self.0.admission.lock(){
            if let Some(next)=state.in_flight.checked_sub(1){state.in_flight=next;}
            else{state.accepting=false;}
        }
    }
}
async fn owner_guard(
    axum::extract::State(auth): axum::extract::State<Arc<OwnerAuth>>,
    req: Request<Body>, next: Next,
) -> Response {
    if !auth.transport_ok(&req){return deny();}
    if req.uri().path()==BOOTSTRAP_PATH{
        if req.method()!=Method::GET || req.uri().query().is_some(){return deny();}
        let Some(value)=single_header(req.headers(),&HeaderName::from_static(BOOTSTRAP_HEADER)) else{return deny();};
        let Ok(mut state)=auth.admission.lock()else{return deny();};
        if !state.accepting||!state.bootstrap.as_ref().is_some_and(|expected|secret_matches(value.as_bytes(),expected.as_bytes())){return deny();}
        // The one-use bootstrap secret never appears in a URL, response body,
        // browser DOM or tracing span. Cookie only for this ephemeral shell.
        state.bootstrap=None;
        let cookie=format!("{}={}; Path={}; HttpOnly; SameSite=Strict",auth.cookie_name,auth.cookie_value,COOKIE_PATH);
        let Ok(cookie)=HeaderValue::from_str(&cookie)else{return deny();};
        let mut response=StatusCode::SEE_OTHER.into_response();
        response.headers_mut().insert(header::LOCATION,HeaderValue::from_static("/native"));
        response.headers_mut().insert(header::SET_COOKIE,cookie);
        response.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("no-store"));
        response.headers_mut().insert(header::REFERRER_POLICY,HeaderValue::from_static("no-referrer"));
        return response;
    }
    if !req.uri().path().starts_with("/native/") && req.uri().path()!="/native"{return deny();}
    if !auth.cookie_matches(req.headers()){return deny();}
    let _lease={
        let Ok(mut state)=auth.admission.lock()else{return deny();};
        if !state.accepting{return deny();}
        let Some(next)=state.in_flight.checked_add(1)else{return deny();};
        state.in_flight=next;
        RequestLease(auth.clone())
    };
    // Keep the request lease through the actual native route future. Its
    // existing local guard remains an independent check.
    next.run(req).await
}
fn preview_router(state:HttpServerState,auth:Arc<OwnerAuth>)->Router{
    crate::native_web::router()
        .route(BOOTSTRAP_PATH,get(||async{deny()}))
        .with_state(state)
        .layer(middleware::from_fn_with_state(auth,owner_guard))
}

/// Only the exact literal address and native routes of this preview.
#[derive(Clone)]
pub struct PreviewNavigation { addr: SocketAddr }
impl PreviewNavigation {
    pub fn allows(&self, raw:&str)->bool{
        let Ok(url)=reqwest::Url::parse(raw)else{return false;};
        url.scheme()=="http" && url.host_str()==Some("127.0.0.1") &&url.port_or_known_default()==Some(self.addr.port())
            &&url.username().is_empty()&&url.password().is_none()
            &&(url.path()=="/native"||url.path().starts_with("/native/"))
    }
}

/// Deliberately no existing-profile constructor in this held milestone.
pub struct SharedShellPreview {
    root:PathBuf,
    auth:Arc<OwnerAuth>,
    bootstrap:Option<String>,
    state:HttpServerState,
    shutdown:Option<oneshot::Sender<()>>,
    task:Option<JoinHandle<std::io::Result<()>>>,
    runtime:Runtime,
}
impl SharedShellPreview {
    /// Explicit local model endpoint; create an entirely fresh owner-private
    /// preview profile and use actual reviewed AgentDefault setup. No model
    /// request made during startup. Caller does not provide an arbitrary
    /// profile path or existing credential/config.
    pub fn fresh(model:&str,port:u16)->Result<Self,AgentError>{
        if !nero_config::local_model_setup::valid_model(model)||port==0{return Err(unavailable());}
        use std::os::unix::fs::DirBuilderExt;
        let root=std::env::temp_dir().canonicalize().map_err(|_|unavailable())?.join(format!("nero-shared-preview-{}",Uuid::new_v4()));
        std::fs::DirBuilder::new().mode(0o700).create(&root).map_err(|_|unavailable())?;
        let root=root.canonicalize().map_err(|_|unavailable())?;
        let raw=serde_json::to_vec(&serde_json::json!({
            "model":format!("local:{model}"),
            "native_reviewed_agent":true,
            "streaming":{"enabled":false},
            "llm_providers":{"local":{"base_url":format!("http://127.0.0.1:{port}/v1")}}
        })).map_err(|_|unavailable())?;
        let config_path=root.join("config.yaml");
        nero_config::private_file::write_private_file(&config_path,&raw).map_err(|_|unavailable())?;
        let reviewed=nero_config::local_model_setup::review_conversation_default(&root,nero_config::config::ConversationChoice::AgentDefault).map_err(|_|unavailable())?;
        let saved=nero_config::local_model_setup::save(&root,reviewed).map_err(|_|unavailable())?;
        if !saved.still_current(&root){return Err(unavailable());}
        let config:nero_config::GatewayConfig=serde_yaml::from_slice(&std::fs::read(&config_path).map_err(|_|unavailable())?).map_err(|_|unavailable())?;
        if !saved.still_current(&root){return Err(unavailable());}
        let runtime=tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().map_err(|_|unavailable())?;
        let (state,listener)=runtime.block_on(async{
            let mut config=config; config.home_dir=Some(root.to_str().ok_or_else(unavailable)?.into());
            let state=HttpServerState::build_for_listener(config).await?;
            if state.nero_home!=root||state.native_text.is_err()||state.native_reviewed_agent.lock().map_err(|_|unavailable())?.is_none(){return Err(unavailable());}
            let listener=tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST,0)).await.map_err(|_|unavailable())?;
            Ok::<_,AgentError>((state,listener))
        })?;
        if !saved.still_current(&root){return Err(unavailable());}
        let addr=listener.local_addr().map_err(|_|unavailable())?;
        let (auth,bootstrap)=OwnerAuth::new(addr);
        let router=preview_router(state.clone(),auth.clone());
        let (tx,rx)=oneshot::channel();
        let task=runtime.spawn(async move {
            axum::serve(listener,router.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async{let _=rx.await;}).await
        });
        Ok(Self {root,auth,bootstrap:Some(bootstrap),state,shutdown:Some(tx),task:Some(task),runtime})
    }
    /// Opaque header only through the trusted native WebView initial load.
    /// The caller must never print, store, put in query strings or expose
    /// these headers to script. A second call cannot reissue the bootstrap.
    pub fn take_bootstrap(&mut self)->Option<(String,HeaderMap)>{
        let token=self.bootstrap.take()?;
        let mut header=HeaderValue::from_str(&token).ok()?;header.set_sensitive(true);
        let mut headers=HeaderMap::new();headers.insert(HeaderName::from_static(BOOTSTRAP_HEADER),header);
        Some((format!("{}{}",self.auth.origin(),BOOTSTRAP_PATH),headers))
    }
    pub fn navigation(&self)->PreviewNavigation{PreviewNavigation{addr:self.auth.addr}}
    pub fn synthetic_profile(&self)->&Path{&self.root}
    fn actual_work_idle(&self)->bool{
        if !crate::native_mode_admission::non_skill_dispatch_idle(&self.state)||!crate::native_mode_admission::utc_idle(&self.state){return false;}
        if self.state.native_skill_receipts.blocked(){return false;}
        let Ok(mut slot)=self.state.native_reviewed_agent.lock()else{return false;};
        if slot.as_mut().is_some_and(|agent|agent.busy()||agent.has_pending_write_receipt()){return false;}
        // Existing SQLite claims protect cross-process operations; do not
        // treat a missing/corrupt database as evidence of safe shutdown.
        let Ok((conn,_))=nero_agent::session_scope::open_existing_http_db(&self.state.nero_home,false)else{return false;};
        match conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",[],|r|r.get::<_,bool>(0)){
            Ok(false)=>true,
            Ok(true)=>matches!(conn.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE expires_at>?1)",[chrono::Utc::now().timestamp()],|r|r.get::<_,bool>(0)),Ok(false)),
            Err(_)=>false,
        }
    }
    /// Refuse normal close if any work or historical write outcome remains.
    /// The real page stays open to finish/cancel/acknowledge. No auto-ack,
    /// no forced process termination. Stop admitting requests atomically
    /// before checking terminal ownership; resume only on refusal.
    pub fn try_close(&mut self)->bool{
        if self.shutdown.is_none(){return true;}
        if !self.auth.pause_if_idle(){return false;}
        if !self.actual_work_idle(){self.auth.resume();return false;}
        self.stop();true
    }
    fn stop(&mut self){
        if let Some(manager)=&self.state.native_utc{manager.shutdown();}
        if let Ok(mut slot)=self.state.native_reviewed_agent.lock(){if let Some(agent)=slot.as_mut(){agent.shutdown();}}
        self.state.native_approvals.cancel_all();
        if let Some(tx)=self.shutdown.take(){let _=tx.send(());}
        if let Some(task)=self.task.take(){let _=self.runtime.block_on(task);}
    }
}
impl Drop for SharedShellPreview {
    fn drop(&mut self){
        // Forced termination may lose in-process receipt evidence, just as
        // current native desktop. Normal UI must call try_close instead.
        // Never delete the synthetic profile or silently acknowledge writes.
        if let Ok(mut state)=self.auth.admission.lock(){state.accepting=false;}
        self.stop();
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use tower::ServiceExt;
    fn guarded(auth:Arc<OwnerAuth>)->Router{
        Router::new().route(BOOTSTRAP_PATH,get(||async{"never"}))
            .route("/native",get(||async{"actual-route fixture"}).post(||async{"post fixture"}))
            .route("/v1/commands",get(||async{"never"}))
            .layer(middleware::from_fn_with_state(auth,owner_guard))
    }
    fn req(auth:&OwnerAuth,method:Method,path:&str,origin:Option<&str>,bootstrap:Option<&str>,cookie:Option<&str>)->Request<Body>{
        let mut r=Request::builder().method(method).uri(path).header(header::HOST,auth.addr.to_string());
        if let Some(origin)=origin{r=r.header(header::ORIGIN,origin);}
        if let Some(bootstrap)=bootstrap{r=r.header(BOOTSTRAP_HEADER,bootstrap);}
        if let Some(cookie)=cookie{r=r.header(header::COOKIE,cookie);}
        let mut r=r.body(Body::empty()).unwrap();
        r.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127,0,0,1],12345))));r
    }
    #[tokio::test]
    async fn owner_bootstrap_only_once_cookie_and_origin(){
        let(auth,token)=OwnerAuth::new(SocketAddr::from(([127,0,0,1],1234)));
        let app=guarded(auth.clone());let origin=auth.origin();
        let call=|r|app.clone().oneshot(r);
        assert_eq!(call(req(&auth,Method::GET,"/native",None,None,None)).await.unwrap().status(),StatusCode::FORBIDDEN);
        assert_eq!(call(req(&auth,Method::GET,BOOTSTRAP_PATH,None,Some("wrong"),None)).await.unwrap().status(),StatusCode::FORBIDDEN);
        let response=call(req(&auth,Method::GET,BOOTSTRAP_PATH,None,Some(&token),None)).await.unwrap();
        assert_eq!(response.status(),StatusCode::SEE_OTHER);
        let cookie=response.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().to_owned();
        assert_eq!(call(req(&auth,Method::GET,BOOTSTRAP_PATH,None,Some(&token),None)).await.unwrap().status(),StatusCode::FORBIDDEN);
        assert_eq!(call(req(&auth,Method::GET,"/native",None,None,Some(&cookie))).await.unwrap().status(),StatusCode::OK);
        assert_eq!(call(req(&auth,Method::POST,"/native",None,None,Some(&cookie))).await.unwrap().status(),StatusCode::FORBIDDEN);
        assert_eq!(call(req(&auth,Method::POST,"/native",Some("https://other.invalid"),None,Some(&cookie))).await.unwrap().status(),StatusCode::FORBIDDEN);
        assert_eq!(call(req(&auth,Method::POST,"/native",Some(&origin),None,Some(&cookie))).await.unwrap().status(),StatusCode::OK);
        assert_eq!(call(req(&auth,Method::GET,"/v1/commands",None,None,Some(&cookie))).await.unwrap().status(),StatusCode::FORBIDDEN);
        assert!(auth.pause_if_idle());
        assert_eq!(call(req(&auth,Method::GET,"/native",None,None,Some(&cookie))).await.unwrap().status(),StatusCode::FORBIDDEN);
    }
    #[test]
    fn real_preview_routes_authenticated_and_agent_first(){
        let mut preview=SharedShellPreview::fresh("local-fixture",9).expect("fresh synthetic owner");
        let root=preview.synthetic_profile().to_path_buf();
        let origin=preview.auth.origin();let (bootstrap,headers)=preview.take_bootstrap().unwrap();
        assert!(preview.take_bootstrap().is_none());
        preview.runtime.block_on(async{
            let client=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
            assert_eq!(client.get(format!("{origin}/native")).send().await.unwrap().status(),StatusCode::FORBIDDEN);
            let response=client.get(bootstrap).headers(headers).send().await.unwrap();
            assert_eq!(response.status(),StatusCode::SEE_OTHER);
            let cookie=response.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().to_owned();
            let overview=client.get(format!("{origin}/native")).header(header::COOKIE,&cookie).send().await.unwrap();
            assert_eq!(overview.status(),StatusCode::OK);
            let response=client.post(format!("{origin}/native/chat/new")).header(header::COOKIE,&cookie)
                .header(header::ORIGIN,&origin).form(&[("title","Synthetic shared UI")]).send().await.unwrap();
            assert_eq!(response.status(),StatusCode::SEE_OTHER);
            let route=response.headers().get(header::LOCATION).unwrap().to_str().unwrap().to_owned();
            let body=client.get(format!("{origin}{route}")).header(header::COOKIE,&cookie).send().await.unwrap().text().await.unwrap();
            assert!(body.contains("workspace-header")&&body.contains("/agent/default-send")&&!body.contains("/agent/prepare"));
            assert!(body.contains("composer-model-pill")&&body.contains("workspace-drawer"));
            assert!(matches!(client.get(format!("{origin}/v1/commands")).header(header::COOKIE,&cookie).send().await.unwrap().status(),StatusCode::FORBIDDEN|StatusCode::NOT_FOUND));
            assert_eq!(client.post(format!("{origin}/native/chat/new")).header(header::COOKIE,&cookie)
                .header(header::ORIGIN,"https://other.invalid").form(&[("title","Refused")]).send().await.unwrap().status(),StatusCode::FORBIDDEN);
        });
        assert!(preview.try_close());drop(preview);
        // Only the uniquely allocated synthetic fixture directory, after
        // server stop. Never remove an existing supplied profile.
        assert!(root.file_name().and_then(|s|s.to_str()).unwrap().starts_with("nero-shared-preview-"));
        std::fs::remove_dir_all(root).unwrap();
    }
    // Use raw HTTP/1.1 so the duplicate header cases really traverse the
    // listener/parser, rather than accidentally replacing an earlier header
    // in a client convenience API. Parser-level rejection is equally safe.
    fn raw_status(addr:SocketAddr,path:&str,headers:&[(&str,&str)])->u16{
        use std::io::{BufRead,BufReader,Write};
        let mut stream=std::net::TcpStream::connect_timeout(&addr,std::time::Duration::from_secs(2)).unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        stream.set_write_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        write!(stream,"GET {path} HTTP/1.1\r\nConnection: close\r\n").unwrap();
        for (name,value) in headers{write!(stream,"{name}: {value}\r\n").unwrap();}
        write!(stream,"\r\n").unwrap();stream.flush().unwrap();
        let mut status=String::new();BufReader::new(stream).read_line(&mut status).unwrap();
        status.split_ascii_whitespace().nth(1).unwrap().parse().unwrap()
    }
    fn refused_status(status:u16){assert!(status==400||status==403,"unexpected refusal status {status}");}
    #[test]
    fn real_listener_refuses_ambiguous_transport_and_cookie(){
        let mut preview=SharedShellPreview::fresh("local-fixture",9).expect("fresh synthetic owner");
        let root=preview.synthetic_profile().to_path_buf();let addr=preview.auth.addr;
        let host=addr.to_string();let origin=preview.auth.origin();
        let (bootstrap,headers)=preview.take_bootstrap().unwrap();
        let token=headers.get(BOOTSTRAP_HEADER).unwrap().to_str().unwrap();
        refused_status(raw_status(addr,BOOTSTRAP_PATH,&[("Host",&host),("Host",&host),(BOOTSTRAP_HEADER,token)]));
        refused_status(raw_status(addr,BOOTSTRAP_PATH,&[("Host",&host),("Origin",&origin),("Origin",&origin),(BOOTSTRAP_HEADER,token)]));
        refused_status(raw_status(addr,BOOTSTRAP_PATH,&[("Host",&host),(BOOTSTRAP_HEADER,token),(BOOTSTRAP_HEADER,token)]));
        refused_status(raw_status(addr,BOOTSTRAP_PATH,&[("Host","localhost"),(BOOTSTRAP_HEADER,token)]));
        // Rejected bootstrap attempts cannot consume the legitimate one-use grant.
        let cookie=preview.runtime.block_on(async{
            let client=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
            let r=client.get(bootstrap).headers(headers).send().await.unwrap();
            assert_eq!(r.status(),StatusCode::SEE_OTHER);
            r.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().to_owned()
        });
        assert_eq!(raw_status(addr,"/native",&[("Host",&host),("Cookie",&cookie)]),200);
        refused_status(raw_status(addr,"/native",&[("Host",&host),("Host",&host),("Cookie",&cookie)]));
        refused_status(raw_status(addr,"/native",&[("Host","wrong.invalid"),("Cookie",&cookie)]));
        refused_status(raw_status(addr,"/native",&[("Host",&host),("Origin",&origin),("Origin",&origin),("Cookie",&cookie)]));
        refused_status(raw_status(addr,"/native",&[("Host",&host),("Cookie",&cookie),("Cookie",&cookie)]));
        refused_status(raw_status(addr,"/native",&[("Host",&host),("Cookie",&format!("{cookie}; {cookie}"))]));
        refused_status(raw_status(addr,"/native",&[("Host",&host),("Cookie",&cookie),("Sec-Fetch-Site","same-origin"),("Sec-Fetch-Site","same-origin")]));
        assert_eq!(raw_status(addr,"/native",&[("Host",&host),("Cookie",&cookie),("Origin",&origin)]),200);
        assert!(preview.try_close());drop(preview);std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn actual_listener_request_lease_blocks_close_then_releases(){
        // A deliberately suspended test-only route exercises the real TCP
        // owner middleware. It is never installed in a production preview.
        let mut preview=SharedShellPreview::fresh("local-fixture",9).unwrap();
        let root=preview.synthetic_profile().to_path_buf();
        let entered=Arc::new(tokio::sync::Notify::new());let release=Arc::new(tokio::sync::Notify::new());
        let (listener,task,auth,token)=preview.runtime.block_on(async{
            let listener=tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST,0)).await.unwrap();
            let(auth,token)=OwnerAuth::new(listener.local_addr().unwrap());
            let e=entered.clone();let r=release.clone();
            let app=Router::new().route(BOOTSTRAP_PATH,get(||async{deny()}))
                .route("/native/hold",get(move||{let e=e.clone();let r=r.clone();async move{e.notify_one();r.notified().await;"released"}}))
                .layer(middleware::from_fn_with_state(auth.clone(),owner_guard));
            let task=tokio::spawn(async move{axum::serve(listener,app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();});
            (auth.addr,task,auth,token)
        });
        // Swap only the test instance's auth handle while testing the real
        // close algorithm. Restore it before stopping its original listener.
        let original=std::mem::replace(&mut preview.auth,auth.clone());
        let client=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let cookie=preview.runtime.block_on(async{
            let r=client.get(format!("http://{listener}{BOOTSTRAP_PATH}")).header(BOOTSTRAP_HEADER,token).send().await.unwrap();
            assert_eq!(r.status(),StatusCode::SEE_OTHER);
            r.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().to_owned()
        });
        let request=preview.runtime.spawn(async move{client.get(format!("http://{listener}/native/hold")).header(header::COOKIE,cookie).send().await.unwrap().text().await.unwrap()});
        preview.runtime.block_on(async{tokio::time::timeout(std::time::Duration::from_secs(2),entered.notified()).await.unwrap();});
        assert_eq!(auth.admission.lock().unwrap().in_flight,1);
        assert!(!preview.try_close());
        assert!(auth.admission.lock().unwrap().accepting);
        release.notify_one();
        assert_eq!(preview.runtime.block_on(async{tokio::time::timeout(std::time::Duration::from_secs(2),request).await.unwrap().unwrap()}),"released");
        assert_eq!(auth.admission.lock().unwrap().in_flight,0);
        // The same admission lease now permits normal shutdown.
        assert!(preview.try_close());
        assert!(!auth.admission.lock().unwrap().accepting);
        preview.auth=original;
        task.abort();let _=preview.runtime.block_on(task);
        drop(preview);std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn actual_default_agent_claim_blocks_close_until_terminal_saved(){
        // Explicitly use a fresh, loopback-only synthetic model fixture that
        // cannot return until the owner test observes a real claimed turn.
        let mock_runtime=tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let entered=Arc::new(tokio::sync::Notify::new());let release=Arc::new(tokio::sync::Notify::new());
        let calls=Arc::new(std::sync::atomic::AtomicUsize::new(0));let e=entered.clone();let r=release.clone();let c=calls.clone();
        let(port,mock)=mock_runtime.block_on(async move{
            let listener=tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST,0)).await.unwrap();let port=listener.local_addr().unwrap().port();
            let route=Router::new().route("/v1/chat/completions",axum::routing::post(move||{let e=e.clone();let r=r.clone();let c=c.clone();async move{
                c.fetch_add(1,std::sync::atomic::Ordering::SeqCst);e.notify_one();r.notified().await;
                axum::Json(serde_json::json!({"model":"local-fixture","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Synthetic terminal reply."}}]}))
            }}));
            (port,tokio::spawn(async move{axum::serve(listener,route).await.unwrap();}))
        });
        let mut preview=SharedShellPreview::fresh("local-fixture",port).unwrap();
        let root=preview.synthetic_profile().to_path_buf();let origin=preview.auth.origin();
        let (bootstrap,headers)=preview.take_bootstrap().unwrap();
        let client=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let (cookie,path)=preview.runtime.block_on(async{
            let response=client.get(bootstrap).headers(headers).send().await.unwrap();assert_eq!(response.status(),StatusCode::SEE_OTHER);
            let cookie=response.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().to_owned();
            let new=client.post(format!("{origin}/native/chat/new")).header(header::COOKIE,&cookie).header(header::ORIGIN,&origin).form(&[("title","Synthetic claim")]).send().await.unwrap();
            assert_eq!(new.status(),StatusCode::SEE_OTHER);let path=new.headers().get(header::LOCATION).unwrap().to_str().unwrap().to_owned();
            let html=client.get(format!("{origin}{path}")).header(header::COOKIE,&cookie).send().await.unwrap().text().await.unwrap();
            let ticket=html.split_once("name=\"default_ticket\" value=\"").unwrap().1.split('"').next().unwrap();
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),0);
            let response=client.post(format!("{origin}{path}/agent/default-send")).header(header::COOKIE,&cookie).header(header::ORIGIN,&origin)
                .form(&[("default_ticket",ticket),("text","Synthetic delayed question")]).send().await.unwrap();
            assert_eq!(response.status(),StatusCode::SEE_OTHER);
            (cookie,path)
        });
        mock_runtime.block_on(async{tokio::time::timeout(std::time::Duration::from_secs(2),entered.notified()).await.unwrap();});
        let claim_live={
            let(conn,_)=nero_agent::session_scope::open_existing_http_db(&root,false).unwrap();
            conn.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE expires_at>?1)",[chrono::Utc::now().timestamp()],|r|r.get::<_,bool>(0)).unwrap()
        };
        assert!(claim_live,"the real native route must own a durable live claim");
        assert!(!preview.try_close(),"close must refuse an actual claimed model turn");
        assert!(preview.auth.admission.lock().unwrap().accepting);
        release.notify_one();
        preview.runtime.block_on(async{
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(7);
            loop{
                let page=client.get(format!("{origin}{path}")).header(header::COOKIE,&cookie).send().await.unwrap();
                assert_eq!(page.status(),StatusCode::OK);let html=page.text().await.unwrap();
                if html.contains("Synthetic terminal reply.")&&html.contains("/agent/default-send"){break;}
                assert!(std::time::Instant::now()<deadline,"expected genuine saved terminal outcome and joined worker");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        });
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),1);
        let(conn,_)=nero_agent::session_scope::open_existing_http_db(&root,false).unwrap();
        assert!(!conn.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE expires_at>?1)",[chrono::Utc::now().timestamp()],|r|r.get::<_,bool>(0)).unwrap());
        drop(conn);
        assert!(preview.try_close());drop(preview);mock.abort();let _=mock_runtime.block_on(mock);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn navigation_is_only_exact_native_loopback_origin(){
        let p=PreviewNavigation{addr:SocketAddr::from(([127,0,0,1],4321))};
        assert!(p.allows("http://127.0.0.1:4321/native"));
        assert!(p.allows("http://127.0.0.1:4321/native/chat/abc?tabs=one#message"));
        for denied in ["https://127.0.0.1:4321/native","http://localhost:4321/native","http://127.0.0.1:4322/native","http://127.0.0.1:4321/native/../v1/commands","http://user@127.0.0.1:4321/native","http://127.0.0.1:4321/v1/commands","file:///tmp/native","https://example.invalid/native"]{
            assert!(!p.allows(denied),"{denied}");
        }
    }
}

//! Held separate UTC reply protocol. No active route or desktop wrapper has
//! access to these operations yet. Existing capture-only always drops the
//! result without forwarding. A separate selected-private opt-in and exact
//! start intent plus TWO distinct owner decisions are required here. Only the
//! same verified keyless local endpoint receives the fixed question, exact
//! validated call ID/name/empty args, and the captured UTC timestamp. Never
//! sends history or executes extra tools; never persists a conversation.
use super::*;

const MAX_REPLY_WIRE: usize = 32 * 1024;
const MAX_REPLY_TEXT: usize = 16 * 1024;

pub(crate) enum ReplyReadDecision { CaptureForOptionalReply, Deny }
pub(crate) enum ForwardDecision { ApproveForward, Deny }

/// Safe second owner presentation. No raw model call ID, paths, keys or grant.
pub(crate) struct ForwardReview {
    pub start_id: String,
    pub forward_id: String,
    pub timestamp_utc: String,
    pub destination: String,
    pub meaning: &'static str,
}
pub(crate) enum ReplyCaptureOutcome {
    Denied,
    Captured(ForwardReview),
}
/// Private plain-text result, never saved or automatically rendered as HTML.
/// Web hosts must use the escaped projection; native hosts use plain text.
pub(crate) struct ReplyTextProposal {
    text: String,
}
impl ReplyTextProposal {
    pub(crate) fn plain_text(&self) -> &str { &self.text }
    pub(crate) fn escaped_html(&self) -> String { crate::native_workspace::escape(&self.text) }
}
pub(crate) enum ReplyOutcome {
    Denied,
    TextProposal { proposal: ReplyTextProposal, meaning: &'static str },
}

pub(crate) struct ReservedForward {
    captured:PendingForward,
    active:Active,
    decision:ForwardDecision,
    phase:PhaseGuard,
}
pub(super) struct PendingForward {
    reading: UtcReadResult,
    forward_id: String,
    exact_url: Url,
    exact_route: String,
}
impl PendingForward {
    pub(super) fn expired(&self) -> bool {
        Instant::now() >= self.reading.turn.ticket.expires
    }
    fn check_provider<'a>(&self, context: &'a NativeTextContext) -> Result<TextProvider<'a>, ChatFailure> {
        let provider = local_provider(context)?;
        if !context.utc_reply_pilot_host || !context.config.native_utc_reply_pilot
            || provider.url != self.exact_url || provider.route != self.exact_route
        {
            return Err(ChatFailure::conflict());
        }
        Ok(provider)
    }
    fn preview(&self, context: &NativeTextContext, session: &str, start_id: &str) -> Result<ForwardReview, ChatFailure> {
        let provider = self.check_provider(context)?;
        let timestamp_utc = self.reading.timestamp_utc(context, session)?;
        Ok(ForwardReview {
            start_id: start_id.into(),
            forward_id: self.forward_id.clone(),
            timestamp_utc,
            destination: format!("{} · {}", provider.url.origin().ascii_serialization(), provider.route),
            meaning: "Separate approval sends only the fixed UTC question, exact validated tool call and this captured timestamp to that local endpoint. No history or reply is saved.",
        })
    }
}

impl UtcPilotManager {
    pub(super) fn check_reply_context(&self, context: &NativeTextContext) -> Result<(), ChatFailure> {
        self.check_context(context)?;
        if !self.context.utc_reply_pilot_host || !self.context.config.native_utc_reply_pilot {
            return Err(ChatFailure::unavailable());
        }
        Ok(())
    }
    /// Immutable selected-host opt-in gate, separate from current scope
    /// availability. A stale matching action can still consume and release
    /// its pending claim without performing a request.
    pub(crate) fn reply_enabled(&self, context: &NativeTextContext) -> bool {
        self.context.home == context.home && Arc::ptr_eq(&self.context.config, &context.config)
            && self.context.utc_reply_pilot_host && self.context.config.native_utc_reply_pilot
    }
    pub(crate) fn reply_available(&self, context: &NativeTextContext) -> bool {
        self.reply_enabled(context) && self.available(context)
    }
    pub(crate) fn in_flight_reply(&self, context: &NativeTextContext, session: &str) -> Option<String> {
        self.in_flight_mode(context, session, IntentMode::ReplyOffer)
    }
    pub(crate) fn cancel_reply(&self, context: &NativeTextContext, session: &str, start_id: &str) -> bool {
        self.cancel_mode(context, session, start_id, IntentMode::ReplyOffer)
    }
    pub(crate) fn enter_reply_view(&self, session: &str) {
        self.enter_view(session, IntentMode::ReplyOffer);
    }

    /// Separate held start intent. The normal capture-only start/review APIs
    /// cannot consume this mode's tokens, and vice versa.
    pub(crate) fn issue_reply(&self, context: &NativeTextContext, session: &str) -> Result<String, ChatFailure> {
        self.issue_mode(context, session, IntentMode::ReplyOffer)
    }
    pub(crate) async fn start_reply(
        self: &Arc<Self>, context: &NativeTextContext, session: &str, id: &str,
    ) -> Result<PendingView, ChatFailure> {
        let reserved=self.reserve_start_reply(context,session,id)?;
        self.complete_start(reserved).await
    }
    pub(crate) fn reserve_start_reply(
        self:&Arc<Self>,context:&NativeTextContext,session:&str,id:&str
    )->Result<ReservedStart,ChatFailure>{
        self.reserve_start_mode(context,session,id,IntentMode::ReplyOffer)
    }
    pub(crate) fn review_reply_clock(&self, context: &NativeTextContext, session: &str) -> Option<PendingView> {
        self.review_mode(context, session, IntentMode::ReplyOffer)
    }
    /// First distinct owner decision reads the actual UTC clock and retains
    /// the exact result for potential second approval. No provider request
    /// is made here. The original nonrenewable claim/deadline is retained.
    pub(crate) fn capture_reply_clock(
        self: &Arc<Self>, context: &NativeTextContext, session: &str,
        review_id: &str, decision: ReplyReadDecision,
    ) -> Result<ReplyCaptureOutcome, ChatFailure> {
        if self.context.home != context.home || !Arc::ptr_eq(&self.context.config, &context.config) {
            return Err(ChatFailure::conflict());
        }
        let (active, pending) = {
            let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
            if state.closed { return Err(ChatFailure::conflict()); }
            match &state.phase {
                Phase::Pending(active,pending) if active.mode == IntentMode::ReplyOffer
                    && active.session == session && pending.review_id == review_id => {}
                _ => return Err(ChatFailure::conflict()),
            }
            let Phase::Pending(active,pending) = std::mem::replace(&mut state.phase,Phase::Idle)
                else { return Err(ChatFailure::conflict()); };
            state.phase = Phase::Finishing(active.clone());
            (active,pending)
        };
        let _guard = PhaseGuard { manager: Arc::downgrade(self), id: active.id.clone() };
        self.check_reply_context(context)?;
        pending.preview(&self.context,session)?;
        if matches!(decision,ReplyReadDecision::Deny) {
            drop(pending);
            return Ok(ReplyCaptureOutcome::Denied);
        }
        let reading = pending.approve_utc_read(&self.context,session,review_id,UtcReadDecision::ApproveUtcRead)?
            .read(&self.context,session)?;
        let provider = local_provider(&self.context)?;
        let captured = PendingForward {
            reading,
            forward_id: uuid::Uuid::new_v4().to_string(),
            exact_url: provider.url,
            exact_route: provider.route,
        };
        let view = captured.preview(&self.context,session,&active.id)?;
        let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
        if state.closed || active.cancel.load(Ordering::Acquire) || captured.expired()
            || !matches!(&state.phase,Phase::Finishing(current) if current.id == active.id)
        {
            return Err(ChatFailure::conflict());
        }
        state.phase = Phase::Captured(active,captured);
        // The original timer from start_mode also expires Captured. Never
        // replenish the claim or create an extended review window.
        Ok(ReplyCaptureOutcome::Captured(view))
    }
    pub(crate) fn review_forward(&self, context: &NativeTextContext, session: &str) -> Option<ForwardReview> {
        if self.context.home != context.home || !Arc::ptr_eq(&self.context.config,&context.config) { return None; }
        let mut state = self.state.lock().ok()?;
        if state.closed { return None; }
        let Phase::Captured(active,captured) = &state.phase else { return None; };
        if active.session != session || active.mode != IntentMode::ReplyOffer { return None; }
        match self.check_reply_context(context).and_then(|_| captured.preview(&self.context,session,&active.id)) {
            Ok(view) => Some(view),
            Err(_) => {
                let old = std::mem::replace(&mut state.phase,Phase::Idle);
                drop(state);
                drop(old);
                None
            }
        }
    }

    /// Second distinct trusted owner decision. Only this exact captured
    /// result can be consumed for one same-provider text-only request.
    pub(crate) async fn forward_reply(
        self: &Arc<Self>, context: &NativeTextContext, session: &str,
        forward_id: &str, decision: ForwardDecision,
    ) -> Result<ReplyOutcome, ChatFailure> {
        let reserved=self.reserve_forward(context,session,forward_id,decision)?;
        self.complete_forward(reserved).await
    }
    pub(crate) fn reserve_forward(
        self:&Arc<Self>,context:&NativeTextContext,session:&str,forward_id:&str,decision:ForwardDecision,
    )->Result<ReservedForward,ChatFailure>{
        if self.context.home != context.home || !Arc::ptr_eq(&self.context.config,&context.config) {
            return Err(ChatFailure::conflict());
        }
        let (active,captured) = {
            let mut state = self.state.lock().map_err(|_|ChatFailure::unavailable())?;
            if state.closed { return Err(ChatFailure::conflict()); }
            match &state.phase {
                Phase::Captured(active,captured) if active.mode == IntentMode::ReplyOffer
                    && active.session == session && captured.forward_id == forward_id => {}
                _ => return Err(ChatFailure::conflict()),
            }
            let Phase::Captured(active,captured)=std::mem::replace(&mut state.phase,Phase::Idle)
                else { return Err(ChatFailure::conflict()); };
            state.phase=Phase::Forwarding(active.clone());
            (active,captured)
        };
        let reserved=ReservedForward{
            phase:PhaseGuard{manager:Arc::downgrade(self),id:active.id.clone()},captured,active,decision,
        };
        self.check_reply_context(context)?;
        reserved.captured.preview(&self.context,session,&reserved.active.id)?;
        Ok(reserved)
    }
    pub(crate) async fn complete_forward(
        self:&Arc<Self>,reserved:ReservedForward,
    )->Result<ReplyOutcome,ChatFailure>{
        let _phase=reserved.phase;
        let captured=reserved.captured;
        let active=reserved.active;
        let decision=reserved.decision;
        // A canceled exact reservation cannot forward even if it was
        // canceled between synchronous admission and first async poll.
        captured.preview(&self.context,&active.session,&active.id)?;
        if matches!(decision,ForwardDecision::Deny) {
            drop(captured);
            return Ok(ReplyOutcome::Denied);
        }
        let proposal=request_reply(captured,&self.context,&active.session).await?;
        Ok(ReplyOutcome::TextProposal { proposal, meaning:"Local model reply proposal only; no additional tool call or conversation history saved." })
    }
}

fn parse_reply(bytes: &[u8]) -> Result<ReplyTextProposal, ChatFailure> {
    let bad=ChatFailure::upstream;
    if bytes.is_empty() || bytes.len()>MAX_REPLY_WIRE { return Err(bad()); }
    let UniqueJson(value)=serde_json::from_slice(bytes).map_err(|_|bad())?;
    let root=value.as_object().ok_or_else(bad)?;
    if !only_keys(root,&["id","object","created","model","choices","usage","system_fingerprint"]) { return Err(bad()); }
    let choice=root.get("choices").and_then(Value::as_array).filter(|choices|choices.len()==1)
        .and_then(|choices|choices[0].as_object()).ok_or_else(bad)?;
    if !only_keys(choice,&["index","message","finish_reason","logprobs"])
        || choice.get("index").and_then(Value::as_u64)!=Some(0)
        || choice.get("finish_reason").and_then(Value::as_str)!=Some("stop")
        || choice.get("logprobs").is_some_and(|v|!v.is_null()) { return Err(bad()); }
    let message=choice.get("message").and_then(Value::as_object).ok_or_else(bad)?;
    if !only_keys(message,&["role","content","refusal","function_call","tool_calls"])
        || message.get("role").and_then(Value::as_str)!=Some("assistant")
        || message.get("refusal").is_some_and(|v|!v.is_null())
        || message.get("function_call").is_some_and(|v|!v.is_null())
        || message.get("tool_calls").is_some_and(|v|!v.is_null() && !v.as_array().is_some_and(Vec::is_empty))
    { return Err(bad()); }
    let text=message.get("content").and_then(Value::as_str).filter(|s|valid_text(s,MAX_REPLY_TEXT)).ok_or_else(bad)?;
    Ok(ReplyTextProposal { text:text.to_owned() })
}

async fn request_reply(captured: PendingForward, context:&NativeTextContext, session:&str) -> Result<ReplyTextProposal,ChatFailure> {
    let provider=captured.check_provider(context)?;
    let timestamp=captured.reading.timestamp_utc(context,session)?;
    let call_id=&captured.reading.exact_call.call_id;
    let mut body=json!({
        "model":provider.model,"stream":false,"max_tokens":provider.max_tokens.min(512),
        "messages":[
            {"role":"user","content":FIXED_QUESTION},
            {"role":"assistant","content":null,"tool_calls":[{"id":call_id,"type":"function","function":{"name":FIXED_TOOL,"arguments":"{}"}}]},
            {"role":"tool","tool_call_id":call_id,"content":timestamp}
        ]
    });
    if let Some(temperature)=provider.temperature {body["temperature"]=json!(temperature);}
    let client=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2)).timeout(Duration::from_secs(5)).build().map_err(|_|ChatFailure::unavailable())?;
    captured.reading.turn.verify(context,session)?;
    let bytes=tokio::select! {
        biased;
        _=async {
            while !captured.reading.turn.cancelled.load(Ordering::Acquire)
                && Instant::now()<captured.reading.turn.ticket.expires {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }=>return Err(ChatFailure::conflict()),
        result=async {
            let response=client.post(provider.url).json(&body).send().await.map_err(|_|ChatFailure::upstream())?;
            if !response.status().is_success() || response.content_length().is_some_and(|n|n>MAX_REPLY_WIRE as u64) {
                return Err(ChatFailure::upstream());
            }
            let mime=response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v|v.to_str().ok())
                .and_then(|v|v.split(';').next()).map(str::trim);
            if mime!=Some("application/json") {return Err(ChatFailure::upstream());}
            let mut bytes=Vec::new();
            let mut stream=response.bytes_stream();
            while let Some(chunk)=stream.next().await {
                let chunk=chunk.map_err(|_|ChatFailure::upstream())?;
                if bytes.len().saturating_add(chunk.len())>MAX_REPLY_WIRE{return Err(ChatFailure::upstream());}
                bytes.extend_from_slice(&chunk);
            }
            Ok::<_,ChatFailure>(bytes)
        }=>result?,
    };
    captured.reading.turn.verify(context,session)?;
    let proposal=parse_reply(&bytes)?;
    captured.reading.turn.verify(context,session)?;
    // Drop of captured releases the claim; there is no final save path.
    Ok(proposal)
}

#[cfg(all(test,unix))]
mod tests {
    use super::*;
    use axum::{extract::State as AxumState,http::HeaderMap,response::IntoResponse,routing::post,Json,Router};
    use nero_agent::session_scope::{create_http_session,initialize_http_db};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct Mock {
        requests:Arc<Mutex<Vec<(bool,Value)>>>,
        reply_mode:Arc<AtomicUsize>,
        reply_started:Arc<Notify>,
        release:Arc<Notify>,
    }
    async fn endpoint(AxumState(mock):AxumState<Mock>,headers:HeaderMap,Json(value):Json<Value>)->axum::response::Response {
        let continuation=value["messages"].as_array().is_some_and(|v|v.len()==3);
        mock.requests.lock().unwrap().push((headers.contains_key(axum::http::header::AUTHORIZATION),value));
        if continuation {
            mock.reply_started.notify_one();
            match mock.reply_mode.load(Ordering::SeqCst) {
                1=>return ([(axum::http::header::CONTENT_TYPE,"application/json")],r#"{"choices":[{"index":0,"finish_reason":"tool_calls","finish_reason":"stop","message":{"role":"assistant","content":"unsafe"}}]}"#).into_response(),
                2=>return Json(json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":"unsafe","tool_calls":[{"id":"new","function":{"name":"terminal"}}]}}]})).into_response(),
                3=>return (StatusCode::TEMPORARY_REDIRECT,[(axum::http::header::LOCATION,"/v1/chat/completions")]).into_response(),
                4=>return ([(axum::http::header::CONTENT_TYPE,"application/json")],"x".repeat(MAX_REPLY_WIRE+1)).into_response(),
                5=>return Json(json!({"choices":[{"index":0,"finish_reason":"length","message":{"role":"assistant","content":"truncated"}}]})).into_response(),
                6=>mock.release.notified().await,
                _=>{}
            }
            return Json(json!({"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Synthetic local UTC <answer>"}}]})).into_response();
        }
        Json(json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{
            "role":"assistant","content":null,"tool_calls":[{"id":"fixture-exact-call","type":"function","function":{"name":FIXED_TOOL,"arguments":"{ }"}}]
        }}]})).into_response()
    }
    struct Server {base:String,mock:Mock,task:tokio::task::JoinHandle<()>}
    impl Server {
        async fn new()->Self {
            let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base=format!("http://{}/v1",listener.local_addr().unwrap());
            let mock=Mock{requests:Arc::new(Mutex::new(vec![])),reply_mode:Arc::new(AtomicUsize::new(0)),reply_started:Arc::new(Notify::new()),release:Arc::new(Notify::new())};
            let app=Router::new().route("/v1/chat/completions",post(endpoint)).with_state(mock.clone());
            let task=tokio::spawn(async move{axum::serve(listener,app).await.unwrap()});
            Self{base,mock,task}
        }
        fn count(&self)->usize{self.mock.requests.lock().unwrap().len()}
    }
    impl Drop for Server{fn drop(&mut self){self.task.abort();}}
    struct Fixture{_home:tempfile::TempDir,context:NativeTextContext}
    impl Fixture{
        fn new(server:&Server,selected:bool,loaded:bool)->Self{
            let home=tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
            let path=home.path().canonicalize().unwrap();
            initialize_http_db(&path).unwrap();
            create_http_session(&path,"one","Fixture",None).unwrap();
            create_http_session(&path,"two","Other fixture",None).unwrap();
            let conn=rusqlite::Connection::open(path.join("sessions.db")).unwrap();
            conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('one','user','PRIVATE_REPLY_HISTORY','fixture')",[]).unwrap();
            drop(conn);
            let mut config=GatewayConfig::default();
            config.native_utc_pilot=true;
            config.native_utc_reply_pilot=selected;
            config.model=Some("fixture:utc".into());
            config.llm_providers.insert("fixture".into(),nero_config::LlmProviderConfig{base_url:Some(server.base.clone()),..Default::default()});
            nero_config::private_file::write_private_file(&path.join("config.yaml"),serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
            config.native_utc_reply_pilot=loaded;
            let context=NativeTextContext::for_listener(path,&config).ok().unwrap();
            Self{_home:home,context}
        }
        fn enabled(server:&Server)->Self{Self::new(server,true,true)}
        fn manager(&self)->Arc<UtcPilotManager>{UtcPilotManager::new(&self.context).ok().unwrap()}
        fn revision(&self)->[u8;32]{snapshot_http_session(&self.context.home,"one").unwrap().revision}
        fn claims(&self)->i64{
            let conn=rusqlite::Connection::open(self.context.home.join("sessions.db")).unwrap();
            conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get(0)).unwrap()
        }
        async fn capture(&self,manager:&Arc<UtcPilotManager>)->ForwardReview{
            let id=manager.issue_reply(&self.context,"one").ok().unwrap();
            let clock=manager.start_reply(&self.context,"one",&id).await.ok().unwrap();
            let ReplyCaptureOutcome::Captured(view)=manager.capture_reply_clock(&self.context,"one",&clock.review.id,ReplyReadDecision::CaptureForOptionalReply).ok().unwrap() else{panic!("expected capture")};
            view
        }
    }

    #[tokio::test]
    async fn default_off_distinct_mode_tokens_and_exact_two_request_owner_flow() {
        let server=Server::new().await;
        assert!(!GatewayConfig::default().native_utc_reply_pilot);
        for (selected,loaded) in [(false,false),(false,true),(true,false)] {
            let f=Fixture::new(&server,selected,loaded);
            assert!(f.manager().issue_reply(&f.context,"one").is_err());
        }
        let f=Fixture::enabled(&server);
        let other=Fixture::enabled(&server);
        let manager=f.manager();
        let before=f.revision();
        let id=manager.issue_reply(&f.context,"one").ok().unwrap();
        assert!(manager.start(&f.context,"one",&id).await.is_err());
        assert!(manager.start_reply(&f.context,"two",&id).await.is_err());
        assert_eq!(server.count(),0);
        let clock=manager.start_reply(&f.context,"one",&id).await.ok().unwrap();
        assert_eq!(server.count(),1);
        assert!(manager.review(&f.context,"one").is_none());
        assert!(manager.review_reply_clock(&f.context,"one").is_some());
        assert!(manager.decide(&f.context,"one",&clock.review.id,UtcReadDecision::ApproveUtcRead).is_err());
        let lo=chrono::Utc::now();
        let ReplyCaptureOutcome::Captured(captured)=manager.capture_reply_clock(&f.context,"one",&clock.review.id,ReplyReadDecision::CaptureForOptionalReply).ok().unwrap() else{panic!("expected capture")};
        let hi=chrono::Utc::now();
        let stamp=chrono::DateTime::parse_from_rfc3339(&captured.timestamp_utc).unwrap().with_timezone(&chrono::Utc);
        assert!(stamp>=lo && stamp<=hi);
        assert_eq!(server.count(),1,"no timestamp may leave before second approval");
        assert_ne!(captured.forward_id,clock.review.id);
        assert!(manager.review(&f.context,"one").is_none());
        assert_eq!(manager.review_forward(&f.context,"one").unwrap().timestamp_utc,captured.timestamp_utc);
        assert!(manager.forward_reply(&other.context,"one",&captured.forward_id,ForwardDecision::ApproveForward).await.is_err());
        assert!(manager.forward_reply(&f.context,"two",&captured.forward_id,ForwardDecision::ApproveForward).await.is_err());
        assert!(manager.forward_reply(&f.context,"one",&clock.review.id,ForwardDecision::ApproveForward).await.is_err());
        assert_eq!(server.count(),1);
        assert_eq!(f.claims(),1);
        let ReplyOutcome::TextProposal{proposal,meaning}=manager.forward_reply(&f.context,"one",&captured.forward_id,ForwardDecision::ApproveForward).await.ok().unwrap() else{panic!("expected text")};
        assert_eq!(proposal.plain_text(),"Synthetic local UTC <answer>");
        assert_eq!(proposal.escaped_html(),"Synthetic local UTC &lt;answer&gt;");
        assert!(meaning.contains("history saved"));
        assert_eq!(server.count(),2);
        assert!(manager.forward_reply(&f.context,"one",&captured.forward_id,ForwardDecision::ApproveForward).await.is_err());
        assert_eq!(f.claims(),0);
        assert_eq!(f.revision(),before);
        {
            let records=server.mock.requests.lock().unwrap();
            assert!(!records[0].0 && !records[1].0);
            let body=&records[1].1;
            assert_eq!(body["messages"],json!([
                {"role":"user","content":FIXED_QUESTION},
                {"role":"assistant","content":null,"tool_calls":[{"id":"fixture-exact-call","type":"function","function":{"name":FIXED_TOOL,"arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"fixture-exact-call","content":captured.timestamp_utc}
            ]));
            for name in ["tools","functions","tool_choice","function_call"] {assert!(body.get(name).is_none());}
            assert!(!body.to_string().contains("PRIVATE_REPLY_HISTORY"));
            assert_eq!(body["model"],records[0].1["model"]);
        }
        // Existing capture-only path still forbids reply approval and
        // returns the captured time without a second model request.
        let id=manager.issue(&f.context,"one").ok().unwrap();
        assert!(manager.start_reply(&f.context,"one",&id).await.is_err());
        let clock=manager.start(&f.context,"one",&id).await.ok().unwrap();
        assert!(manager.capture_reply_clock(&f.context,"one",&clock.review.id,ReplyReadDecision::CaptureForOptionalReply).is_err());
        assert!(matches!(manager.decide(&f.context,"one",&clock.review.id,UtcReadDecision::ApproveUtcRead),Ok(UtcPilotOutcome::Captured{..})));
        assert_eq!(server.count(),3);
        assert_eq!(f.claims(),0);
        assert_eq!(f.revision(),before);
    }

    #[tokio::test]
    async fn denial_cancel_expiry_and_malformed_second_response_never_persist_or_retry() {
        let server=Server::new().await;
        let f=Fixture::enabled(&server);
        let manager=f.manager();
        let before=f.revision();
        let captured=f.capture(&manager).await;
        assert!(matches!(manager.forward_reply(&f.context,"one",&captured.forward_id,ForwardDecision::Deny).await,Ok(ReplyOutcome::Denied)));
        assert_eq!(server.count(),1);
        assert_eq!(f.claims(),0);
        let captured=f.capture(&manager).await;
        assert!(manager.cancel_reply(&f.context,"one",&captured.start_id));
        assert!(manager.forward_reply(&f.context,"one",&captured.forward_id,ForwardDecision::ApproveForward).await.is_err());
        assert_eq!(server.count(),2);
        assert_eq!(f.claims(),0);
        let captured=f.capture(&manager).await;
        {
            let mut state=manager.state.lock().unwrap();
            let Phase::Captured(_,pending)=&mut state.phase else{panic!("expected capture")};
            pending.reading.turn.ticket.expires=Instant::now()-Duration::from_millis(1);
        }
        assert!(manager.forward_reply(&f.context,"one",&captured.forward_id,ForwardDecision::ApproveForward).await.is_err());
        assert_eq!(server.count(),3);
        assert_eq!(f.claims(),0);
        for (i,mode) in [1,2,3,4,5].into_iter().enumerate(){
            let captured=f.capture(&manager).await;
            server.mock.reply_mode.store(mode,Ordering::SeqCst);
            assert!(manager.forward_reply(&f.context,"one",&captured.forward_id,ForwardDecision::ApproveForward).await.is_err());
            assert_eq!(server.count(),5+i*2);
            assert_eq!(f.claims(),0);
            assert_eq!(f.revision(),before);
        }
        // Stale selected profile cannot be sent even after the first read.
        let captured=f.capture(&manager).await;
        let count=server.count();
        nero_config::private_file::write_private_file(&f.context.home.join("config.yaml"),b"synthetic changed profile").unwrap();
        assert!(manager.forward_reply(&f.context,"one",&captured.forward_id,ForwardDecision::ApproveForward).await.is_err());
        assert_eq!(server.count(),count);
        assert_eq!(f.claims(),0);
        assert_eq!(f.revision(),before);
    }

    #[tokio::test]
    async fn first_deny_and_original_timer_release_captured_without_second_request() {
        let server=Server::new().await;
        let f=Fixture::enabled(&server);
        let manager=f.manager();
        let before=f.revision();
        let id=manager.issue_reply(&f.context,"one").ok().unwrap();
        let clock=manager.start_reply(&f.context,"one",&id).await.ok().unwrap();
        assert!(matches!(manager.capture_reply_clock(&f.context,"one",&clock.review.id,ReplyReadDecision::Deny),Ok(ReplyCaptureOutcome::Denied)));
        assert_eq!(server.count(),1);
        assert_eq!(f.claims(),0);
        // The original expiry task owns a Weak reference until its deadline;
        // use a fresh controller for the short real-timer fixture.
        drop(manager);
        let mut manager=f.manager();
        Arc::get_mut(&mut manager).unwrap().pending_window=Duration::from_millis(500);
        let captured=f.capture(&manager).await;
        assert_eq!(f.claims(),1);
        tokio::time::timeout(Duration::from_secs(3),async {
            while f.claims()!=0{tokio::time::sleep(Duration::from_millis(20)).await;}
        }).await.unwrap();
        assert!(manager.review_forward(&f.context,"one").is_none());
        assert!(manager.forward_reply(&f.context,"one",&captured.forward_id,ForwardDecision::ApproveForward).await.is_err());
        assert_eq!(server.count(),2);
        assert_eq!(f.revision(),before);
    }

    #[tokio::test]
    async fn in_flight_forward_cancel_abort_stale_and_shutdown_no_returned_or_saved_reply(){
        for action in ["cancel","abort","stale","shutdown"]{
            let server=Server::new().await;
            let f=Fixture::enabled(&server);
            let manager=f.manager();
            let before=f.revision();
            let captured=f.capture(&manager).await;
            server.mock.reply_mode.store(6,Ordering::SeqCst);
            let worker=manager.clone();
            let context=f.context.clone();
            let id=captured.forward_id.clone();
            let pending=tokio::spawn(async move{worker.forward_reply(&context,"one",&id,ForwardDecision::ApproveForward).await});
            tokio::time::timeout(Duration::from_secs(3),server.mock.reply_started.notified()).await.unwrap();
            assert_eq!(f.claims(),1);
            match action{
                "cancel"=>{
                    assert!(manager.cancel_reply(&f.context,"one",&captured.start_id));
                    assert!(tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().ok().unwrap().is_err());
                }
                "abort"=>{
                    pending.abort();
                    assert!(pending.await.err().unwrap().is_cancelled());
                }
                "stale"=>{
                    let conn=rusqlite::Connection::open(f.context.home.join("sessions.db")).unwrap();
                    conn.execute("UPDATE sessions SET title='External synthetic revision' WHERE id='one'",[]).unwrap();
                    drop(conn);
                    server.mock.release.notify_one();
                    assert!(tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().ok().unwrap().is_err());
                }
                _=>{
                    manager.shutdown();
                    assert!(tokio::time::timeout(Duration::from_secs(3),pending).await.unwrap().ok().unwrap().is_err());
                }
            }
            assert_eq!(f.claims(),0);
            let snapshot=snapshot_http_session(&f.context.home,"one").unwrap();
            assert_eq!(snapshot.messages.len(),1);
            assert_eq!(snapshot.messages[0].content.as_deref(),Some("PRIVATE_REPLY_HISTORY"));
            if action!="stale"{assert_eq!(snapshot.revision,before);}
            assert_eq!(server.count(),2);
        }
    }
}

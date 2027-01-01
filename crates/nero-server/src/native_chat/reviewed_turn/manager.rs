//! Staged owner-local UTC controller, not connected to any active route/UI.
//! Default off; exact private listener provenance, fixed unauthenticated
//! literal IPv4 loopback provider, one fixed question/tool, no history,
//! no arbitrary tools or persistence. The optional reply protocol is a held,
//! separate opt-in capability with no active route/UI. The existing capture-only
//! mode never forwards. Do not expose held reply controls without audit.
use super::*;
mod continuation;
// Held API types for an independently reviewed future host integration.
#[allow(unused_imports)]
pub(crate) use continuation::{ReservedForward,ForwardDecision, ForwardReview, ReplyCaptureOutcome, ReplyReadDecision, ReplyOutcome, ReplyTextProposal};

const START_WINDOW: Duration = Duration::from_secs(60);
const FIXED_QUESTION: &str = "What is the current UTC date and time? Request the defined UTC time function exactly once.";

fn local_provider(context: &NativeTextContext) -> Result<TextProvider<'_>, ChatFailure> {
    if !(context.utc_pilot_listener || context.utc_pilot_desktop) || context.credential.is_some() {
        return Err(ChatFailure::unavailable());
    }
    context.stamp()?;
    local_provider_config(&context.config)
}

/// Shared strict, no-I/O eligibility check. The desktop constructor invokes
/// this before any credential resolution, and the manager repeats it.
pub(in crate::native_chat) fn local_provider_config(config: &GatewayConfig) -> Result<TextProvider<'_>, ChatFailure> {
    if !config.native_utc_pilot { return Err(ChatFailure::unavailable()); }
    let configured = provider(config).ok_or_else(ChatFailure::unavailable)?;
    let port = configured.url.port().ok_or_else(ChatFailure::unavailable)?;
    let (name, _) = configured.route.split_once(':').ok_or_else(ChatFailure::unavailable)?;
    let base = config.llm_providers.get(name).and_then(|p| p.base_url.as_deref())
        .ok_or_else(ChatFailure::unavailable)?;
    // Check the RAW selected URL as well as the parsed endpoint, disallowing
    // alternate IPv4 spellings, localhost DNS, userinfo, other paths, remote
    // services, implicit/default ports and all credential references.
    let expected = format!("http://127.0.0.1:{port}/v1");
    if port == 0 || (base != expected && base != format!("{expected}/"))
        || configured.url.as_str() != format!("{expected}/chat/completions")
        || configured.stream || configured.key_spec.is_some()
    {
        return Err(ChatFailure::unavailable());
    }
    Ok(configured)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IntentMode { CaptureOnly, ReplyOffer }
#[derive(Clone)]
struct Intent {
    id: String,
    session: String,
    identity: SessionDbIdentity,
    revision: [u8; 32],
    expires: Instant,
    mode: IntentMode,
}
#[derive(Clone)]
struct Active {
    id: String,
    session: String,
    cancel: Arc<AtomicBool>,
    mode: IntentMode,
}
enum Phase {
    Idle,
    Starting(Active),
    Pending(Active, PendingPilotReview),
    Finishing(Active),
    Captured(Active, continuation::PendingForward),
    Forwarding(Active),
}
struct State {
    closed: bool,
    intent: Option<Intent>,
    phase: Phase,
}
impl Default for State {
    fn default() -> Self {
        Self { closed: false, intent: None, phase: Phase::Idle }
    }
}
/// Safe pending view. IDs reference the exact stored host object, not grants.
pub(crate) struct PendingView {
    pub start_id: String,
    pub review: PilotReview,
}
pub(crate) enum UtcPilotOutcome {
    Denied,
    Captured { timestamp_utc: String, meaning: &'static str },
}

fn clock_review(mode: IntentMode, mut review: PilotReview) -> PilotReview {
    if mode == IntentMode::ReplyOffer {
        review.title = "Current UTC date/time for optional local reply";
        review.scope = "Read the host UTC clock and retain it for a possible separately approved local-model reply. Nothing is forwarded now or saved.";
    }
    review
}

/// Synchronously reserved exact start and claim. Field drop order releases
/// the claim before publishing Idle even if the async continuation is never
/// polled, e.g. its HTTP client disconnects immediately.
pub(crate) struct ReservedStart {
    turn: PilotTurn,
    active: Active,
    mode: IntentMode,
    phase: PhaseGuard,
}

/// Bounded one intent/one active operation per selected listener profile.
/// No serialized grant or persisted tool result. A Weak timer owns no claim.
pub(crate) struct UtcPilotManager {
    context: NativeTextContext,
    state: Mutex<State>,
    pending_window: Duration,
}
impl UtcPilotManager {
    pub(crate) fn new(context: &NativeTextContext) -> Result<Arc<Self>, ChatFailure> {
        local_provider(context)?;
        Ok(Arc::new(Self {
            context: context.clone(),
            state: Mutex::new(State::default()),
            pending_window: REVIEW_WINDOW,
        }))
    }
    fn check_context(&self, context: &NativeTextContext) -> Result<(), ChatFailure> {
        if self.context.home != context.home || !Arc::ptr_eq(&self.context.config, &context.config) {
            return Err(ChatFailure::conflict());
        }
        local_provider(&self.context)?;
        Ok(())
    }
    pub(crate) fn available(&self, context: &NativeTextContext) -> bool {
        self.check_context(context).is_ok()
            && self.state.lock().is_ok_and(|state| !state.closed)
    }
    /// Actual phase occupancy, including a cancelled in-flight request
    /// until its owning future returns and releases the claim.
    pub(crate) fn idle(&self)->bool{
        self.state.lock().is_ok_and(|state|matches!(&state.phase,Phase::Idle))
    }
    /// Safe exact in-flight start ID for the selected local owner pane.
    /// Exposes no model response or tool call and does not create a claim.
    pub(crate) fn in_flight(&self, context: &NativeTextContext, session: &str) -> Option<String> {
        self.in_flight_mode(context, session, IntentMode::CaptureOnly)
    }
    fn in_flight_mode(&self, context: &NativeTextContext, session: &str, mode: IntentMode) -> Option<String> {
        if self.context.home != context.home || !Arc::ptr_eq(&self.context.config, &context.config) {
            return None;
        }
        let state = self.state.lock().ok()?;
        if state.closed { return None; }
        match &state.phase {
            Phase::Starting(active) | Phase::Finishing(active) | Phase::Forwarding(active)
                if active.session == session && active.mode == mode => Some(active.id.clone()),
            _ => None,
        }
    }

    /// Trusted local owner GET may request an exact start intent, not a send.
    /// No provider call/claim created here, no snapshot content retained.
    pub(crate) fn issue(
        &self, context: &NativeTextContext, session: &str,
    ) -> Result<String, ChatFailure> {
        self.issue_mode(context, session, IntentMode::CaptureOnly)
    }
    fn issue_mode(&self, context: &NativeTextContext, session: &str, mode: IntentMode) -> Result<String, ChatFailure> {
        self.check_context(context)?;
        if mode == IntentMode::ReplyOffer { self.check_reply_context(context)?; }
        let snapshot = snapshot_http_session(&self.context.home, session).map_err(scope_error)?;
        self.check_context(context)?;
        let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
        if state.closed || !matches!(&state.phase, Phase::Idle) {
            return Err(ChatFailure::conflict());
        }
        let id = uuid::Uuid::new_v4().to_string();
        state.intent = Some(Intent {
            id: id.clone(), session: session.into(), identity: snapshot.identity,
            revision: snapshot.revision, expires: Instant::now() + START_WINDOW, mode,
        });
        Ok(id)
    }
    /// Consumes the exact intent; a dropped HTTP/host future drops its own
    /// claim and clears only its matching phase through PhaseGuard.
    pub(crate) async fn start(
        self: &Arc<Self>, context: &NativeTextContext, session: &str, id: &str,
    ) -> Result<PendingView, ChatFailure> {
        let reserved=self.reserve_start(context,session,id)?;
        self.complete_start(reserved).await
    }
    pub(crate) fn reserve_start(
        self:&Arc<Self>,context:&NativeTextContext,session:&str,id:&str,
    )->Result<ReservedStart,ChatFailure>{
        self.reserve_start_mode(context,session,id,IntentMode::CaptureOnly)
    }
    fn reserve_start_mode(
        self: &Arc<Self>, context: &NativeTextContext, session: &str, id: &str, mode: IntentMode,
    ) -> Result<ReservedStart, ChatFailure> {
        self.check_context(context)?;
        if mode == IntentMode::ReplyOffer { self.check_reply_context(context)?; }
        let (intent, active) = {
            let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
            if state.closed || !matches!(&state.phase, Phase::Idle) {
                return Err(ChatFailure::conflict());
            }
            let found = state.intent.as_ref().filter(|i| {
                i.id == id && i.session == session && i.mode == mode && i.expires > Instant::now()
            }).ok_or_else(ChatFailure::conflict)?;
            let intent = found.clone();
            state.intent = None;
            let active = Active {
                id: intent.id.clone(), session: session.into(), cancel: Arc::new(AtomicBool::new(false)), mode,
            };
            state.phase = Phase::Starting(active.clone());
            (intent, active)
        };
        let phase = PhaseGuard { manager: Arc::downgrade(self), id: active.id.clone() };
        let snapshot = snapshot_http_session(&self.context.home, session).map_err(scope_error)?;
        if snapshot.identity != intent.identity || snapshot.revision != intent.revision
            || intent.expires <= Instant::now()
        {
            return Err(ChatFailure::conflict());
        }
        let turn = PilotTurn::begin(&self.context, session, &snapshot, active.cancel.clone())?;
        Ok(ReservedStart{turn,active,mode,phase})
    }
    /// Inference is outside the shared short mode-admission lock. The
    /// reservation owns the exact phase and durable claim until completion.
    pub(crate) async fn complete_start(self:&Arc<Self>,reserved:ReservedStart)->Result<PendingView,ChatFailure>{
        let _phase=reserved.phase;
        let turn=reserved.turn;
        let active=reserved.active;
        let mode=reserved.mode;
        let session=&active.session;
        let mut pending = request_proposal(turn, &self.context, session).await?;
        pending.turn.ticket.expires = pending.turn.ticket.expires.min(Instant::now() + self.pending_window);
        let expires = pending.turn.ticket.expires;
        let review = clock_review(mode, pending.preview(&self.context, session)?);
        {
            let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
            if state.closed || active.cancel.load(Ordering::Acquire)
                || !matches!(&state.phase, Phase::Starting(current) if current.id == active.id)
            {
                return Err(ChatFailure::conflict());
            }
            state.phase = Phase::Pending(active.clone(), pending);
        }
        self.arm_expiry(active.id.clone(), expires);
        Ok(PendingView { start_id: active.id, review })
    }
    fn arm_expiry(self: &Arc<Self>, id: String, expires: Instant) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep_until(tokio::time::Instant::from_std(expires)).await;
            if let Some(manager) = weak.upgrade() { manager.expire(&id); }
        });
    }
    fn expire(&self, id: &str) {
        let dropped = self.state.lock().ok().and_then(|mut state| {
            let expired = match &state.phase {
                Phase::Pending(active, pending) => active.id == id && pending.turn.ticket.expires <= Instant::now(),
                Phase::Captured(active, captured) => active.id == id && captured.expired(),
                _ => false,
            };
            if expired {
                Some(std::mem::replace(&mut state.phase, Phase::Idle))
            } else { None }
        });
        drop(dropped); // release SQLite claim outside the manager lock
    }
    /// Read only the selected pending safe projection. A stale matching
    /// pending is cancelled and released, not silently re-authorized.
    pub(crate) fn review(&self, context: &NativeTextContext, session: &str) -> Option<PendingView> {
        self.review_mode(context, session, IntentMode::CaptureOnly)
    }
    fn review_mode(&self, context: &NativeTextContext, session: &str, mode: IntentMode) -> Option<PendingView> {
        if self.context.home != context.home || !Arc::ptr_eq(&self.context.config, &context.config) {
            return None;
        }
        let mut state = self.state.lock().ok()?;
        if state.closed { return None; }
        let Phase::Pending(active, pending) = &state.phase else { return None; };
        if active.session != session || active.mode != mode { return None; }
        let scope = self.check_context(context).and_then(|_| {
            if mode == IntentMode::ReplyOffer { self.check_reply_context(context)?; }
            pending.preview(&self.context, session)
        });
        match scope {
            Ok(review) => Some(PendingView { start_id: active.id.clone(), review: clock_review(mode, review) }),
            Err(_) => {
                let old = std::mem::replace(&mut state.phase, Phase::Idle);
                drop(state);
                drop(old);
                None
            }
        }
    }
    /// Exact one-use trusted decision only. Wrong scope/ID does not consume
    /// another pending review. A valid approval reads actual UTC, returns
    /// only captured metadata, and releases the claim with no continuation.
    pub(crate) fn decide(
        self: &Arc<Self>, context: &NativeTextContext, session: &str,
        review_id: &str, decision: UtcReadDecision,
    ) -> Result<UtcPilotOutcome, ChatFailure> {
        if self.context.home != context.home || !Arc::ptr_eq(&self.context.config, &context.config) {
            return Err(ChatFailure::conflict());
        }
        let (active, pending) = {
            let mut state = self.state.lock().map_err(|_| ChatFailure::unavailable())?;
            if state.closed { return Err(ChatFailure::conflict()); }
            match &state.phase {
                Phase::Pending(active, pending)
                    if active.session == session && active.mode == IntentMode::CaptureOnly && pending.review_id == review_id => {}
                _ => return Err(ChatFailure::conflict()),
            }
            let Phase::Pending(active, pending) = std::mem::replace(&mut state.phase, Phase::Idle)
                else { return Err(ChatFailure::conflict()); };
            state.phase = Phase::Finishing(active.clone());
            (active, pending)
        };
        let _guard = PhaseGuard { manager: Arc::downgrade(self), id: active.id.clone() };
        self.check_context(context)?;
        pending.preview(&self.context, session)?;
        if matches!(decision, UtcReadDecision::Deny) {
            drop(pending);
            return Ok(UtcPilotOutcome::Denied);
        }
        let approved = pending.approve_utc_read(&self.context, session, review_id, decision)?;
        let reading = approved.read(&self.context, session)?;
        let timestamp_utc = reading.timestamp_utc(&self.context, session)?;
        drop(reading);
        Ok(UtcPilotOutcome::Captured {
            timestamp_utc, meaning: "Captured host UTC clock only; no result forwarded or conversation history saved.",
        })
    }
    /// Exact selected-start cancellation; no other session can remove it.
    pub(crate) fn cancel(&self, context: &NativeTextContext, session: &str, start_id: &str) -> bool {
        self.cancel_mode(context, session, start_id, IntentMode::CaptureOnly)
    }
    fn cancel_mode(&self, context: &NativeTextContext, session: &str, start_id: &str, mode: IntentMode) -> bool {
        if self.context.home != context.home || !Arc::ptr_eq(&self.context.config, &context.config) {
            return false;
        }
        // Close an unconsumed start page as well as an active request.
        if let Ok(mut state) = self.state.lock() {
            if state.intent.as_ref().is_some_and(|intent| intent.session == session && intent.id == start_id && intent.mode == mode) {
                state.intent = None;
                return true;
            }
        }
        self.cancel_if(|active| active.session == session && active.id == start_id && active.mode == mode, false, false)
    }
    /// Trusted host view switch, never model input. Preserve same-session pane.
    pub(crate) fn cancel_other_view(&self, session: &str) {
        self.cancel_if(|active| active.session != session, false, false);
        if let Ok(mut state) = self.state.lock() {
            if state.intent.as_ref().is_some_and(|intent| intent.session != session) { state.intent = None; }
        }
    }
    /// Navigation into a capture-only or reply page cancels the other
    /// mode/session, even when the conversation ID is the same. Host only.
    pub(crate) fn enter_capture_view(&self, session: &str) {
        self.enter_view(session, IntentMode::CaptureOnly);
    }
    fn enter_view(&self, session: &str, mode: IntentMode) {
        self.cancel_if(|active| active.session != session || active.mode != mode, false, false);
        if let Ok(mut state) = self.state.lock() {
            if state.intent.as_ref().is_some_and(|intent| intent.session != session || intent.mode != mode) {
                state.intent = None;
            }
        }
    }

    /// Trusted host navigation leaves the dedicated pilot even when the
    /// destination is the ordinary chat for the same session.
    pub(crate) fn leave_view(&self) {
        self.cancel_if(|_| true, false, true);
    }
    pub(crate) fn shutdown(&self) {
        self.cancel_if(|_| true, true, true);
    }
    fn cancel_if(&self, matches_active: impl Fn(&Active) -> bool, close: bool, clear_intent: bool) -> bool {
        let Ok(mut state) = self.state.lock() else { return false; };
        if close { state.closed = true; }
        if clear_intent { state.intent = None; }
        let active = match &state.phase {
            Phase::Idle => return false,
            Phase::Starting(active) | Phase::Pending(active, _) | Phase::Finishing(active)
            | Phase::Captured(active, _) | Phase::Forwarding(active) => active,
        };
        if !matches_active(active) { return false; }
        let first_cancel = !active.cancel.swap(true, Ordering::AcqRel);
        // An in-flight future retains its own claim until it ends; never
        // clear its phase early and permit overlapping operations.
        let dropped = if matches!(&state.phase, Phase::Pending(_, _) | Phase::Captured(_, _)) {
            Some(std::mem::replace(&mut state.phase, Phase::Idle))
        } else { None };
        drop(state);
        drop(dropped);
        first_cancel
    }
}
impl Drop for UtcPilotManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}
struct PhaseGuard {
    manager: Weak<UtcPilotManager>,
    id: String,
}
impl Drop for PhaseGuard {
    fn drop(&mut self) {
        let Some(manager) = self.manager.upgrade() else { return; };
        if let Ok(mut state) = manager.state.lock() {
            if matches!(&state.phase, Phase::Starting(active) | Phase::Finishing(active) | Phase::Forwarding(active) if active.id == self.id) {
                state.phase = Phase::Idle;
            }
        };
    }
}

async fn request_proposal(
    turn: PilotTurn, context: &NativeTextContext, session: &str,
) -> Result<PendingPilotReview, ChatFailure> {
    turn.verify(context, session)?;
    let configured = local_provider(context)?;
    let client = reqwest::Client::builder()
        .no_proxy().redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2)).timeout(Duration::from_secs(5))
        .build().map_err(|_| ChatFailure::unavailable())?;
    let mut body = json!({
        "model": configured.model, "stream": false,
        "max_tokens": configured.max_tokens.min(128),
        "messages":[{"role":"user","content":FIXED_QUESTION}],
        "tools":[{"type":"function","function":{
            "name":FIXED_TOOL,"description":"Read current UTC time only after exact owner approval.",
            "parameters":{"type":"object","properties":{},"required":[],"additionalProperties":false}
        }}],
        "tool_choice":{"type":"function","function":{"name":FIXED_TOOL}}
    });
    if let Some(temperature) = configured.temperature { body["temperature"] = json!(temperature); }
    turn.verify(context, session)?;
    let bytes = tokio::select! {
        biased;
        _ = async {
            while !turn.cancelled.load(Ordering::Acquire) && Instant::now() < turn.ticket.expires {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => return Err(ChatFailure::conflict()),
        result = async {
            let response = client.post(configured.url).json(&body).send().await.map_err(|_| ChatFailure::upstream())?;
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
                if bytes.len().saturating_add(chunk.len()) > MAX_PROPOSAL { return Err(ChatFailure::upstream()); }
                bytes.extend_from_slice(&chunk);
            }
            Ok::<_, ChatFailure>(bytes)
        } => result?,
    };
    turn.verify(context, session)?;
    turn.prepare_review(context, session, &bytes)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::{extract::State as AxumState, http::HeaderMap, response::IntoResponse, routing::post, Json, Router};
    use nero_agent::session_scope::{create_http_session, initialize_http_db, rename_http_session};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct Mock {
        records: Arc<Mutex<Vec<(bool, Value)>>>,
        mode: Arc<AtomicUsize>,
        started: Arc<Notify>,
        release: Arc<Notify>,
    }
    async fn endpoint(AxumState(mock): AxumState<Mock>, headers: HeaderMap, Json(body): Json<Value>) -> axum::response::Response {
        mock.records.lock().unwrap().push((headers.contains_key(axum::http::header::AUTHORIZATION), body));
        mock.started.notify_one();
        match mock.mode.load(Ordering::SeqCst) {
            1 => mock.release.notified().await,
            2 => return (StatusCode::TEMPORARY_REDIRECT, [(axum::http::header::LOCATION, "/v1/chat/completions")]).into_response(),
            3 => return Json(json!({"choices":[]})).into_response(),
            _ => {}
        }
        Json(json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{
            "role":"assistant","content":null,"tool_calls":[{"id":"fixture-call","type":"function","function":{
                "name":FIXED_TOOL,"arguments":"{}"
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
            let base = format!("http://{}/v1", listener.local_addr().unwrap());
            let mock = Mock {
                records: Arc::new(Mutex::new(Vec::new())),
                mode: Arc::new(AtomicUsize::new(0)),
                started: Arc::new(Notify::new()),
                release: Arc::new(Notify::new()),
            };
            let app = Router::new().route("/v1/chat/completions", post(endpoint)).with_state(mock.clone());
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
            Self { base, mock, task }
        }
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
        fn new(base: &str, opt_in: bool, loaded_opt_in: bool, key: Option<&str>, stream: bool) -> Self {
            let home = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
            let path = home.path().canonicalize().unwrap();
            initialize_http_db(&path).unwrap();
            create_http_session(&path, "one", "Fixture one", None).unwrap();
            create_http_session(&path, "two", "Fixture two", None).unwrap();
            let conn = rusqlite::Connection::open(path.join("sessions.db")).unwrap();
            conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('one','user','PRIVATE_HISTORY_FIXTURE','fixture')", []).unwrap();
            drop(conn);
            let mut config = GatewayConfig::default();
            config.native_utc_pilot = opt_in;
            config.model = Some("fixture:utc".into());
            config.streaming.enabled = stream;
            config.llm_providers.insert("fixture".into(), nero_config::LlmProviderConfig {
                base_url: Some(base.into()), api_key: key.map(str::to_owned), ..Default::default()
            });
            nero_config::private_file::write_private_file(&path.join("config.yaml"), serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
            config.native_utc_pilot = loaded_opt_in;
            let context = NativeTextContext::for_listener(path, &config).ok().unwrap();
            Self { _home: home, context }
        }
        fn enabled(server: &Server) -> Self { Self::new(&server.base, true, true, None, false) }
        fn snapshot(&self) -> HttpSessionSnapshot { snapshot_http_session(&self.context.home, "one").unwrap() }
        fn claims(&self) -> i64 {
            let conn = rusqlite::Connection::open(self.context.home.join("sessions.db")).unwrap();
            conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims", [], |r| r.get(0)).unwrap()
        }
        fn manager(&self) -> Arc<UtcPilotManager> { UtcPilotManager::new(&self.context).ok().unwrap() }
        async fn pending(&self, manager: &Arc<UtcPilotManager>) -> PendingView {
            let id = manager.issue(&self.context, "one").ok().unwrap();
            manager.start(&self.context, "one", &id).await.ok().unwrap()
        }
    }

    #[tokio::test]
    async fn default_off_and_strict_listener_exact_unauthenticated_loopback_only() {
        let server = Server::new().await;
        assert!(!GatewayConfig::default().native_utc_pilot);
        for (base,opt,loaded,key,stream) in [
            (server.base.clone(), false, false, None, false),
            (server.base.clone(), true, false, None, false),
            (server.base.clone(), false, true, None, false),
            (server.base.clone(), true, true, Some("synthetic-fixture-key"), false),
            (server.base.clone(), true, true, None, true),
            (server.base.replace("127.0.0.1","localhost"), true, true, None, false),
            (server.base.replace("127.0.0.1","127.1"), true, true, None, false),
            (server.base.replace("/v1","/different"), true, true, None, false),
        ] {
            let f = Fixture::new(&base,opt,loaded,key,stream);
            assert!(UtcPilotManager::new(&f.context).is_err());
        }
        let f = Fixture::enabled(&server);
        let programmatic = NativeTextContext::from_loaded_server(f.context.home.clone(), f.context.config.clone()).ok().unwrap();
        assert!(UtcPilotManager::new(&programmatic).is_err());
        let desktop = NativeTextContext::from_explicit_profile(f.context.home.clone()).ok().unwrap();
        assert!(UtcPilotManager::new(&desktop).is_err());
        assert_eq!(server.count(), 0);
    }

    #[tokio::test]
    async fn actual_owner_pilot_one_use_start_safe_review_exact_read_and_no_history() {
        let server = Server::new().await;
        let f = Fixture::enabled(&server);
        let other = Fixture::enabled(&server);
        let manager = f.manager();
        let before = f.snapshot();
        let id = manager.issue(&f.context, "one").ok().unwrap();
        assert_eq!(server.count(), 0);
        assert!(manager.start(&f.context, "two", &id).await.is_err());
        assert!(manager.start(&other.context, "one", &id).await.is_err());
        let view = manager.start(&f.context, "one", &id).await.ok().unwrap();
        assert_eq!(view.start_id, id);
        assert!(!view.review.execution_authorized);
        assert!(manager.start(&f.context, "one", &id).await.is_err());
        assert!(manager.issue(&f.context, "one").is_err());
        assert!(manager.review(&f.context, "two").is_none());
        assert!(manager.decide(&other.context, "one", &view.review.id, UtcReadDecision::ApproveUtcRead).is_err());
        assert!(manager.decide(&f.context, "two", &view.review.id, UtcReadDecision::ApproveUtcRead).is_err());
        assert!(manager.decide(&f.context, "one", "wrong", UtcReadDecision::ApproveUtcRead).is_err());
        assert!(manager.review(&f.context, "one").is_some());
        assert_eq!(f.claims(), 1);
        let lower = chrono::Utc::now();
        let outcome = manager.decide(&f.context, "one", &view.review.id, UtcReadDecision::ApproveUtcRead).ok().unwrap();
        let upper = chrono::Utc::now();
        let UtcPilotOutcome::Captured { timestamp_utc, meaning } = outcome else { panic!("expected clock") };
        let read = chrono::DateTime::parse_from_rfc3339(&timestamp_utc).unwrap().with_timezone(&chrono::Utc);
        assert!(read >= lower && read <= upper);
        assert!(meaning.contains("no result forwarded"));
        assert!(manager.decide(&f.context, "one", &view.review.id, UtcReadDecision::ApproveUtcRead).is_err());
        assert_eq!(f.claims(), 0);
        assert_eq!(f.snapshot().revision, before.revision);
        assert_eq!(server.count(), 1);
        {
            let records = server.mock.records.lock().unwrap();
            assert!(!records[0].0);
            assert_eq!(records[0].1["messages"], json!([{"role":"user","content":FIXED_QUESTION}]));
            assert_eq!(records[0].1["tools"].as_array().unwrap().len(), 1);
            assert_eq!(records[0].1["tools"][0]["function"]["name"], FIXED_TOOL);
            assert!(!records[0].1.to_string().contains("PRIVATE_HISTORY_FIXTURE"));
        }
        let view = f.pending(&manager).await;
        assert!(matches!(manager.decide(&f.context, "one", &view.review.id, UtcReadDecision::Deny), Ok(UtcPilotOutcome::Denied)));
        assert_eq!(server.count(), 2);
        assert_eq!(f.claims(), 0);
        assert_eq!(f.snapshot().revision, before.revision);
    }

    #[tokio::test]
    async fn manager_timer_drop_view_switch_and_shutdown_release_pending_claim() {
        let server = Server::new().await;
        let f = Fixture::enabled(&server);
        let before = f.snapshot();
        let mut manager = f.manager();
        Arc::get_mut(&mut manager).unwrap().pending_window = Duration::from_millis(100);
        let view = f.pending(&manager).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            while f.claims() != 0 { tokio::time::sleep(Duration::from_millis(20)).await; }
        }).await.unwrap();
        assert!(manager.review(&f.context, "one").is_none());
        assert!(manager.decide(&f.context, "one", &view.review.id, UtcReadDecision::ApproveUtcRead).is_err());
        drop(manager);
        let manager = f.manager();
        let view = f.pending(&manager).await;
        assert!(!manager.cancel(&f.context, "two", &view.start_id));
        manager.cancel_other_view("two");
        assert_eq!(f.claims(), 0);
        let _ = f.pending(&manager).await;
        manager.shutdown();
        assert_eq!(f.claims(), 0);
        assert!(manager.issue(&f.context, "one").is_err());
        drop(manager);
        let manager = f.manager();
        let _ = f.pending(&manager).await;
        let weak = Arc::downgrade(&manager);
        assert_eq!(f.claims(), 1);
        drop(manager);
        assert!(weak.upgrade().is_none(), "timer must not retain controller");
        assert_eq!(f.claims(), 0);
        assert_eq!(f.snapshot().revision, before.revision);
    }

    #[tokio::test]
    async fn in_flight_cancel_abort_stale_and_bad_responses_never_leave_claim_or_history() {
        for mode in ["cancel","abort","stale"] {
            let server = Server::new().await;
            let f = Fixture::enabled(&server);
            let manager = f.manager();
            let before = f.snapshot();
            server.mock.mode.store(1, Ordering::SeqCst);
            let id = manager.issue(&f.context, "one").ok().unwrap();
            let start_id = id.clone();
            let cloned = manager.clone();
            let context = f.context.clone();
            let task = tokio::spawn(async move { cloned.start(&context, "one", &id).await });
            tokio::time::timeout(Duration::from_secs(3), server.mock.started.notified()).await.unwrap();
            assert_eq!(f.claims(), 1);
            assert!(manager.issue(&f.context, "one").is_err());
            match mode {
                "cancel" => {
                    assert!(!manager.cancel(&f.context, "two", &start_id));
                    assert!(manager.cancel(&f.context, "one", &start_id));
                    assert!(tokio::time::timeout(Duration::from_secs(3), task).await.unwrap().ok().unwrap().is_err());
                }
                "abort" => {
                    task.abort();
                    assert!(task.await.err().unwrap().is_cancelled());
                }
                _ => {
                    let conn = rusqlite::Connection::open(f.context.home.join("sessions.db")).unwrap();
                    conn.execute("UPDATE sessions SET title='External fixture change' WHERE id='one'", []).unwrap();
                    drop(conn);
                    server.mock.release.notify_one();
                    assert!(tokio::time::timeout(Duration::from_secs(3), task).await.unwrap().ok().unwrap().is_err());
                }
            }
            assert_eq!(f.claims(), 0);
            assert!(manager.review(&f.context, "one").is_none());
            assert!(manager.issue(&f.context, "one").is_ok());
            assert_eq!(f.snapshot().messages[0].content, before.messages[0].content);
            assert_eq!(f.snapshot().messages.len(), before.messages.len());
        }
        let server = Server::new().await;
        let f = Fixture::enabled(&server);
        let manager = f.manager();
        let id = manager.issue(&f.context, "one").ok().unwrap();
        rename_http_session(&f.context.home, "one", "Stale intent").unwrap();
        assert!(manager.start(&f.context, "one", &id).await.is_err());
        assert_eq!(server.count(), 0);
        for (index,mode) in [2,3].into_iter().enumerate() {
            server.mock.mode.store(mode, Ordering::SeqCst);
            let id = manager.issue(&f.context, "one").ok().unwrap();
            assert!(manager.start(&f.context, "one", &id).await.is_err());
            assert_eq!(server.count(), index + 1);
            assert_eq!(f.claims(), 0);
        }
        server.mock.mode.store(0, Ordering::SeqCst);
        let view = f.pending(&manager).await;
        nero_config::private_file::write_private_file(&f.context.home.join("config.yaml"), b"synthetic profile change").unwrap();
        assert!(manager.decide(&f.context, "one", &view.review.id, UtcReadDecision::ApproveUtcRead).is_err());
        assert_eq!(f.claims(), 0);
        assert_eq!(f.snapshot().messages.len(), 1);
    }
}

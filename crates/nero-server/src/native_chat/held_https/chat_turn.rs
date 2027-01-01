//! Held actual authenticated, tool-free native ChatOnly turn. No active
//! route, UI, provider registration or generic dispatcher. Owner review,
//! exact loaded config, prior physical session snapshot and claim are
//! mandatory. Only the cfg(test) fixture can supply independent TLS trust.
use super::super::{
    profile_stamp, prompt_history, valid_text, verify_snapshot, Claim, Ticket, MAX_PROMPT_BYTES,
};
use super::{
    parse_text_response, prepare as prepare_https, receive_complete, HeldHttpsRoute, PinError,
    PinnedHttps,
};
use nero_agent::session_scope::{
    append_claimed_profile_agent_result_with_guarded_receipt,
    context_preference::AbsentContextPreference, snapshot_http_session, CommittedHttpAgentResult,
    HttpSessionSnapshot,
};
use nero_config::{
    reviewed_https::{HeldCredentialReview, HeldCredentialScope},
    GatewayConfig,
};
use nero_core::Message;
use serde_json::{json, Value};
use std::{
    future::Future,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
const REVIEW_TTL: Duration = Duration::from_secs(60);

/// One selected private owner/route/session, exact literal text projected for
/// review only. No request or credential read yet. Absent remembered scope
/// proof refuses silent omission of a selected project/skill context.
struct HeldChatReview {
    ticket: Ticket,
    route: HeldHttpsRoute,
    credentials: HeldCredentialReview,
    absence: AbsentContextPreference,
    question: String,
    messages: Vec<Value>,
}
fn allowed(guard: &dyn Fn() -> bool) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(guard)).unwrap_or(false)
}
fn not_cancelled(cancel: &AtomicBool) -> bool {
    !cancel.load(Ordering::Acquire)
}
impl HeldChatReview {
    fn prepare(
        home: &Path,
        owner: &Arc<GatewayConfig>,
        session: &str,
        route: HeldHttpsRoute,
        question: &str,
        review_visible_history: bool,
    ) -> Result<Self, PinError> {
        if !valid_text(question, MAX_PROMPT_BYTES) {
            return Err(PinError::Refused);
        }
        let stamp = profile_stamp(home).map_err(|_| PinError::Refused)?;
        let absence =
            AbsentContextPreference::capture(home, session).map_err(|_| PinError::Refused)?;
        let snapshot = snapshot_http_session(home, session).map_err(|_| PinError::Refused)?;
        let messages = if review_visible_history {
            prompt_history(&snapshot, question)
        } else {
            vec![json!({"role":"user","content":question})]
        };
        let credentials =
            HeldCredentialReview::prepare_for_loaded(home, route.clone(), owner.as_ref())
                .map_err(|_| PinError::Refused)?;
        let ticket = Ticket {
            home: home.into(),
            profile: stamp,
            identity: snapshot.identity.clone(),
            revision: snapshot.revision,
            owner: Arc::downgrade(owner),
            session: session.into(),
            expires: Instant::now() + REVIEW_TTL,
        };
        if verify_snapshot(&ticket).is_err() || !absence.pending_current() {
            return Err(PinError::Refused);
        }
        Ok(Self {
            ticket,
            route,
            credentials,
            absence,
            question: question.into(),
            messages,
        })
    }
    /// Exact review payload, only for trusted owner surface. No automatic
    /// inclusion or display in generic chat/model selection.
    fn reviewed_messages(&self) -> &[Value] {
        &self.messages
    }

    /// Production connector path is still held/unreferenced. Explicit owner
    /// admission guard MUST be synchronous/read-only and must not access DB
    /// (also rechecked inside exact claim transaction). This consumes review.
    async fn execute(
        self,
        home: &Path,
        owner: &Arc<GatewayConfig>,
        session: &str,
        cancel: &AtomicBool,
        guard: &dyn Fn() -> bool,
    ) -> Result<CommittedHttpAgentResult, PinError> {
        self.execute_with_connector(
            home,
            owner,
            session,
            cancel,
            guard,
            |route, deadline| async move { prepare_https(&route, deadline).await },
        )
        .await
    }

    /// Exact internal connector seam; production caller above is fixed. Test
    /// module supplies actual synthetic TLS, never an externally chosen client.
    async fn execute_with_connector<F, Fut>(
        self,
        home: &Path,
        owner: &Arc<GatewayConfig>,
        session: &str,
        cancel: &AtomicBool,
        guard: &dyn Fn() -> bool,
        connector: F,
    ) -> Result<CommittedHttpAgentResult, PinError>
    where
        F: FnOnce(HeldHttpsRoute, Instant) -> Fut,
        Fut: Future<Output = Result<PinnedHttps, PinError>>,
    {
        let Self {
            ticket,
            route,
            credentials,
            absence,
            question,
            messages,
        } = self;
        let pending = || {
            home == ticket.home
                && session == ticket.session
                && ticket
                    .owner
                    .upgrade()
                    .is_some_and(|o| Arc::ptr_eq(&o, owner))
                && Instant::now() < ticket.expires
                && not_cancelled(cancel)
                && allowed(guard)
                && verify_snapshot(&ticket).is_ok()
                && absence.pending_current()
                && Instant::now() < ticket.expires
                && not_cancelled(cancel)
        };
        if !pending() {
            return Err(PinError::Refused);
        }
        let mut scope = credentials
            .approve_if(home, &pending)
            .map_err(|_| PinError::Refused)?;
        if !pending() || !scope.still_current(home) {
            return Err(PinError::Refused);
        }
        let deadline = scope.execution_deadline();
        // Pending token expiry is separate from the bounded active deadline.
        // No credential in outgoing visible content, no hidden rows/tools.
        if messages.iter().any(|m| {
            m.get("content").and_then(Value::as_str).is_none_or(|text| {
                !scope.text_excludes_bearer(text)
                    || nero_tools::credential_guard::detect_secrets(text).is_some()
            })
        }) {
            return Err(PinError::Refused);
        }
        let claim = Claim::acquire_profile(&ticket, &absence).map_err(|_| PinError::Refused)?;
        let snapshot = verify_snapshot(&ticket).map_err(|_| PinError::Refused)?;
        let active_without_scope = || {
            Instant::now() < deadline
                && not_cancelled(cancel)
                && allowed(guard)
                && claim.still_owned().is_ok()
                && verify_snapshot(&ticket).is_ok()
                && absence.still_current()
                && Instant::now() < deadline
                && not_cancelled(cancel)
        };
        if !active_without_scope() || !scope.still_current(home) {
            return Err(PinError::Refused);
        }
        let pinned = cancelled_future(cancel, deadline, connector(route.clone(), deadline)).await?;
        if pinned.endpoint != route.completion_endpoint()
            || pinned.deadline != deadline
            || !active_without_scope()
            || !scope.still_current(home)
        {
            return Err(PinError::Refused);
        }
        let header = scope
            .take_authorization_header(home, &route, &active_without_scope)
            .map_err(|_| PinError::Refused)?;
        // Check exact selected proof again AFTER sensitive header construction,
        // before sending. One header, one POST, no retry/model fallback.
        if !active_without_scope() || !scope.still_current(home) {
            return Err(PinError::Refused);
        }
        let body =
            json!({"model":route.model(),"messages":messages,"max_tokens":2048,"stream":false});
        let response = cancelled_future(cancel, deadline, async {
            if !active_without_scope() || !scope.still_current(home) {
                return Err(PinError::Refused);
            }
            pinned
                .completion_request()?
                .header(reqwest::header::AUTHORIZATION, header)
                .json(&body)
                .send()
                .await
                .map_err(|_| PinError::Unavailable)
        })
        .await?;
        if !active_without_scope() || !scope.still_current(home) {
            return Err(PinError::Refused);
        }
        let bytes =
            cancelled_future(cancel, deadline, receive_complete(response, deadline)).await?;
        if !active_without_scope() || !scope.still_current(home) {
            return Err(PinError::Refused);
        }
        let answer = parse_text_response(&bytes, route.model(), |text| {
            scope.text_excludes_bearer(text)
        })?;
        if !active_without_scope() || !scope.still_current(home) {
            return Err(PinError::Refused);
        }
        commit_exact(
            &ticket, &snapshot, &scope, &claim, &absence, deadline, cancel, guard, &question,
            &answer, &route,
        )
    }
}

/// Synchronous source guard only, no DB lock nesting. Exact claim, old
/// revision and absent preference are separately checked by the same SQLite
/// writer. No partial result before final atomic commit.
fn commit_exact(
    ticket: &Ticket,
    snapshot: &HttpSessionSnapshot,
    scope: &HeldCredentialScope,
    claim: &Claim,
    absence: &AbsentContextPreference,
    deadline: Instant,
    cancel: &AtomicBool,
    guard: &dyn Fn() -> bool,
    question: &str,
    answer: &str,
    route: &HeldHttpsRoute,
) -> Result<CommittedHttpAgentResult, PinError> {
    let source_current = || {
        Instant::now() < deadline
            && not_cancelled(cancel)
            && allowed(guard)
            && profile_stamp(&ticket.home).is_ok_and(|stamp| stamp == ticket.profile)
            && scope.still_current(&ticket.home)
            && Instant::now() < deadline
            && not_cancelled(cancel)
    };
    let result = [Message::user(question), Message::assistant(answer)];
    append_claimed_profile_agent_result_with_guarded_receipt(
        &ticket.home,
        &ticket.session,
        snapshot,
        question,
        &result,
        &format!("{}:{}", route.provider(), route.model()),
        &claim.claim_id,
        absence,
        &source_current,
    )
    .map_err(|_| PinError::Refused)
}

async fn cancelled_future<T>(
    cancel: &AtomicBool,
    deadline: Instant,
    future: impl Future<Output = Result<T, PinError>>,
) -> Result<T, PinError> {
    if !not_cancelled(cancel) {
        return Err(PinError::Refused);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(PinError::Refused);
    }
    tokio::select! {
        biased;
        _=async{while not_cancelled(cancel){tokio::time::sleep(Duration::from_millis(20)).await;}}=>Err(PinError::Refused),
        result=tokio::time::timeout(remaining,future)=>result.map_err(|_|PinError::Unavailable)?,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tls_fixture::{Fixture as Tls, Mode};
    use super::*;
    use nero_agent::session_scope::{
        append_http_turn, create_http_session, initialize_http_db, open_existing_http_db,
    };
    use std::{os::unix::fs::PermissionsExt, path::PathBuf};
    const QUESTION: &str = "Synthetic next question";
    const SECRET: &str = "SYNTHETIC_ONLY_fixture_token";
    fn route() -> HeldHttpsRoute {
        HeldHttpsRoute::from_supplied_metadata(
            "fixture",
            "https://api.nero-fixture.example.com/v1",
            "vendor/model",
        )
        .unwrap()
    }
    struct Fixture {
        _temp: tempfile::TempDir,
        home: PathBuf,
        owner: Arc<GatewayConfig>,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().canonicalize().unwrap();
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
            let r = route();
            let raw=format!("model: '{}:{}'\nllm_providers:\n  {}:\n    base_url: '{}'\n    api_key: '${{{}}}'\n",r.provider(),r.model(),r.provider(),r.base(),r.credential_ref());
            crate::native_chat::profile_stamp(&home).unwrap_or_else(|_| panic!("fixture profile identity unavailable"));
            nero_config::private_file::write_private_file(
                &home.join("config.yaml"),
                raw.as_bytes(),
            )
            .unwrap();
            nero_config::private_file::write_private_file(
                &home.join(".env"),
                format!("{}={SECRET}\n", r.credential_ref()).as_bytes(),
            )
            .unwrap();
            let owner = Arc::new(serde_yaml::from_str::<GatewayConfig>(&raw).unwrap());
            initialize_http_db(&home).unwrap();
            create_http_session(&home, "owned", "Fixture", None).unwrap();
            create_http_session(&home, "sibling", "Sibling", None).unwrap();
            let snapshot = snapshot_http_session(&home, "owned").unwrap();
            append_http_turn(
                &home,
                "owned",
                &snapshot.identity,
                &snapshot.revision,
                "Prior question",
                "Prior answer",
                None,
            )
            .unwrap();
            let sibling = snapshot_http_session(&home, "sibling").unwrap();
            append_http_turn(
                &home,
                "sibling",
                &sibling.identity,
                &sibling.revision,
                "Never relay sibling",
                "Never relay sibling answer",
                None,
            )
            .unwrap();
            Self {
                _temp: temp,
                home,
                owner,
            }
        }
        fn review(&self, history: bool) -> HeldChatReview {
            HeldChatReview::prepare(&self.home, &self.owner, "owned", route(), QUESTION, history)
                .unwrap()
        }
        fn expected(history: bool) -> Value {
            let messages = if history {
                json!([{"role":"user","content":"Prior question"},{"role":"assistant","content":"Prior answer"},{"role":"user","content":QUESTION}])
            } else {
                json!([{"role":"user","content":QUESTION}])
            };
            json!({"model":"vendor/model","messages":messages,"max_tokens":2048,"stream":false})
        }
        fn snapshot(&self) -> HttpSessionSnapshot {
            snapshot_http_session(&self.home, "owned").unwrap()
        }
        fn assert_idle(&self) {
            let (conn, _) = open_existing_http_db(&self.home, false).unwrap();
            let exists:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",[],|r|r.get(0)).unwrap();
            if exists {
                assert_eq!(
                    conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims", [], |r| r
                        .get::<_, i64>(0))
                        .unwrap(),
                    0
                );
            }
            assert_eq!(
                snapshot_http_session(&self.home, "sibling")
                    .unwrap()
                    .messages
                    .len(),
                2
            );
        }
    }

    #[tokio::test]
    async fn held_https_authenticated_actual_chatonly_exact_review_bearer_and_committed_receipt() {
        for history in [false, true] {
            let f = Fixture::new();
            let old = f.snapshot();
            let review = f.review(history);
            assert_eq!(
                Value::Array(review.reviewed_messages().to_vec()),
                Fixture::expected(history)["messages"]
            );
            assert_eq!(f.snapshot().revision, old.revision);
            let tls = Tls::authenticated(Mode::Ok, Fixture::expected(history)).await;
            tls.assert_zero();
            let cancel = AtomicBool::new(false);
            let receipt = review
                .execute_with_connector(
                    &f.home,
                    &f.owner,
                    "owned",
                    &cancel,
                    &|| true,
                    |route, deadline| {
                        let tls = &tls;
                        async move { Ok(tls.authenticated_pin(&route, deadline)) }
                    },
                )
                .await
                .unwrap();
            let saved = f.snapshot();
            assert!(receipt.matches_snapshot("owned", &saved));
            assert_eq!(saved.messages.len(), 4);
            assert_eq!(saved.messages[0].content, old.messages[0].content);
            assert_eq!(saved.messages[1].content, old.messages[1].content);
            for (actual, previous) in saved.messages.iter().zip(old.messages.iter()) {
                assert_eq!(actual.id, previous.id);
                assert_eq!(actual.created_at, previous.created_at);
            }
            assert_eq!(saved.messages[2].content.as_deref(), Some(QUESTION));
            assert_eq!(saved.messages[3].content.as_deref(), Some("fixture"));
            tls.assert_counts(1, 1);
            f.assert_idle();
        }
    }

    #[tokio::test]
    async fn held_https_authenticated_actual_deny_foreign_stale_before_connection() {
        let f = Fixture::new();
        let old = f.snapshot();
        let cancel = AtomicBool::new(false);
        let tls = Tls::authenticated(Mode::Ok, Fixture::expected(false)).await;
        let foreign = Arc::new(f.owner.as_ref().clone());
        for variant in 0..4 {
            let review = f.review(false);
            if variant == 3 {
                let path = f.home.join(".env");
                let raw = std::fs::read(&path).unwrap();
                nero_config::private_file::write_private_file(&path, &raw).unwrap();
            }
            let owner = if variant == 1 { &foreign } else { &f.owner };
            let session = if variant == 2 { "sibling" } else { "owned" };
            assert!(review
                .execute_with_connector(
                    &f.home,
                    owner,
                    session,
                    &cancel,
                    &|| variant != 0,
                    |route, deadline| {
                        let tls = &tls;
                        async move { Ok(tls.authenticated_pin(&route, deadline)) }
                    }
                )
                .await
                .is_err());
            tls.assert_zero();
            assert_eq!(f.snapshot().revision, old.revision);
            f.assert_idle();
        }
    }

    #[tokio::test]
    async fn held_https_authenticated_actual_cancel_or_same_byte_credential_change_no_turn() {
        for mode in [Mode::PausedHeaders, Mode::PartialBody, Mode::GatedReply] {
            let f = Fixture::new();
            let old = f.snapshot();
            let cancel = AtomicBool::new(false);
            let tls = Tls::authenticated(mode, Fixture::expected(false)).await;
            let review = f.review(false);
            let send = review.execute_with_connector(
                &f.home,
                &f.owner,
                "owned",
                &cancel,
                &|| true,
                |route, deadline| {
                    let tls = &tls;
                    async move { Ok(tls.authenticated_pin(&route, deadline)) }
                },
            );
            let interrupt = async {
                tls.wait_paused().await;
                if matches!(mode, Mode::GatedReply) {
                    let path = f.home.join(".env");
                    let bytes = std::fs::read(&path).unwrap();
                    nero_config::private_file::write_private_file(&path, &bytes).unwrap();
                    tls.release();
                } else {
                    cancel.store(true, Ordering::Release);
                }
            };
            let (result, ()) = tokio::join!(send, interrupt);
            assert!(result.is_err());
            assert_eq!(f.snapshot().revision, old.revision);
            tls.assert_counts(1, 1);
            f.assert_idle();
            if !matches!(mode, Mode::GatedReply) {
                tls.wait_closed().await;
            }
        }
    }
    #[tokio::test]
    async fn held_https_authenticated_actual_invalid_model_secret_echo_and_stale_after_connector_no_save(
    ) {
        let f = Fixture::new();
        let old = f.snapshot();
        let cancel = AtomicBool::new(false);
        for payload in [
            br#"{"model":"wrong","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"fixture"}}]}"#.as_slice(),
            br#"{"model":"vendor/model","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"SYNTHETIC_ONLY_fixture_token"}}]}"#.as_slice(),
        ]{
            let tls=Tls::authenticated(Mode::TextPayload(payload),Fixture::expected(false)).await;
            let review=f.review(false);
            assert!(review.execute_with_connector(&f.home,&f.owner,"owned",&cancel,&||true,
                |route,deadline|{let tls=&tls;async move{Ok(tls.authenticated_pin(&route,deadline))}}).await.is_err());
            tls.assert_counts(1,1);assert_eq!(f.snapshot().revision,old.revision);f.assert_idle();
        }
        let tls = Tls::authenticated(Mode::Ok, Fixture::expected(false)).await;
        let review = f.review(false);
        assert!(review
            .execute_with_connector(
                &f.home,
                &f.owner,
                "owned",
                &cancel,
                &|| true,
                |route, deadline| {
                    let tls = &tls;
                    let home = &f.home;
                    async move {
                        let path = home.join("config.yaml");
                        let bytes = std::fs::read(&path).unwrap();
                        nero_config::private_file::write_private_file(&path, &bytes).unwrap();
                        Ok(tls.authenticated_pin(&route, deadline))
                    }
                }
            )
            .await
            .is_err());
        tls.assert_zero();
        assert_eq!(f.snapshot().revision, old.revision);
        f.assert_idle();
    }
}

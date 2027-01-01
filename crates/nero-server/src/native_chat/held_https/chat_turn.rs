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
    reviewed_https::{HeldCredentialReview, HeldCredentialScope, RemoteCatalogSelection},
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
    // Previous isolated bare-key fixture only. Never use this for a
    // registered provider; its credential review independently refuses it.
    #[cfg(test)]
    fn prepare(
        home: &Path,
        owner: &Arc<GatewayConfig>,
        session: &str,
        route: HeldHttpsRoute,
        question: &str,
        review_visible_history: bool,
    ) -> Result<Self, PinError> {
        let credentials =
            HeldCredentialReview::prepare_for_loaded(home, route.clone(), owner.as_ref())
                .map_err(|_| PinError::Refused)?;
        Self::prepare_inner(
            home,
            owner,
            session,
            route,
            credentials,
            question,
            review_visible_history,
        )
    }
    /// Explicit registered model/credential scope only, inactive catalog.
    /// This held preparation is not reachable via any UI or active route.
    #[cfg(test)]
    fn prepare_registered(
        home: &Path,
        owner: &Arc<GatewayConfig>,
        session: &str,
        selection: RemoteCatalogSelection,
        route: HeldHttpsRoute,
        question: &str,
        review_visible_history: bool,
    ) -> Result<Self, PinError> {
        let credentials = HeldCredentialReview::prepare_registered_for_loaded(
            home,
            selection,
            route.clone(),
            owner.as_ref(),
        )
        .map_err(|_| PinError::Refused)?;
        Self::prepare_inner(
            home,
            owner,
            session,
            route,
            credentials,
            question,
            review_visible_history,
        )
    }
    /// Future active entry requires persisted exact reviewed HTTPS
    /// ChatOnly mode in addition to per-turn owner review. No local Agent
    /// default mutation, provider call or route registration here.
    fn prepare_reviewed_mode(
        home: &Path,
        owner: &Arc<GatewayConfig>,
        session: &str,
        selection: RemoteCatalogSelection,
        route: HeldHttpsRoute,
        question: &str,
        review_visible_history: bool,
    ) -> Result<Self, PinError> {
        let credentials = HeldCredentialReview::prepare_reviewed_mode_for_loaded(
            home,
            selection,
            route.clone(),
            owner.as_ref(),
        )
        .map_err(|_| PinError::Refused)?;
        Self::prepare_inner(
            home,
            owner,
            session,
            route,
            credentials,
            question,
            review_visible_history,
        )
    }
    fn prepare_inner(
        home: &Path,
        owner: &Arc<GatewayConfig>,
        session: &str,
        route: HeldHttpsRoute,
        credentials: HeldCredentialReview,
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
            crate::native_chat::profile_stamp(&home)
                .unwrap_or_else(|_| panic!("fixture profile identity unavailable"));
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
    // Full real registered path: private catalog review/save, private
    // credential-pair review/save, fresh loaded owner and exact held turn.
    // Global runtime still selects local, never an executable remote entry.
    impl Fixture {
        fn registered(bind: bool) -> Self {
            use nero_config::reviewed_https::RemoteChange;
            let mut f = Self::new();
            nero_config::private_file::write_private_file(&f.home.join("config.yaml"),
                b"model: 'local:fixture-model'\nllm_providers:\n  local: {base_url: 'http://127.0.0.1:11434/v1'}\n").unwrap();
            nero_config::private_file::write_private_file(
                &f.home.join(".env"),
                b"OTHER=synthetic\n",
            )
            .unwrap();
            f.catalog_change(RemoteChange::AddProvider {
                alias: "fixture".into(),
                base: route().base().into(),
                model: route().model().into(),
            });
            if bind {
                f.bind_registered();
            }
            f
        }
        fn reload_registered(&mut self) {
            self.owner = Arc::new(
                serde_yaml::from_slice(&std::fs::read(self.home.join("config.yaml")).unwrap())
                    .unwrap(),
            );
        }
        fn catalog_change(&mut self, change: nero_config::reviewed_https::RemoteChange) {
            use nero_config::reviewed_https::{
                remote_catalog, review_remote_change, save_remote_change_if,
            };
            let selected = remote_catalog(&self.home).unwrap();
            let review = review_remote_change(&self.home, selected, change).unwrap();
            save_remote_change_if(&self.home, review, || true).unwrap();
            self.reload_registered();
        }
        fn bind_registered(&self) {
            use nero_config::reviewed_https::{
                remote_catalog, review_remote_credential, save_remote_credential_if,
                RemoteCredentialChange,
            };
            let review = review_remote_credential(
                &self.home,
                remote_catalog(&self.home).unwrap(),
                route().provider(),
                RemoteCredentialChange::BindOrReplace(SECRET.into()),
            )
            .unwrap();
            assert!(save_remote_credential_if(&self.home, review, || true)
                .unwrap()
                .still_current(&self.home));
        }
        fn registered_review(
            &self,
            requested: HeldHttpsRoute,
            history: bool,
        ) -> Result<HeldChatReview, PinError> {
            HeldChatReview::prepare_registered(
                &self.home,
                &self.owner,
                "owned",
                nero_config::reviewed_https::remote_catalog(&self.home).unwrap(),
                requested,
                QUESTION,
                history,
            )
        }
    }
    #[tokio::test]
    async fn held_https_registered_actual_bound_pair_tls_exact_model_history_and_receipt() {
        use nero_config::reviewed_https::RemoteChange;
        let mut f = Fixture::registered(true);
        // Add a second model without changing credential origin/generation.
        // Only selected exact registered model may use the binding.
        f.catalog_change(RemoteChange::AddModel {
            id: route().provider().into(),
            model: "vendor/other".into(),
        });
        let other =
            HeldHttpsRoute::from_supplied_metadata("fixture", route().base(), "vendor/other")
                .unwrap();
        let missing = HeldHttpsRoute::from_supplied_metadata(
            "fixture",
            route().base(),
            "vendor/not-registered",
        )
        .unwrap();
        assert!(f.registered_review(missing, false).is_err());
        let wrong_origin = HeldHttpsRoute::from_supplied_metadata(
            "fixture",
            "https://alternate.nero-fixture.example.com/v1",
            "vendor/other",
        )
        .unwrap();
        assert!(f.registered_review(wrong_origin, false).is_err());
        let config = std::fs::read(f.home.join("config.yaml")).unwrap();
        let before = f.snapshot();
        let review = f.registered_review(other, true).unwrap();
        let mut expected = Fixture::expected(true);
        expected["model"] = "vendor/other".into();
        assert_eq!(
            Value::Array(review.reviewed_messages().to_vec()),
            expected["messages"]
        );
        let tls=Tls::authenticated(Mode::TextPayload(br#"{"model":"vendor/other","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"fixture"}}]}"#),expected).await;
        let cancel = AtomicBool::new(false);
        tls.assert_zero();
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
        let after = f.snapshot();
        assert!(receipt.matches_snapshot("owned", &after));
        assert_eq!(after.messages.len(), 4);
        for (old, new) in before.messages.iter().zip(after.messages.iter()) {
            assert_eq!(old.id, new.id);
            assert_eq!(old.created_at, new.created_at);
        }
        assert_eq!(after.messages[3].content.as_deref(), Some("fixture"));
        tls.assert_counts(1, 1);
        f.assert_idle();
        // No config/default change; reserved remote entries still invalid.
        assert_eq!(std::fs::read(f.home.join("config.yaml")).unwrap(), config);
        assert_eq!(f.owner.model.as_deref(), Some("local:fixture-model"));
        assert!(!f.owner.llm_providers.contains_key(route().provider()));
        assert!(nero_config::validate_config(&f.owner).is_ok());
    }
    #[tokio::test]
    async fn held_https_registered_actual_bare_partial_foreign_or_old_generation_no_connection() {
        use nero_config::reviewed_https::RemoteChange;
        let mut f = Fixture::registered(false);
        let before = f.snapshot();
        let tls = Tls::authenticated(Mode::Ok, Fixture::expected(false)).await;
        let cancel = AtomicBool::new(false);
        // Even an exact generated bare key without binding is not auth.
        nero_config::private_file::write_private_file(
            &f.home.join(".env"),
            format!("{}={SECRET}\n", route().credential_ref()).as_bytes(),
        )
        .unwrap();
        let review = f.registered_review(route(), false).unwrap();
        assert!(review
            .execute_with_connector(
                &f.home,
                &f.owner,
                "owned",
                &cancel,
                &|| true,
                |route, deadline| {
                    let tls = &tls;
                    async move { Ok(tls.authenticated_pin(&route, deadline)) }
                }
            )
            .await
            .is_err());
        tls.assert_zero();
        assert_eq!(f.snapshot().revision, before.revision);
        f.assert_idle();
        // Explicitly independent fixture repair, NOT credential management
        // silently adopting partial data. Complete pair written through review.
        nero_config::private_file::write_private_file(&f.home.join(".env"), b"OTHER=synthetic\n")
            .unwrap();
        f.bind_registered();
        let mut foreign = Fixture::registered(false);
        let foreign_before = foreign.snapshot();
        for name in ["config.yaml", ".env"] {
            let bytes = std::fs::read(f.home.join(name)).unwrap();
            nero_config::private_file::write_private_file(&foreign.home.join(name), &bytes)
                .unwrap();
        }
        foreign.reload_registered();
        let review = foreign.registered_review(route(), false).unwrap();
        assert!(review
            .execute_with_connector(
                &foreign.home,
                &foreign.owner,
                "owned",
                &cancel,
                &|| true,
                |route, deadline| {
                    let tls = &tls;
                    async move { Ok(tls.authenticated_pin(&route, deadline)) }
                }
            )
            .await
            .is_err());
        tls.assert_zero();
        assert_eq!(foreign.snapshot().revision, foreign_before.revision);
        foreign.assert_idle();
        // Endpoint rotation changes generation, even if original alias/key
        // remain; this exact alternate registered model cannot use old marker.
        let pending = f.registered_review(route(), false).unwrap();
        f.catalog_change(RemoteChange::EditEndpoint {
            id: route().provider().into(),
            base: "https://alternate.nero-fixture.example.com/v1".into(),
        });
        assert!(pending
            .execute_with_connector(
                &f.home,
                &f.owner,
                "owned",
                &cancel,
                &|| true,
                |route, deadline| {
                    let tls = &tls;
                    async move { Ok(tls.authenticated_pin(&route, deadline)) }
                }
            )
            .await
            .is_err());
        let alternate = HeldHttpsRoute::from_supplied_metadata(
            "fixture",
            "https://alternate.nero-fixture.example.com/v1",
            "vendor/model",
        )
        .unwrap();
        let review = f.registered_review(alternate, false).unwrap();
        assert!(review
            .execute_with_connector(
                &f.home,
                &f.owner,
                "owned",
                &cancel,
                &|| true,
                |route, deadline| {
                    let tls = &tls;
                    async move { Ok(tls.authenticated_pin(&route, deadline)) }
                }
            )
            .await
            .is_err());
        tls.assert_zero();
        assert_eq!(f.snapshot().revision, before.revision);
        f.assert_idle();
    }
    #[tokio::test]
    async fn held_https_registered_actual_cancel_and_binding_replacement_no_commit() {
        for mode in [Mode::PartialBody, Mode::GatedReply] {
            let f = Fixture::registered(true);
            let before = f.snapshot();
            let cancel = AtomicBool::new(false);
            let tls = Tls::authenticated(mode, Fixture::expected(false)).await;
            let review = f.registered_review(route(), false).unwrap();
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
            assert_eq!(f.snapshot().revision, before.revision);
            tls.assert_counts(1, 1);
            f.assert_idle();
            if matches!(mode, Mode::PartialBody) {
                tls.wait_closed().await;
            }
        }
    }
    #[test]
    fn held_https_chat_choice_actual_preparation_requires_reviewed_current_mode_no_dispatch() {
        use nero_config::reviewed_https::{
            remote_catalog, review_https_chat_choice, save_https_chat_choice_if,
        };
        let mut f = Fixture::registered(true);
        let before = f.snapshot();
        let prepare = |f: &Fixture| {
            HeldChatReview::prepare_reviewed_mode(
                &f.home,
                &f.owner,
                "owned",
                remote_catalog(&f.home).unwrap(),
                route(),
                QUESTION,
                true,
            )
        };
        // Configured+bound provider alone is not enough for the future mode.
        assert!(prepare(&f).is_err());
        let mode =
            review_https_chat_choice(&f.home, remote_catalog(&f.home).unwrap(), route()).unwrap();
        save_https_chat_choice_if(&f.home, mode, || true).unwrap();
        f.reload_registered();
        let reviewed = prepare(&f).unwrap();
        assert_eq!(
            Value::Array(reviewed.reviewed_messages().to_vec()),
            Fixture::expected(true)["messages"]
        );
        drop(reviewed); // no provider/claim, no actual turn dispatched
        assert_eq!(f.snapshot().revision, before.revision);
        f.assert_idle();
        let path = f.home.join(".env");
        let bytes = std::fs::read(&path).unwrap();
        nero_config::private_file::write_private_file(&path, &bytes).unwrap();
        assert!(prepare(&f).is_err());
        assert_eq!(f.snapshot().revision, before.revision);
        f.assert_idle();
        assert_eq!(f.owner.model.as_deref(), Some("local:fixture-model"));
    }
}

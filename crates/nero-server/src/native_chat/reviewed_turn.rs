//! Held host-only reviewed-turn protocol primitive, NOT an enabled tool mode.
//! No renderer or HTTP route calls this module. It does not request a model,
//! invoke arbitrary tools, append a message, or persist a grant. The only
//! actual utility is an argument-free UTC clock read after its distinct
//! exact owner decision. The result stays in host memory, never forwarded.
//! Future integration must retain the owned turn in an async task, bind a
//! trusted owner decision to this object, and re-check scope before any
//! continuation. The normal text-only transport remains independent.
#![allow(dead_code)] // Deliberately held until an independently reviewed host integration.

use super::*;
use std::sync::atomic::AtomicBool;

const REVIEW_WINDOW: Duration = Duration::from_secs(60);
const MAX_PROPOSAL: usize = 16 * 1024;
const FIXED_TOOL: &str = "native_utc_time";

/// Separate explicit trusted-host turn intent. Not serializable, not cloneable,
/// not obtainable from a model payload or the native text composer ticket.
pub(crate) struct PilotTurn {
    ticket: Ticket,
    claim: Claim,
    cancelled: Arc<AtomicBool>,
}

impl PilotTurn {
    pub(crate) fn begin(
        context: &NativeTextContext,
        session: &str,
        expected: &HttpSessionSnapshot,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Self, ChatFailure> {
        let configured = provider(&context.config).ok_or_else(ChatFailure::unavailable)?;
        // This held protocol understands exactly one nonstream tool proposal.
        if configured.stream || cancelled.load(Ordering::Acquire) {
            return Err(ChatFailure::conflict());
        }
        let ticket = Ticket {
            home: context.home.clone(),
            profile: context.stamp()?,
            identity: expected.identity.clone(),
            revision: expected.revision,
            owner: Arc::downgrade(&context.config),
            session: session.to_owned(),
            expires: Instant::now() + REVIEW_WINDOW,
        };
        drop(verify_snapshot(&ticket)?);
        let claim = Claim::acquire(&ticket)?;
        let turn = Self { ticket, claim, cancelled };
        turn.verify(context, session)?;
        Ok(turn)
    }

    fn verify(&self, context: &NativeTextContext, session: &str) -> Result<(), ChatFailure> {
        let live = || {
            !self.cancelled.load(Ordering::Acquire)
                && Instant::now() < self.ticket.expires
                && self.ticket.home == context.home
                && self.ticket.session == session
                && self.ticket.owner.upgrade().is_some_and(|owner| Arc::ptr_eq(&owner, &context.config))
        };
        if !live() || context.stamp()? != self.ticket.profile {
            return Err(ChatFailure::conflict());
        }
        self.claim.still_owned()?;
        drop(verify_snapshot(&self.ticket)?);
        if !live() {
            return Err(ChatFailure::conflict());
        }
        Ok(())
    }

    /// Receives only a bounded already obtained synthetic/host provider proposal.
    /// No network client is implemented here. Invalid data consumes this turn
    /// and releases the claim on Drop.
    pub(crate) fn prepare_review(
        self,
        context: &NativeTextContext,
        session: &str,
        response: &[u8],
    ) -> Result<PendingPilotReview, ChatFailure> {
        self.verify(context, session)?;
        let call = parse_proposal(response)?;
        self.verify(context, session)?;
        Ok(PendingPilotReview {
            turn: self,
            exact_call: call,
            review_id: uuid::Uuid::new_v4().to_string(),
        })
    }
}

/// Exact provider call retained privately, not an ApprovalGrant.
struct ExactProposal {
    call_id: String,
}

fn only_keys(object: &serde_json::Map<String, Value>, allowed: &[&str]) -> bool {
    object.keys().all(|key| allowed.contains(&key.as_str()))
}

fn parse_proposal(bytes: &[u8]) -> Result<ExactProposal, ChatFailure> {
    let bad = ChatFailure::upstream;
    if bytes.is_empty() || bytes.len() > MAX_PROPOSAL {
        return Err(bad());
    }
    let UniqueJson(value) = serde_json::from_slice(bytes).map_err(|_| bad())?;
    let root = value.as_object().ok_or_else(bad)?;
    // Never accept model-supplied owner flags, decisions, extra calls, or
    // authority fields. Metadata is not returned to the owner or persisted.
    if !only_keys(root, &["id", "object", "created", "model", "choices", "usage", "system_fingerprint"]) {
        return Err(bad());
    }
    let choice = root.get("choices").and_then(Value::as_array)
        .filter(|choices| choices.len() == 1)
        .and_then(|choices| choices[0].as_object()).ok_or_else(bad)?;
    if !only_keys(choice, &["index", "message", "finish_reason", "logprobs"])
        || choice.get("index").and_then(Value::as_u64) != Some(0)
        || choice.get("finish_reason").and_then(Value::as_str) != Some("tool_calls")
        || choice.get("logprobs").is_some_and(|v| !v.is_null())
    {
        return Err(bad());
    }
    let message = choice.get("message").and_then(Value::as_object).ok_or_else(bad)?;
    if !only_keys(message, &["role", "content", "tool_calls"])
        || message.get("role").and_then(Value::as_str) != Some("assistant")
        || message.get("content").is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
    {
        return Err(bad());
    }
    let call = message.get("tool_calls").and_then(Value::as_array)
        .filter(|calls| calls.len() == 1).and_then(|calls| calls[0].as_object()).ok_or_else(bad)?;
    if !only_keys(call, &["id", "type", "function"])
        || call.get("type").and_then(Value::as_str) != Some("function")
    {
        return Err(bad());
    }
    let id = call.get("id").and_then(Value::as_str).filter(|id| {
        !id.is_empty() && id.len() <= 128
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }).ok_or_else(bad)?;
    let function = call.get("function").and_then(Value::as_object).ok_or_else(bad)?;
    if !only_keys(function, &["name", "arguments"])
        || function.get("name").and_then(Value::as_str) != Some(FIXED_TOOL)
    {
        return Err(bad());
    }
    let args = function.get("arguments").and_then(Value::as_str)
        .filter(|args| args.len() <= 64).ok_or_else(bad)?;
    let UniqueJson(args) = serde_json::from_str(args).map_err(|_| bad())?;
    if !args.as_object().is_some_and(|args| args.is_empty()) {
        return Err(bad());
    }
    Ok(ExactProposal { call_id: id.to_owned() })
}

/// Safe presentation only. No raw model text, tool arguments, call IDs,
/// provider secrets, or grant material. Generic plan review alone does
/// not permit the separately typed read-only UTC utility decision.
pub(crate) struct PilotReview {
    pub id: String,
    pub title: &'static str,
    pub scope: &'static str,
    pub execution_authorized: bool,
}

pub(crate) enum PilotDecision { ApprovePlan, Deny }

/// Separate host decision, not a generic plan approval or AgentLoop grant.
pub(crate) enum UtcReadDecision { ApproveUtcRead, Deny }

/// Opaque and one-use; all exits release the owned claim unless the valid
/// reviewed plan takes over the exact same claim. There is no queue or detached
/// task here. Dropping this object cancels it.
pub(crate) struct PendingPilotReview {
    turn: PilotTurn,
    exact_call: ExactProposal,
    review_id: String,
}

impl PendingPilotReview {
    pub(crate) fn preview(
        &self,
        context: &NativeTextContext,
        session: &str,
    ) -> Result<PilotReview, ChatFailure> {
        self.turn.verify(context, session)?;
        Ok(PilotReview {
            id: self.review_id.clone(),
            title: "Current UTC date/time",
            scope: "A separate explicit read approval permits only reading the current UTC clock. No files, network, credentials, persistence, or automatic forwarding.",
            execution_authorized: false,
        })
    }

    /// Consumed by the trusted host only. Wrong IDs, wrong profiles, stale
    /// snapshots, denial and expiry cannot produce a reviewed plan. Even the
    /// valid plan is not an executable grant.
    pub(crate) fn decide(
        self,
        context: &NativeTextContext,
        session: &str,
        review_id: &str,
        decision: PilotDecision,
    ) -> Result<ReviewedPilotPlan, ChatFailure> {
        self.turn.verify(context, session)?;
        if review_id != self.review_id || !matches!(decision, PilotDecision::ApprovePlan) {
            return Err(ChatFailure::conflict());
        }
        self.turn.verify(context, session)?;
        Ok(ReviewedPilotPlan { turn: self.turn, exact_call: self.exact_call })
    }

    /// Consume the exact pending proposal after the trusted owner explicitly
    /// approves this UTC read. An ordinary ApprovePlan decision cannot take
    /// this path and there is no conversion from ReviewedPilotPlan.
    pub(crate) fn approve_utc_read(
        self,
        context: &NativeTextContext,
        session: &str,
        review_id: &str,
        decision: UtcReadDecision,
    ) -> Result<ApprovedUtcRead, ChatFailure> {
        self.turn.verify(context, session)?;
        if review_id != self.review_id || !matches!(decision, UtcReadDecision::ApproveUtcRead) {
            return Err(ChatFailure::conflict());
        }
        self.turn.verify(context, session)?;
        Ok(ApprovedUtcRead { turn: self.turn, exact_call: self.exact_call })
    }
}

/// Not serializable, clonable, executable, or convertible to an AgentLoop
/// grant. Holds the exact owner-reviewed plan and claim for future integration.
pub(crate) struct ReviewedPilotPlan {
    turn: PilotTurn,
    exact_call: ExactProposal,
}
impl ReviewedPilotPlan {
    pub(crate) fn still_reviewed(
        &self,
        context: &NativeTextContext,
        session: &str,
    ) -> Result<(), ChatFailure> {
        self.turn.verify(context, session)
    }
}

/// Unserializable one-use capability for exactly one host clock read. Not a
/// general tool grant; no caller-supplied path, function or arguments.
pub(crate) struct ApprovedUtcRead {
    turn: PilotTurn,
    exact_call: ExactProposal,
}
impl ApprovedUtcRead {
    /// Consumes this typed owner-approved read and returns the actual current
    /// UTC time only after exact profile/session/cancellation/TTL checks
    /// before and after the clock operation. No provider dispatch.
    pub(crate) fn read(
        self,
        context: &NativeTextContext,
        session: &str,
    ) -> Result<UtcReadResult, ChatFailure> {
        self.turn.verify(context, session)?;
        let timestamp = chrono::Utc::now();
        self.turn.verify(context, session)?;
        Ok(UtcReadResult { turn: self.turn, exact_call: self.exact_call, timestamp })
    }
}

/// Host-only clock result. Retains the exact original claim and model call
/// identity, not a tool message or permission to send one. Dropping releases
/// the claim; stale/cancelled/expired results cannot be read.
pub(crate) struct UtcReadResult {
    turn: PilotTurn,
    exact_call: ExactProposal,
    timestamp: chrono::DateTime<chrono::Utc>,
}
impl UtcReadResult {
    pub(crate) fn timestamp_utc(
        &self,
        context: &NativeTextContext,
        session: &str,
    ) -> Result<String, ChatFailure> {
        self.turn.verify(context, session)?;
        Ok(self.timestamp.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
    }
}

// Staged opt-in manager is production-compiled but has no active caller or
// route until its independent review and a separate owner UI integration.
pub(crate) mod manager;

// The network fixture is not linked into any release binary. The held
// primitive above still has no provider request capability.
#[cfg(all(test, unix))]
mod loopback_fixture;
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nero_agent::session_scope::{create_http_session, initialize_http_db, rename_http_session};
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        _home: tempfile::TempDir,
        context: NativeTextContext,
    }
    impl Fixture {
        fn new() -> Self {
            let home = tempfile::Builder::new()
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir().unwrap();
            let path = home.path().canonicalize().unwrap();
            initialize_http_db(&path).unwrap();
            create_http_session(&path, "one", "Fixture", None).unwrap();
            create_http_session(&path, "two", "Other fixture", None).unwrap();
            let mut config = GatewayConfig::default();
            config.model = Some("fixture:local".into());
            config.llm_providers.insert("fixture".into(), nero_config::LlmProviderConfig {
                base_url: Some("http://127.0.0.1:9/v1".into()),
                ..Default::default()
            });
            // No provider connection is opened by this primitive.
            let context = NativeTextContext::from_loaded_server(path, Arc::new(config)).ok().unwrap();
            Self { _home: home, context }
        }
        fn snapshot(&self) -> HttpSessionSnapshot {
            snapshot_http_session(&self.context.home, "one").unwrap()
        }
        fn begin(&self, flag: Arc<AtomicBool>) -> Result<PilotTurn, ChatFailure> {
            PilotTurn::begin(&self.context, "one", &self.snapshot(), flag)
        }
        fn pending(&self) -> PendingPilotReview {
            self.begin(Arc::new(AtomicBool::new(false))).ok().unwrap()
                .prepare_review(&self.context, "one", &proposal()).ok().unwrap()
        }
        fn claims(&self) -> i64 {
            let conn = rusqlite::Connection::open(self.context.home.join("sessions.db")).unwrap();
            conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims", [], |r| r.get(0)).unwrap()
        }
    }
    fn proposal() -> Vec<u8> {
        serde_json::to_vec(&json!({"choices":[{
            "index":0,"finish_reason":"tool_calls","message":{
                "role":"assistant","content":null,"tool_calls":[{
                    "id":"fixture-private-call","type":"function","function":{
                        "name":FIXED_TOOL,"arguments":"{}"
                    }
                }]
            }
        }]})).unwrap()
    }
    #[test]
    fn reviewed_plan_holds_exact_claim_without_execution_or_history_write() {
        let f = Fixture::new();
        let before = f.snapshot();
        let pending = f.pending();
        assert_eq!(f.claims(), 1);
        assert!(f.begin(Arc::new(AtomicBool::new(false))).is_err());
        assert!(matches!(rename_http_session(&f.context.home, "one", "Blocked"), Err(ScopeError::Conflict)));
        let review = pending.preview(&f.context, "one").ok().unwrap();
        assert!(!review.execution_authorized);
        assert!(!review.title.contains("fixture-private-call"));
        assert!(!review.scope.contains("fixture-private-call"));
        assert_ne!(review.id, "fixture-private-call");
        let plan = pending.decide(&f.context, "one", &review.id, PilotDecision::ApprovePlan).ok().unwrap();
        assert_eq!(plan.exact_call.call_id, "fixture-private-call");
        assert!(plan.still_reviewed(&f.context, "one").is_ok());
        assert!(plan.still_reviewed(&f.context, "two").is_err());
        assert!(f.begin(Arc::new(AtomicBool::new(false))).is_err());
        assert_eq!(f.snapshot().revision, before.revision);
        assert!(f.snapshot().messages.is_empty());
        drop(plan);
        assert_eq!(f.claims(), 0);
        let fresh = f.pending();
        let fresh_review = fresh.preview(&f.context, "one").ok().unwrap();
        assert_ne!(fresh_review.id, review.id);
        assert!(fresh.decide(&f.context, "one", &review.id, PilotDecision::ApprovePlan).is_err());
        assert_eq!(f.claims(), 0);
        assert_eq!(f.snapshot().revision, before.revision);
    }

    #[test]
    fn explicit_utc_read_returns_real_clock_once_and_keeps_history_unchanged() {
        let f = Fixture::new();
        let before = f.snapshot();
        let cancelled = Arc::new(AtomicBool::new(false));
        let pending = f.begin(cancelled.clone()).ok().unwrap()
            .prepare_review(&f.context, "one", &proposal()).ok().unwrap();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        assert_eq!(review.title, "Current UTC date/time");
        assert!(!review.execution_authorized);
        let approved = pending.approve_utc_read(
            &f.context, "one", &review.id, UtcReadDecision::ApproveUtcRead
        ).ok().unwrap();
        assert_eq!(f.claims(), 1);
        let lower = chrono::Utc::now();
        let reading = approved.read(&f.context, "one").ok().unwrap();
        let upper = chrono::Utc::now();
        assert!(reading.timestamp >= lower && reading.timestamp <= upper);
        let rendered = reading.timestamp_utc(&f.context, "one").ok().unwrap();
        let parsed = chrono::DateTime::parse_from_rfc3339(&rendered).unwrap().with_timezone(&chrono::Utc);
        assert!(parsed >= lower && parsed <= upper);
        assert!(rendered.ends_with('Z'));
        assert_eq!(reading.exact_call.call_id, "fixture-private-call");
        assert!(reading.timestamp_utc(&f.context, "two").is_err());
        assert!(f.begin(Arc::new(AtomicBool::new(false))).is_err());
        assert_eq!(f.snapshot().revision, before.revision);
        assert!(f.snapshot().messages.is_empty());
        cancelled.store(true, Ordering::Release);
        assert!(reading.timestamp_utc(&f.context, "one").is_err());
        drop(reading);
        assert_eq!(f.claims(), 0);
        let fresh = f.pending();
        assert!(fresh.approve_utc_read(&f.context, "one", &review.id, UtcReadDecision::ApproveUtcRead).is_err());
        assert_eq!(f.claims(), 0);
        assert_eq!(f.snapshot().revision, before.revision);
        assert!(f.snapshot().messages.is_empty());
    }

    #[test]
    fn utc_read_requires_distinct_exact_decision_and_current_scope_until_consumed() {
        let f = Fixture::new();
        let other = Fixture::new();
        let before = f.snapshot();
        // Generic plan review still produces only an unexecutable plan type.
        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        let plan = pending.decide(&f.context, "one", &review.id, PilotDecision::ApprovePlan).ok().unwrap();
        assert!(plan.still_reviewed(&f.context, "one").is_ok());
        drop(plan);
        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        assert!(pending.approve_utc_read(&f.context, "one", &review.id, UtcReadDecision::Deny).is_err());
        assert_eq!(f.claims(), 0);

        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        assert!(pending.approve_utc_read(&other.context, "one", &review.id, UtcReadDecision::ApproveUtcRead).is_err());
        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        let approved = pending.approve_utc_read(&f.context, "one", &review.id, UtcReadDecision::ApproveUtcRead).ok().unwrap();
        assert!(approved.read(&f.context, "two").is_err());
        assert_eq!(f.claims(), 0);

        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        let mut approved = pending.approve_utc_read(&f.context, "one", &review.id, UtcReadDecision::ApproveUtcRead).ok().unwrap();
        approved.turn.ticket.expires = Instant::now() - Duration::from_millis(1);
        assert!(approved.read(&f.context, "one").is_err());
        assert_eq!(f.claims(), 0);

        let cancelled = Arc::new(AtomicBool::new(false));
        let pending = f.begin(cancelled.clone()).ok().unwrap()
            .prepare_review(&f.context, "one", &proposal()).ok().unwrap();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        let approved = pending.approve_utc_read(&f.context, "one", &review.id, UtcReadDecision::ApproveUtcRead).ok().unwrap();
        cancelled.store(true, Ordering::Release);
        assert!(approved.read(&f.context, "one").is_err());
        assert_eq!(f.claims(), 0);
        assert_eq!(f.snapshot().revision, before.revision);

        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        let approved = pending.approve_utc_read(&f.context, "one", &review.id, UtcReadDecision::ApproveUtcRead).ok().unwrap();
        let conn = rusqlite::Connection::open(f.context.home.join("sessions.db")).unwrap();
        conn.execute("UPDATE sessions SET title='External UTC fixture revision' WHERE id='one'", []).unwrap();
        drop(conn);
        assert!(approved.read(&f.context, "one").is_err());
        assert_eq!(f.claims(), 0);

        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        let approved = pending.approve_utc_read(&f.context, "one", &review.id, UtcReadDecision::ApproveUtcRead).ok().unwrap();
        nero_config::private_file::write_private_file(&f.context.home.join("config.yaml"), b"synthetic changed profile").unwrap();
        assert!(approved.read(&f.context, "one").is_err());
        assert_eq!(f.claims(), 0);
        assert!(f.snapshot().messages.is_empty());
    }

    #[test]
    fn invalid_proposals_never_admit_review_or_retain_claim() {
        let f = Fixture::new();
        let before = f.snapshot();
        let base: Value = serde_json::from_slice(&proposal()).unwrap();
        let mut cases = Vec::new();
        for (path, value) in [
            ("/choices/0/message/tool_calls/0/function/name", json!("terminal")),
            ("/choices/0/message/tool_calls/0/function/arguments", json!("{\"approved\":true}")),
            ("/choices/0/message/tool_calls/0/function/arguments", json!("[]")),
            ("/choices/0/message/tool_calls/0/id", json!("unsafe\ncall")),
            ("/choices/0/message/content", json!("model secret fixture")),
            ("/choices/0/message/role", json!("user")),
            ("/choices/0/finish_reason", json!("stop")),
            ("/choices/0/index", json!(1)),
        ] {
            let mut candidate = base.clone();
            *candidate.pointer_mut(path).unwrap() = value;
            cases.push(serde_json::to_vec(&candidate).unwrap());
        }
        let mut forged = base.clone();
        forged["approved"] = json!(true);
        cases.push(serde_json::to_vec(&forged).unwrap());
        let mut forged = base.clone();
        forged["choices"][0]["message"]["tool_calls"][0]["approved"] = json!(true);
        cases.push(serde_json::to_vec(&forged).unwrap());
        let mut extra = base.clone();
        let call = extra["choices"][0]["message"]["tool_calls"][0].clone();
        extra["choices"][0]["message"]["tool_calls"].as_array_mut().unwrap().push(call);
        cases.push(serde_json::to_vec(&extra).unwrap());
        cases.push(vec![b'x'; MAX_PROPOSAL+1]);
        cases.push(br#"{"choices":[],"choices":[]}"#.to_vec());
        for case in cases {
            let turn = f.begin(Arc::new(AtomicBool::new(false))).ok().unwrap();
            assert!(turn.prepare_review(&f.context, "one", &case).is_err());
            assert_eq!(f.claims(), 0);
            assert_eq!(f.snapshot().revision, before.revision);
        }
    }

    #[test]
    fn wrong_scope_deny_expiry_and_cancel_drop_never_return_reviewed_plan() {
        let f = Fixture::new();
        let other = Fixture::new();
        let before = f.snapshot();

        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        assert!(pending.preview(&other.context, "one").is_err());
        assert!(pending.decide(&other.context, "one", &review.id, PilotDecision::ApprovePlan).is_err());
        assert_eq!(f.claims(), 0);

        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        assert!(pending.decide(&f.context, "two", &review.id, PilotDecision::ApprovePlan).is_err());
        assert_eq!(f.claims(), 0);

        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        let different_context = NativeTextContext::from_loaded_server(f.context.home.clone(), Arc::new((*f.context.config).clone())).ok().unwrap();
        assert!(pending.decide(&different_context, "one", &review.id, PilotDecision::ApprovePlan).is_err());
        assert_eq!(f.claims(), 0);

        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        assert!(pending.decide(&f.context, "one", &review.id, PilotDecision::Deny).is_err());
        assert_eq!(f.claims(), 0);

        let mut pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        pending.turn.ticket.expires = Instant::now() - Duration::from_millis(1);
        assert!(pending.decide(&f.context, "one", &review.id, PilotDecision::ApprovePlan).is_err());
        assert_eq!(f.claims(), 0);

        let cancelled = Arc::new(AtomicBool::new(false));
        let pending = f.begin(cancelled.clone()).ok().unwrap()
            .prepare_review(&f.context, "one", &proposal()).ok().unwrap();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        cancelled.store(true, Ordering::Release);
        assert!(pending.decide(&f.context, "one", &review.id, PilotDecision::ApprovePlan).is_err());
        assert_eq!(f.claims(), 0);
        assert!(f.begin(cancelled).is_err());

        let pending = f.pending();
        drop(pending);
        assert_eq!(f.claims(), 0);
        assert_eq!(f.snapshot().revision, before.revision);
        assert!(f.snapshot().messages.is_empty());
    }

    #[test]
    fn stale_snapshot_profile_and_cancellation_recheck_even_after_plan_review() {
        let f = Fixture::new();
        let expected = f.snapshot();
        rename_http_session(&f.context.home, "one", "Changed before begin").unwrap();
        assert!(PilotTurn::begin(&f.context, "one", &expected, Arc::new(AtomicBool::new(false))).is_err());
        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        // Deliberately simulate an out-of-band fixture-only writer. Ordinary
        // owner rename remains blocked by the claim.
        let conn = rusqlite::Connection::open(f.context.home.join("sessions.db")).unwrap();
        conn.execute("UPDATE sessions SET title='External fixture revision' WHERE id='one'", []).unwrap();
        drop(conn);
        assert!(pending.decide(&f.context, "one", &review.id, PilotDecision::ApprovePlan).is_err());
        assert_eq!(f.claims(), 0);

        let cancelled = Arc::new(AtomicBool::new(false));
        let pending = f.begin(cancelled.clone()).ok().unwrap()
            .prepare_review(&f.context, "one", &proposal()).ok().unwrap();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        let plan = pending.decide(&f.context, "one", &review.id, PilotDecision::ApprovePlan).ok().unwrap();
        cancelled.store(true, Ordering::Release);
        assert!(plan.still_reviewed(&f.context, "one").is_err());
        drop(plan);
        assert_eq!(f.claims(), 0);

        let pending = f.pending();
        let review = pending.preview(&f.context, "one").ok().unwrap();
        nero_config::private_file::write_private_file(&f.context.home.join("config.yaml"), b"synthetic profile change").unwrap();
        assert!(pending.decide(&f.context, "one", &review.id, PilotDecision::ApprovePlan).is_err());
        assert_eq!(f.claims(), 0);
        assert!(f.snapshot().messages.is_empty());
    }
}

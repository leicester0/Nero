//! Held owner-only metadata Set/Clear controller. No route, paint action,
//! default Send change, prompt attachment, or provider dispatch. The parent
//! controller's application admission lock must surround these synchronous
//! operations; no observer, transaction or inbox guard crosses an await.
use super::*;
use nero_agent::session_scope::{
    context_preference::{preference_status, PreferenceReview, PreferenceStatus},
    snapshot_http_session, HttpSessionSnapshot, SessionDbIdentity,
};

pub const CONTEXT_PREFERENCE_DISCLOSURE: &str = "This remembers the selected project and skill for this conversation only. It does not read their contents, contact a model or grant any tools. A future supported Send must still ask separately for exact context scope and each literal read. Existing Send behaviour is unchanged by this held metadata setting.";

#[derive(Clone, PartialEq, Eq)]
pub enum ContextPreferenceChange {
    Set {
        project: String,
        skill: String,
        destination: String,
    },
    Clear,
}
#[derive(Clone, PartialEq, Eq)]
pub struct ContextPreferenceReviewView {
    pub id: String,
    pub session: String,
    pub change: ContextPreferenceChange,
    pub disclosure: &'static str,
}
pub(super) struct PendingContextPreference {
    id: String,
    session: String,
    identity: SessionDbIdentity,
    revision: [u8; 32],
    host_destination: String,
    expires: Instant,
    review: PreferenceReview,
    clear: bool,
}
impl ReviewedAgentUi {
    /// Drop the idle observer on navigation/expiry, or if any other native
    /// composer/intent/worker is established. Never cancels a valid prior
    /// worker or changes main-composer behavior.
    pub(super) fn prune_context_preference(&mut self, selected: Option<&str>) {
        if self.pending_context_preference.as_ref().is_some_and(|p| {
            p.expires <= Instant::now()
                || selected.is_some_and(|s| s != p.session)
                || self.default_session.is_some()
                || self.default_context_entry.is_some()
                || self.default_context_ready.is_some()
                || self.ready.is_some()
                || self.active.is_some()
                || self.retained_write_receipt_pending()
                || self.destination().as_deref() != Some(p.host_destination.as_str())
        }) {
            self.pending_context_preference = None;
        }
    }
    fn context_preference_idle(&mut self) -> bool {
        // An app-owned inbox is required for this future metadata control;
        // a legacy programmatic host lacking it cannot assert no write receipt.
        self.skill_inbox.is_some()
            && !self.busy()
            && !self.retained_write_receipt_pending()
            && self.default_context_profile_current()
    }
    fn context_preference_selected_ready(
        &mut self,
        session: &str,
        id: &str,
        snapshot: &HttpSessionSnapshot,
    ) -> bool {
        self.context_preference_idle()
            && self.active.is_none()
            && self.default_context_ready_current(session, id)
            && self.host.ready_intent_current(session, id, snapshot)
    }
    /// Held status read is tied to the current Details-entry or context-only
    /// Ready token and selected actual snapshot. No roster discovery, body,
    /// provider, grant or preference mutation. Stale is distinct from absent.
    pub fn held_context_preference_status(
        &mut self,
        session: &str,
        id: &str,
        snapshot: &HttpSessionSnapshot,
    ) -> Option<PreferenceStatus> {
        if !self.context_preference_idle() {
            return None;
        }
        let entry = self.default_context_entry_current(session, id, snapshot);
        if !entry && !self.context_preference_selected_ready(session, id, snapshot) {
            return None;
        }
        let result = self
            .with_skill_idle(|_| preference_status(&self.home, session))?
            .ok()?;
        let current = if entry {
            self.default_context_entry_current(session, id, snapshot)
        } else {
            self.context_preference_selected_ready(session, id, snapshot)
        };
        current.then_some(result)
    }
    /// Owner deliberately selects a registered project, and uses the exact
    /// *already selected* candidate from the current explicit local roster.
    /// The provided token must be the context-only Ready, never a Saved
    /// receipt, ordinary Send ticket or legacy generic Ready.
    pub fn held_prepare_context_preference_set(
        &mut self,
        session: &str,
        id: &str,
        snapshot: &HttpSessionSnapshot,
        project: &str,
    ) -> Option<ContextPreferenceReviewView> {
        if self.pending_context_preference.is_some()
            || !self.context_preference_selected_ready(session, id, snapshot)
        {
            return None;
        }
        let chosen = self
            .local_skill_projection(session, id, Some(snapshot))?
            .selected?;
        if !self.selected_local_skill_current(session, id, &chosen) {
            return None;
        }
        let host_destination = self.destination()?;
        let roster = self.local_skills.as_ref()?;
        let review = self
            .with_skill_idle(|_| {
                PreferenceReview::prepare_set(
                    &self.home,
                    session,
                    snapshot,
                    project,
                    &chosen,
                    &roster.roster,
                )
            })?
            .ok()?;
        if !self.context_preference_selected_ready(session, id, snapshot)
            || !self.selected_local_skill_current(session, id, &chosen)
            || !review.still_current()
            || self.destination().as_deref() != Some(host_destination.as_str())
        {
            return None;
        }
        // Consume the exact metadata-selection Ready and revoke its existing
        // intent and tickets. No inherited Agent authority survives here.
        self.leave_view();
        self.install_context_preference_review(session, snapshot, host_destination, review, false)
    }
    /// Clear uses a distinct deliberate Details entry. Missing/stale
    /// remembered project/skill does not require reopening those files.
    /// A fresh valid host route remains required; profile/DB replacement
    /// or unavailable/foreign schema never becomes a clear operation.
    pub fn held_prepare_context_preference_clear(
        &mut self,
        session: &str,
        id: &str,
        snapshot: &HttpSessionSnapshot,
    ) -> Option<ContextPreferenceReviewView> {
        if self.pending_context_preference.is_some()
            || !self.context_preference_idle()
            || !self.default_context_entry_current(session, id, snapshot)
        {
            return None;
        }
        let host_destination = self.destination()?;
        if !matches!(
            self.held_context_preference_status(session, id, snapshot)?,
            PreferenceStatus::Current { .. } | PreferenceStatus::Stale
        ) {
            return None;
        }
        let review = self
            .with_skill_idle(|_| PreferenceReview::prepare_clear(&self.home, session, snapshot))?
            .ok()?;
        if !self.default_context_entry_current(session, id, snapshot)
            || !review.still_current()
            || self.destination().as_deref() != Some(host_destination.as_str())
        {
            return None;
        }
        // A Saved terminal mode may coexist with a Details entry; its
        // worker was already joined and receipts drained by idle check.
        self.leave_view();
        self.active = None;
        self.install_context_preference_review(session, snapshot, host_destination, review, true)
    }
    fn install_context_preference_review(
        &mut self,
        session: &str,
        snapshot: &HttpSessionSnapshot,
        host_destination: String,
        review: PreferenceReview,
        clear: bool,
    ) -> Option<ContextPreferenceReviewView> {
        if self.active.is_some()
            || self.ready.is_some()
            || self.retained_write_receipt_pending()
            || !self.default_context_profile_current()
            || !review.still_current()
        {
            return None;
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.pending_context_preference = Some(PendingContextPreference {
            id: id.clone(),
            session: session.into(),
            identity: snapshot.identity.clone(),
            revision: snapshot.revision,
            host_destination,
            expires: Instant::now() + Duration::from_secs(60),
            review,
            clear,
        });
        self.held_context_preference_review(session, &id, snapshot)
    }
    fn context_preference_pending_current(
        &mut self,
        session: &str,
        id: &str,
        snapshot: &HttpSessionSnapshot,
    ) -> bool {
        // Wrong tokens cannot consume the real review. Whole-view navigation
        // separately calls prune/leave_view and drops the pending observer.
        if !self
            .pending_context_preference
            .as_ref()
            .is_some_and(|p| p.session == session && p.id == id)
        {
            return false;
        }
        if !self.context_preference_idle() {
            self.pending_context_preference = None;
            return false;
        }
        let current = self.pending_context_preference.as_ref().is_some_and(|p| {
            p.identity == snapshot.identity
                && p.revision == snapshot.revision
                && p.expires > Instant::now()
                && self.default_context_entry.is_none()
                && self.default_context_ready.is_none()
                && self.default_session.is_none()
                && self.ready.is_none()
                && self.active.is_none()
                && self.destination().as_deref() == Some(p.host_destination.as_str())
                && snapshot_http_session(&self.home, session)
                    .is_ok_and(|s| s.identity == p.identity && s.revision == p.revision)
                && p.review.still_current()
        });
        if !current {
            self.pending_context_preference = None;
        }
        current
    }
    /// Literal current review only. No cloned DB observer or raw digest,
    /// registry path, body or tokenized grant in the returned projection.
    pub fn held_context_preference_review(
        &mut self,
        session: &str,
        id: &str,
        snapshot: &HttpSessionSnapshot,
    ) -> Option<ContextPreferenceReviewView> {
        if !self.context_preference_pending_current(session, id, snapshot) {
            return None;
        }
        let p = self.pending_context_preference.as_ref()?;
        let change = if p.clear {
            ContextPreferenceChange::Clear
        } else {
            let Some((project, skill, destination)) = p.review.proposed() else {
                self.pending_context_preference = None;
                return None;
            };
            ContextPreferenceChange::Set {
                project: project.into(),
                skill: skill.into(),
                destination: destination.into(),
            }
        };
        let result = ContextPreferenceReviewView {
            id: id.into(),
            session: session.into(),
            change,
            disclosure: CONTEXT_PREFERENCE_DISCLOSURE,
        };
        self.context_preference_pending_current(session, id, snapshot)
            .then_some(result)
    }
    /// Exact one-use owner decision, with existing idle admission/inbox and
    /// storage claim/CAS revalidation under the same synchronous controller
    /// lock. No fallback, automatic retry or current Agent turn.
    pub fn held_decide_context_preference(
        &mut self,
        session: &str,
        id: &str,
        snapshot: &HttpSessionSnapshot,
        decision: ReviewDecision,
    ) -> bool {
        if !self.context_preference_pending_current(session, id, snapshot) {
            return false;
        }
        let Some(p) = self.pending_context_preference.take() else {
            return false;
        };
        if decision == ReviewDecision::Deny {
            return true;
        }
        if self.destination().as_deref() != Some(p.host_destination.as_str()) {
            return false;
        }
        matches!(
            self.with_skill_idle(|host| {
                if host.destination().as_deref() != Some(p.host_destination.as_str()) {
                    return false;
                }
                let PendingContextPreference {
                    review,
                    host_destination,
                    ..
                } = p;
                review
                    .approve_if(|| host.destination().as_deref() == Some(host_destination.as_str()))
                    .is_ok()
            }),
            Some(true)
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nero_agent::session_scope::{
        create_http_session, initialize_http_db, open_existing_http_db,
    };
    use nero_config::{
        config::ConversationChoice,
        local_model_setup::{review_conversation_default, save},
        project_registry::ProjectStore,
    };
    use std::{fs, net::TcpListener, os::unix::fs::PermissionsExt};
    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        doc: PathBuf,
        model: TcpListener,
    }
    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let home = root.join("profile");
            let project = root.join("project");
            nero_config::private_file::ensure_private_directory(&home).unwrap();
            fs::create_dir(&project).unwrap();
            fs::set_permissions(&project, fs::Permissions::from_mode(0o700)).unwrap();
            let doc = home.join("skills/review/advisory/SKILL.md");
            for path in [
                home.join("skills"),
                home.join("skills/review"),
                doc.parent().unwrap().to_owned(),
            ] {
                fs::create_dir(&path).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            // A metadata candidate only, provably not valid prompt text.
            nero_config::private_file::write_private_file(&doc, b"invalid portable body \xff")
                .unwrap();
            let model = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            model.set_nonblocking(true).unwrap();
            let raw=serde_json::to_vec(&serde_json::json!({"model":"local:fixture","native_reviewed_agent":true,
                "llm_providers":{"local":{"base_url":format!("http://127.0.0.1:{}/v1",model.local_addr().unwrap().port())}}})).unwrap();
            nero_config::private_file::write_private_file(&home.join("config.yaml"), &raw).unwrap();
            initialize_http_db(&home).unwrap();
            create_http_session(&home, "owned", "Owned", None).unwrap();
            create_http_session(&home, "other", "Other", None).unwrap();
            save(
                &home,
                review_conversation_default(&home, ConversationChoice::AgentDefault).unwrap(),
            )
            .unwrap();
            let store = ProjectStore::open(&home).unwrap();
            store
                .register_reviewed(store.review("project-k", "Project K", &project).unwrap())
                .unwrap();
            Self {
                _dir: dir,
                home,
                doc,
                model,
            }
        }
        fn ui(&self) -> ReviewedAgentUi {
            ReviewedAgentUi::open_with_skill_receipts(
                self.home.clone(),
                SkillCreateReceiptInbox::default(),
            )
            .unwrap()
        }
        fn snapshot(&self) -> HttpSessionSnapshot {
            snapshot_http_session(&self.home, "owned").unwrap()
        }
        fn entry(&self, ui: &mut ReviewedAgentUi) -> String {
            ui.default_context_entry("owned", &self.snapshot()).unwrap()
        }
        fn ready(&self, ui: &mut ReviewedAgentUi) -> String {
            let snap = self.snapshot();
            let entry = self.entry(ui);
            assert!(ui.open_default_context_entry("owned", &entry, &snap));
            let Some(AgentView::Ready { id, .. }) = ui.view("owned") else {
                panic!("explicit context Ready expected")
            };
            assert!(ui.find_local_skills("owned", &id));
            assert!(ui.select_local_skill("owned", &id, "review/advisory"));
            id
        }
        fn set(&self, ui: &mut ReviewedAgentUi) -> ContextPreferenceReviewView {
            let id = self.ready(ui);
            ui.held_prepare_context_preference_set("owned", &id, &self.snapshot(), "project-k")
                .unwrap()
        }
        fn no_provider(&self) {
            assert_eq!(
                self.model.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }
    #[test]
    fn held_context_preference_controller_set_clear_reload_deny_expiry_and_exact_tokens() {
        let f = Fixture::new();
        let mut ui = f.ui();
        let snap = f.snapshot();
        let entry = f.entry(&mut ui);
        assert!(matches!(
            ui.held_context_preference_status("owned", &entry, &snap),
            Some(PreferenceStatus::Absent)
        ));
        // A default Details entry token is not a selected roster/Ready.
        assert!(ui
            .held_prepare_context_preference_set("owned", &entry, &snap, "project-k")
            .is_none());
        let review = f.set(&mut ui);
        assert!(
            matches!(&review.change,ContextPreferenceChange::Set{project,skill,destination} if project=="project-k"&&skill=="review/advisory"&&destination.contains("local:fixture"))
        );
        assert!(ui.view("owned").is_none());
        assert!(ui
            .held_context_preference_review("owned", "wrong", &snap)
            .is_none());
        assert!(ui
            .held_context_preference_review("owned", &review.id, &snap)
            .is_some());
        assert!(ui.held_decide_context_preference(
            "owned",
            &review.id,
            &snap,
            ReviewDecision::Deny
        ));
        assert!(!ui.held_decide_context_preference(
            "owned",
            &review.id,
            &snap,
            ReviewDecision::Approve
        ));
        assert!(matches!(
            preference_status(&f.home, "owned").unwrap(),
            PreferenceStatus::Absent
        ));
        let pending = f.set(&mut ui);
        ui.pending_context_preference.as_mut().unwrap().expires = Instant::now();
        assert!(ui
            .held_context_preference_review("owned", &pending.id, &snap)
            .is_none());
        assert!(ui.pending_context_preference.is_none());
        let pending = f.set(&mut ui);
        ui.view("other");
        assert!(ui.pending_context_preference.is_none());
        assert!(!ui.held_decide_context_preference(
            "owned",
            &pending.id,
            &snap,
            ReviewDecision::Approve
        ));
        let pending = f.set(&mut ui);
        assert!(ui.held_decide_context_preference(
            "owned",
            &pending.id,
            &snap,
            ReviewDecision::Approve
        ));
        assert!(!ui.held_decide_context_preference(
            "owned",
            &pending.id,
            &snap,
            ReviewDecision::Approve
        ));
        drop(ui);
        let mut fresh = f.ui();
        let entry = f.entry(&mut fresh);
        assert!(
            matches!(fresh.held_context_preference_status("owned",&entry,&snap),Some(PreferenceStatus::Current{project,skill}) if project=="project-k"&&skill=="review/advisory")
        );
        // Changed skill identity makes remembered selection stale, but
        // separate explicit Clear remains available without opening body.
        let replaced = f.doc.with_file_name("replacement");
        fs::copy(&f.doc, &replaced).unwrap();
        fs::rename(replaced, &f.doc).unwrap();
        assert!(matches!(
            fresh.held_context_preference_status("owned", &entry, &snap),
            Some(PreferenceStatus::Stale)
        ));
        let clear = fresh
            .held_prepare_context_preference_clear("owned", &entry, &snap)
            .unwrap();
        assert!(matches!(clear.change, ContextPreferenceChange::Clear));
        assert!(fresh.held_decide_context_preference(
            "owned",
            &clear.id,
            &snap,
            ReviewDecision::Approve
        ));
        assert!(!fresh.held_decide_context_preference(
            "owned",
            &clear.id,
            &snap,
            ReviewDecision::Approve
        ));
        assert!(matches!(
            preference_status(&f.home, "owned").unwrap(),
            PreferenceStatus::Absent
        ));
        assert!(f.snapshot().messages.is_empty());
        f.no_provider();
    }
    #[test]
    fn held_context_preference_controller_exact_clone_claim_and_config_replacement_refused() {
        let f = Fixture::new();
        let foreign = Fixture::new();
        let mut ui = f.ui();
        let snap = f.snapshot();
        let review = f.set(&mut ui);
        // Wrong selected profile snapshot never yields a valid decision.
        assert!(!ui.held_decide_context_preference(
            "owned",
            &review.id,
            &foreign.snapshot(),
            ReviewDecision::Approve
        ));
        assert!(matches!(
            preference_status(&f.home, "owned").unwrap(),
            PreferenceStatus::Absent
        ));
        let review = f.set(&mut ui);
        let (conn, _) = open_existing_http_db(&f.home, true).unwrap();
        conn.execute("INSERT OR REPLACE INTO sessions(rowid,id,model,platform,created_at,updated_at,title,message_count,system_prompt)
            SELECT rowid,id,model,platform,created_at,updated_at,title,message_count,system_prompt FROM sessions WHERE id='owned'",[]).unwrap();
        assert_eq!(snap.revision, f.snapshot().revision);
        assert!(!ui.held_decide_context_preference(
            "owned",
            &review.id,
            &snap,
            ReviewDecision::Approve
        ));
        let review = f.set(&mut ui);
        conn.execute_batch("CREATE TABLE nero_native_turn_claims(session_id TEXT PRIMARY KEY, claim_id TEXT NOT NULL, expires_at INTEGER NOT NULL);
            INSERT INTO nero_native_turn_claims VALUES('owned','synthetic-active-claim',9223372036854775807)").unwrap();
        assert!(!ui.held_decide_context_preference(
            "owned",
            &review.id,
            &snap,
            ReviewDecision::Approve
        ));
        conn.execute(
            "DELETE FROM nero_native_turn_claims WHERE session_id='owned'",
            [],
        )
        .unwrap();
        drop(conn);
        let review = f.set(&mut ui);
        let config = f.home.join("config.yaml");
        let same = f.home.join("replacement");
        fs::copy(&config, &same).unwrap();
        fs::rename(same, config).unwrap();
        assert!(ui
            .held_context_preference_review("owned", &review.id, &snap)
            .is_none());
        assert!(!ui.held_decide_context_preference(
            "owned",
            &review.id,
            &snap,
            ReviewDecision::Approve
        ));
        assert!(matches!(
            preference_status(&f.home, "owned").unwrap(),
            PreferenceStatus::Absent
        ));
        drop(ui);
        let mut fresh = f.ui();
        let review = f.set(&mut fresh);
        drop(fresh); // controller retirement drops observer without commit
        assert!(matches!(
            preference_status(&f.home, "owned").unwrap(),
            PreferenceStatus::Absent
        ));
        let mut fresh = f.ui();
        assert!(!fresh.held_decide_context_preference(
            "owned",
            &review.id,
            &f.snapshot(),
            ReviewDecision::Approve
        ));
        f.no_provider();
        foreign.no_provider();
    }
    #[test]
    fn held_context_preference_controller_existing_inbox_reservation_blocks_review() {
        let f = Fixture::new();
        let inbox = SkillCreateReceiptInbox::default();
        let mut ui =
            ReviewedAgentUi::open_with_skill_receipts(f.home.clone(), inbox.clone()).unwrap();
        let review = f.set(&mut ui);
        assert!(inbox.reserve("synthetic-pending", SkillMutationKind::Create));
        assert!(!ui.held_decide_context_preference(
            "owned",
            &review.id,
            &f.snapshot(),
            ReviewDecision::Approve
        ));
        assert!(ui.pending_context_preference.is_none());
        inbox.release_before_start("synthetic-pending", SkillMutationKind::Create);
        assert!(matches!(
            preference_status(&f.home, "owned").unwrap(),
            PreferenceStatus::Absent
        ));
        f.no_provider();
    }
}

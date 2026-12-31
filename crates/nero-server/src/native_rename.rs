//! Shared one-use, host-owned native title review. Only the selected owned
//! HTTP conversation's title may change. No message, provider or tool action.
use nero_agent::session_scope::{
    rename_http_session_cas, snapshot_http_session, valid_http_session_id, HttpSessionSnapshot,
    ScopeError, SessionDbIdentity,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const MAX_TITLE_CHARS: usize = 100;
const REVIEW_TTL: Duration = Duration::from_secs(120);
pub fn valid_title(title: &str) -> bool {
    !title.trim().is_empty()
        && title.len() <= 400
        && title.chars().count() <= MAX_TITLE_CHARS
        && !title.chars().any(char::is_control)
}
/// Opaque selected-profile/session snapshot, one-use and never serialized.
pub struct RenameReview {
    home: PathBuf,
    session: String,
    identity: SessionDbIdentity,
    revision: [u8; 32],
    old_title: String,
    expires: Instant,
}
impl RenameReview {
    pub fn prepare(home: &Path, session: &str) -> Result<Self, ScopeError> {
        let snapshot = snapshot_http_session(home, session)?;
        Self::from_snapshot(home, session, &snapshot)
    }
    pub(crate) fn from_snapshot(
        home: &Path,
        session: &str,
        snapshot: &HttpSessionSnapshot,
    ) -> Result<Self, ScopeError> {
        if !valid_http_session_id(session) {
            return Err(ScopeError::Invalid);
        }
        Ok(Self {
            home: home.into(),
            session: session.into(),
            identity: snapshot.identity.clone(),
            revision: snapshot.revision,
            old_title: snapshot
                .title
                .as_deref()
                .unwrap_or("New chat")
                .chars()
                .take(200)
                .collect(),
            expires: Instant::now() + REVIEW_TTL,
        })
    }
    pub fn current_title(&self) -> &str {
        &self.old_title
    }
    pub fn initial_title(&self) -> String {
        if valid_title(&self.old_title) {
            self.old_title.clone()
        } else {
            String::new()
        }
    }
    pub fn expires(&self) -> Instant {
        self.expires
    }
    pub fn confirm(
        self,
        home: &Path,
        session: &str,
        title: &str,
    ) -> Result<HttpSessionSnapshot, ScopeError> {
        if self.home != home || self.session != session || self.expires <= Instant::now() {
            return Err(ScopeError::Conflict);
        }
        if !valid_title(title) {
            return Err(ScopeError::Invalid);
        }
        rename_http_session_cas(home, session, &self.identity, &self.revision, title)
    }
}
#[derive(Clone)]
pub(crate) struct RenameFormView {
    pub ticket: String,
    pub initial_title: String,
}
#[derive(Default)]
pub(crate) struct Flow {
    pending: Option<(String, RenameReview)>,
}
impl Flow {
    pub fn clear(&mut self) {
        self.pending = None;
    }
    pub fn begin(
        &mut self,
        home: &Path,
        session: &str,
        snapshot: &HttpSessionSnapshot,
    ) -> Result<RenameFormView, ScopeError> {
        let review = RenameReview::from_snapshot(home, session, snapshot)?;
        let ticket = uuid::Uuid::new_v4().to_string();
        let initial_title = review.initial_title();
        self.pending = Some((ticket.clone(), review));
        Ok(RenameFormView {
            ticket,
            initial_title,
        })
    }
    pub fn confirm(
        &mut self,
        home: &Path,
        session: &str,
        ticket: &str,
        title: &str,
    ) -> Result<HttpSessionSnapshot, ScopeError> {
        let (expected, review) = self.pending.take().ok_or(ScopeError::Conflict)?;
        if expected != ticket || uuid::Uuid::parse_str(ticket).is_err() {
            return Err(ScopeError::Conflict);
        }
        review.confirm(home, session, title)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nero_agent::session_scope::{create_http_session, initialize_http_db};
    #[test]
    fn native_rename_review_scope_expiry_and_one_use() {
        let home = tempfile::tempdir().unwrap();
        initialize_http_db(home.path()).unwrap();
        create_http_session(home.path(), "owned", "Original", None).unwrap();
        create_http_session(home.path(), "other", "Other", None).unwrap();
        let snapshot = snapshot_http_session(home.path(), "owned").unwrap();
        let mut flow = Flow::default();
        let form = flow.begin(home.path(), "owned", &snapshot).unwrap();
        assert!(flow
            .confirm(home.path(), "other", &form.ticket, "Wrong")
            .is_err());
        assert!(flow
            .confirm(home.path(), "owned", &form.ticket, "Replay")
            .is_err());
        let mut review = RenameReview::prepare(home.path(), "owned").unwrap();
        review.expires = Instant::now();
        assert!(matches!(
            review.confirm(home.path(), "owned", "Expired"),
            Err(ScopeError::Conflict)
        ));
        let form = flow.begin(home.path(), "owned", &snapshot).unwrap();
        assert!(flow
            .confirm(home.path(), "owned", &form.ticket, "Saved")
            .is_ok());
        assert!(flow
            .confirm(home.path(), "owned", &form.ticket, "Replay")
            .is_err());
        assert_eq!(
            snapshot_http_session(home.path(), "owned")
                .unwrap()
                .title
                .as_deref(),
            Some("Saved")
        );
        assert_eq!(
            snapshot_http_session(home.path(), "other")
                .unwrap()
                .title
                .as_deref(),
            Some("Other")
        );
    }
}

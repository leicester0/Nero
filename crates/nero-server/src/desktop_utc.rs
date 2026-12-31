//! Opaque trusted native desktop host wrapper for the single opt-in local UTC
//! utility. Not an ordinary desktop chat context and not an HTTP route.
//! The desktop owner must retain a persistent Tokio runtime for the entire
//! start/review/decision lifecycle, and cancel/leave/shutdown the wrapper
//! when changing view/profile or closing. No arbitrary prompt, provider,
//! tool, credential, call ID, result forwarding, or history write is exposed.
use std::{path::PathBuf, sync::Arc};

use crate::native_chat::{
    reviewed_turn::{manager::{PendingView, UtcPilotManager, UtcPilotOutcome}, UtcReadDecision},
    ChatFailure, NativeTextContext,
};

/// Safe owner presentation only, not an executable grant.
pub struct DesktopUtcReview {
    pub start_id: String,
    pub review_id: String,
    pub title: &'static str,
    pub scope: &'static str,
    pub execution_authorized: bool,
}
impl From<PendingView> for DesktopUtcReview {
    fn from(view: PendingView) -> Self {
        Self {
            start_id: view.start_id,
            review_id: view.review.id,
            title: view.review.title,
            scope: view.review.scope,
            execution_authorized: false,
        }
    }
}

/// Distinct exact owner read decision, not generic agent approval.
pub enum DesktopUtcDecision { ApproveUtcRead, Deny }

pub enum DesktopUtcOutcome {
    Denied,
    Captured { timestamp_utc: String, meaning: &'static str },
}

/// Trusted desktop-owned handle. No public context/provider mutation, Debug,
/// serialization or generic dispatch. Only the exact selected private config
/// can admit this independently of ordinary desktop text.
pub struct DesktopUtcPilot {
    context: NativeTextContext,
    manager: Arc<UtcPilotManager>,
}
impl DesktopUtcPilot {
    /// Load and verify the exact selected private profile before and after
    /// reading its config. The configuration must explicitly opt in, be
    /// nonstream and use a literal unauthenticated IPv4 loopback /v1 provider.
    /// No credential reference is resolved by this constructor.
    pub fn open(home: PathBuf) -> Result<Arc<Self>, ChatFailure> {
        let context = NativeTextContext::for_desktop_utc(home)?;
        let manager = UtcPilotManager::new(&context)?;
        Ok(Arc::new(Self { context, manager }))
    }

    pub fn available(&self) -> bool {
        self.manager.available(&self.context)
    }

    /// Trusted owner requests a one-use start intent; no provider request.
    pub fn issue(&self, session: &str) -> Result<String, ChatFailure> {
        self.manager.issue(&self.context, session)
    }

    /// Run on a persistent host worker runtime. The caller owns the request
    /// future and must cancel or abort/join it on teardown. The manager's
    /// weak expiry timer must remain alive until review is consumed or dropped.
    pub async fn start(&self, session: &str, start_id: &str) -> Result<DesktopUtcReview, ChatFailure> {
        self.manager.start(&self.context, session, start_id).await.map(Into::into)
    }

    pub fn review(&self, session: &str) -> Option<DesktopUtcReview> {
        self.manager.review(&self.context, session).map(Into::into)
    }

    pub fn in_flight(&self, session: &str) -> Option<String> {
        self.manager.in_flight(&self.context, session)
    }

    /// Only exact trusted local owner decision. Returns captured clock
    /// metadata, never a tool message or permission to forward a result.
    pub fn decide(&self, session: &str, review_id: &str, decision: DesktopUtcDecision) -> Result<DesktopUtcOutcome, ChatFailure> {
        let decision = match decision {
            DesktopUtcDecision::ApproveUtcRead => UtcReadDecision::ApproveUtcRead,
            DesktopUtcDecision::Deny => UtcReadDecision::Deny,
        };
        Ok(match self.manager.decide(&self.context, session, review_id, decision)? {
            UtcPilotOutcome::Denied => DesktopUtcOutcome::Denied,
            UtcPilotOutcome::Captured { timestamp_utc, meaning } => DesktopUtcOutcome::Captured { timestamp_utc, meaning },
        })
    }

    /// Synchronous exact cancellation while a worker is waiting. The worker
    /// retains its own claim until it returns/aborts; don't allow competing
    /// desktop work by pretending cancellation has already joined.
    pub fn cancel(&self, session: &str, start_id: &str) -> bool {
        self.manager.cancel(&self.context, session, start_id)
    }

    pub fn leave_view(&self) { self.manager.leave_view(); }

    /// Call before changing selected profile or shutting down the worker.
    /// Permanently closes this handle. Dropping the last Arc also closes it,
    /// but an in-flight Arc must be explicitly shut down by its host.
    pub fn shutdown(&self) { self.manager.shutdown(); }
}
impl Drop for DesktopUtcPilot {
    fn drop(&mut self) { self.manager.shutdown(); }
}

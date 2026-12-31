//! Opaque trusted native desktop host wrapper for the single opt-in local UTC
//! utility. Not an ordinary desktop chat context and not an HTTP route.
//! The desktop owner must retain a persistent Tokio runtime for the entire
//! start/review/decision lifecycle, and cancel/leave/shutdown the wrapper
//! when changing view/profile or closing. No arbitrary prompt, provider,
//! tool, credential, call ID, arbitrary forwarding or history write is exposed.
//! Existing capture-only methods never forward. A separate default-off
//! selected-private reply mode requires two distinct exact owner decisions.
use std::{path::PathBuf, sync::Arc};

use crate::native_chat::{
    reviewed_turn::{manager::{
        PendingView, UtcPilotManager, UtcPilotOutcome,
        ForwardDecision, ForwardReview, ReplyCaptureOutcome, ReplyReadDecision, ReplyOutcome,
    }, UtcReadDecision},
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

/// Separate first owner decision for optional reply mode. Even a capture
/// approval does not send the timestamp yet.
pub enum DesktopUtcReplyReadDecision { CaptureForOptionalReply, Deny }

/// Safe second owner presentation: exact captured UTC and configured local
/// destination. It contains no model call ID, credential or executable grant.
pub struct DesktopUtcForwardReview {
    pub start_id: String,
    pub forward_id: String,
    pub timestamp_utc: String,
    pub destination: String,
    pub meaning: &'static str,
}
impl From<ForwardReview> for DesktopUtcForwardReview {
    fn from(view: ForwardReview) -> Self {
        Self {
            start_id: view.start_id, forward_id: view.forward_id,
            timestamp_utc: view.timestamp_utc, destination: view.destination,
            meaning: view.meaning,
        }
    }
}
pub enum DesktopUtcReplyCaptureOutcome {
    Denied,
    Captured(DesktopUtcForwardReview),
}
/// Distinct second owner approval to forward only the previously shown
/// exact timestamp/fixed validated tool exchange to the same local endpoint.
pub enum DesktopUtcForwardDecision { ApproveForward, Deny }
pub enum DesktopUtcReplyOutcome {
    Denied,
    /// Untrusted plain text proposal only. Desktop must use a literal text
    /// widget, never Markdown, hyperlinks, commands or message persistence.
    TextProposal { text: String, meaning: &'static str },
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

    /// Separate private-profile opt-in and current strict provider scope.
    /// Ordinary capture remains available independently of this flag.
    pub fn reply_available(&self) -> bool {
        self.manager.reply_available(&self.context)
    }
    pub fn issue_reply(&self, session: &str) -> Result<String, ChatFailure> {
        self.manager.issue_reply(&self.context, session)
    }
    pub async fn start_reply(&self, session: &str, start_id: &str) -> Result<DesktopUtcReview, ChatFailure> {
        self.manager.start_reply(&self.context, session, start_id).await.map(Into::into)
    }
    pub fn review_reply_clock(&self, session: &str) -> Option<DesktopUtcReview> {
        self.manager.review_reply_clock(&self.context, session).map(Into::into)
    }
    pub fn in_flight_reply(&self, session: &str) -> Option<String> {
        self.manager.in_flight_reply(&self.context, session)
    }
    /// First exact owner decision only. Nothing is forwarded at this step,
    /// and the original deadline/claim are not extended.
    pub fn capture_reply_clock(
        &self, session: &str, review_id: &str, decision: DesktopUtcReplyReadDecision,
    ) -> Result<DesktopUtcReplyCaptureOutcome, ChatFailure> {
        let decision = match decision {
            DesktopUtcReplyReadDecision::CaptureForOptionalReply => ReplyReadDecision::CaptureForOptionalReply,
            DesktopUtcReplyReadDecision::Deny => ReplyReadDecision::Deny,
        };
        Ok(match self.manager.capture_reply_clock(&self.context, session, review_id, decision)? {
            ReplyCaptureOutcome::Denied => DesktopUtcReplyCaptureOutcome::Denied,
            ReplyCaptureOutcome::Captured(view) => DesktopUtcReplyCaptureOutcome::Captured(view.into()),
        })
    }
    pub fn review_forward(&self, session: &str) -> Option<DesktopUtcForwardReview> {
        self.manager.review_forward(&self.context, session).map(Into::into)
    }
    /// Second exact owner decision; run on the same persistent worker
    /// runtime. A canceled/aborted task must be joined or allowed to finish
    /// releasing its claim. A provider may receive the timestamp once this
    /// approved request begins, even if its reply is rejected/canceled.
    pub async fn forward_reply(
        &self, session: &str, forward_id: &str, decision: DesktopUtcForwardDecision,
    ) -> Result<DesktopUtcReplyOutcome, ChatFailure> {
        let decision = match decision {
            DesktopUtcForwardDecision::ApproveForward => ForwardDecision::ApproveForward,
            DesktopUtcForwardDecision::Deny => ForwardDecision::Deny,
        };
        Ok(match self.manager.forward_reply(&self.context, session, forward_id, decision).await? {
            ReplyOutcome::Denied => DesktopUtcReplyOutcome::Denied,
            ReplyOutcome::TextProposal { proposal, meaning } =>
                DesktopUtcReplyOutcome::TextProposal { text: proposal.plain_text().to_owned(), meaning },
        })
    }
    /// Exact reply-mode cancellation. The ordinary capture-only cancel
    /// method cannot consume this mode's start ID.
    pub fn cancel_reply(&self, session: &str, start_id: &str) -> bool {
        self.manager.cancel_reply(&self.context, session, start_id)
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

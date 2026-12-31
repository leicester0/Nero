//! One explicit owner UTC turn, with a dedicated runtime retained until the
//! review is decided, cancelled or expires. No ordinary text composer,
//! message history, provider configuration or raw tool call enters this worker.
use eframe::egui::Context;
use nero_server::desktop_utc::{
    DesktopUtcDecision, DesktopUtcOutcome, DesktopUtcPilot, DesktopUtcReview,
};
use std::{
    sync::{mpsc, Arc},
    thread::{self, JoinHandle},
    time::Duration,
};

enum Command {
    Decision(DesktopUtcDecision),
    Cancel,
}

pub(super) enum Terminal {
    Outcome(DesktopUtcOutcome),
    Closed,
    Unavailable,
}
pub(super) enum Event {
    Review(DesktopUtcReview),
    Finished(Terminal),
}

/// A cancel request is not a completed join. The desktop retains this object
/// until the thread has ended before enabling other conversation mutations.
pub(super) struct Worker {
    pilot: Arc<DesktopUtcPilot>,
    session: String,
    start_id: String,
    commands: tokio::sync::mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub(super) fn start(
        pilot: Arc<DesktopUtcPilot>,
        session: String,
        repaint: Context,
    ) -> Result<Self, ()> {
        if !pilot.available() {
            return Err(());
        }
        // The only start intent is issued by this explicit owner action.
        let start_id = pilot.issue(&session).map_err(|_| ())?;
        let (commands, rx) = tokio::sync::mpsc::channel(1);
        // At most two events per worker: one safe review and one terminal.
        let (tx, events) = mpsc::channel();
        let selected = session.clone();
        let id = start_id.clone();
        let host = pilot.clone();
        let thread = thread::Builder::new()
            .name("nero-desktop-utc-pilot".into())
            .spawn(move || {
                let outcome = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt.block_on(run(&host, &selected, &id, rx, &tx, &repaint)),
                    Err(_) => Terminal::Unavailable,
                };
                // Even if the receiver closed or setup failed, the exact
                // intent/claim cannot survive the owned worker.
                host.cancel(&selected, &id);
                let _ = tx.send(Event::Finished(outcome));
                repaint.request_repaint();
            });
        let thread = match thread {
            Ok(thread) => thread,
            Err(_) => {
                pilot.cancel(&session, &start_id);
                return Err(());
            }
        };
        Ok(Self {
            pilot,
            session,
            start_id,
            commands,
            events,
            thread: Some(thread),
        })
    }
    pub(super) fn decision(&self, decision: DesktopUtcDecision) -> bool {
        self.commands.try_send(Command::Decision(decision)).is_ok()
    }
    pub(super) fn cancel(&self) {
        // Do not merely queue cancellation behind a possibly blocked model
        // response or a queued decision. Cancel the exact manager immediately.
        self.pilot.cancel(&self.session, &self.start_id);
        let _ = self.commands.try_send(Command::Cancel);
    }
    pub(super) fn event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }
    pub(super) fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub(super) fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel();
        // The async request is bounded, and cancel is synchronous. Do not
        // detach a live request, review expiry timer or SQLite claim on exit.
        self.join();
    }
}

async fn run(
    pilot: &DesktopUtcPilot,
    session: &str,
    start_id: &str,
    mut commands: tokio::sync::mpsc::Receiver<Command>,
    events: &mpsc::Sender<Event>,
    repaint: &Context,
) -> Terminal {
    let review = match pilot.start(session, start_id).await {
        Ok(review) if review.start_id == start_id && !review.execution_authorized => review,
        _ => return Terminal::Unavailable,
    };
    // The exact host review ID is retained by the worker, not obtained from
    // a UI field or model-supplied grant. Commands are fixed typed decisions.
    let review_id = review.review_id.clone();
    if events.send(Event::Review(review)).is_err() {
        return Terminal::Closed;
    }
    repaint.request_repaint();
    loop {
        tokio::select! {
            biased;
            command = commands.recv() => {
                return match command {
                    Some(Command::Decision(decision)) => {
                        match pilot.decide(session, &review_id, decision) {
                            Ok(outcome) => Terminal::Outcome(outcome),
                            Err(_) => Terminal::Unavailable,
                        }
                    }
                    Some(Command::Cancel) | None => Terminal::Closed,
                };
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                // The manager's weak expiry timer runs on this SAME runtime.
                // Recheck only the exact selected scope; no model or file
                // content operations, no auto restart or arbitrary action.
                if !pilot.review(session).is_some_and(|r|
                    r.start_id == start_id && r.review_id == review_id && !r.execution_authorized)
                {
                    return Terminal::Closed;
                }
            }
        }
    }
}

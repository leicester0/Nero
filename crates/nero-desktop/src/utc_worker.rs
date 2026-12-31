//! One explicit owner UTC turn, with a dedicated runtime retained until the
//! review is decided, cancelled or expires. No ordinary text composer,
//! message history, provider configuration or raw tool call enters this worker.
use eframe::egui::Context;
use nero_server::desktop_utc::{
    DesktopUtcDecision, DesktopUtcOutcome, DesktopUtcPilot, DesktopUtcReview,
    DesktopUtcReplyReadDecision, DesktopUtcReplyCaptureOutcome, DesktopUtcForwardReview,
    DesktopUtcForwardDecision, DesktopUtcReplyOutcome,
};
use std::{
    sync::{mpsc, Arc},
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode { Capture, Reply }

enum Command {
    Decision(DesktopUtcDecision),
    ReplyRead(DesktopUtcReplyReadDecision),
    Forward(DesktopUtcForwardDecision),
    Cancel,
}

pub(super) enum Terminal {
    Outcome(DesktopUtcOutcome),
    ReplyDenied,
    Reply { outcome: DesktopUtcReplyOutcome, timestamp: String, destination: String },
    Closed,
    Unavailable,
}
pub(super) enum Event {
    Review(DesktopUtcReview),
    Forward(DesktopUtcForwardReview),
    Finished(Terminal),
}

/// A cancel request is not a completed join. The desktop retains this object
/// until the thread has ended before enabling other conversation mutations.
pub(super) struct Worker {
    pilot: Arc<DesktopUtcPilot>,
    session: String,
    start_id: String,
    mode: Mode,
    commands: tokio::sync::mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub(super) fn start(
        pilot: Arc<DesktopUtcPilot>,
        session: String,
        repaint: Context,
        mode: Mode,
    ) -> Result<Self, ()> {
        if !pilot.available() || (mode == Mode::Reply && !pilot.reply_available()) {
            return Err(());
        }
        // The only start intent is issued by this explicit owner action.
        let start_id = match mode { Mode::Capture => pilot.issue(&session), Mode::Reply => pilot.issue_reply(&session) }.map_err(|_| ())?;
        let (commands, rx) = tokio::sync::mpsc::channel(1);
        // At most three events per worker: two safe reviews and one terminal.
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
                    Ok(rt) => rt.block_on(run(&host, &selected, &id, rx, &tx, &repaint, mode)),
                    Err(_) => Terminal::Unavailable,
                };
                // Even if the receiver closed or setup failed, the exact
                // intent/claim cannot survive the owned worker.
                cancel_exact(&host, &selected, &id, mode);
                let _ = tx.send(Event::Finished(outcome));
                repaint.request_repaint();
            });
        let thread = match thread {
            Ok(thread) => thread,
            Err(_) => {
                cancel_exact(&pilot, &session, &start_id, mode);
                return Err(());
            }
        };
        Ok(Self {
            pilot,
            session,
            start_id,
            mode,
            commands,
            events,
            thread: Some(thread),
        })
    }
    pub(super) fn decision(&self, decision: DesktopUtcDecision) -> bool {
        self.commands.try_send(Command::Decision(decision)).is_ok()
    }
    pub(super) fn reply_read(&self, decision: DesktopUtcReplyReadDecision) -> bool {
        self.mode == Mode::Reply && self.commands.try_send(Command::ReplyRead(decision)).is_ok()
    }
    pub(super) fn forward(&self, decision: DesktopUtcForwardDecision) -> bool {
        self.mode == Mode::Reply && self.commands.try_send(Command::Forward(decision)).is_ok()
    }
    pub(super) fn cancel(&self) {
        // Do not merely queue cancellation behind a possibly blocked model
        // response or a queued decision. Cancel the exact manager immediately.
        cancel_exact(&self.pilot, &self.session, &self.start_id, self.mode);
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

fn cancel_exact(pilot: &DesktopUtcPilot, session: &str, id: &str, mode: Mode) {
    match mode { Mode::Capture => pilot.cancel(session,id), Mode::Reply => pilot.cancel_reply(session,id) };
}

async fn run(
    pilot: &DesktopUtcPilot,
    session: &str,
    start_id: &str,
    mut commands: tokio::sync::mpsc::Receiver<Command>,
    events: &mpsc::Sender<Event>,
    repaint: &Context,
    mode: Mode,
) -> Terminal {
    let initial = match mode { Mode::Capture => pilot.start(session,start_id).await, Mode::Reply => pilot.start_reply(session,start_id).await };
    let review = match initial {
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
                    Some(Command::Decision(decision)) if mode == Mode::Capture => {
                        match pilot.decide(session, &review_id, decision) {
                            Ok(outcome) => Terminal::Outcome(outcome),
                            Err(_) => Terminal::Unavailable,
                        }
                    }
                    Some(Command::ReplyRead(decision)) if mode == Mode::Reply => {
                        match pilot.capture_reply_clock(session,&review_id,decision) {
                            Ok(DesktopUtcReplyCaptureOutcome::Denied) => Terminal::ReplyDenied,
                            Ok(DesktopUtcReplyCaptureOutcome::Captured(next)) if next.start_id == start_id =>
                                run_forward(pilot,session,start_id,next,&mut commands,events,repaint).await,
                            _ => Terminal::Unavailable,
                        }
                    }
                    _ => Terminal::Closed,
                };
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                // The manager's weak expiry timer runs on this SAME runtime.
                // Recheck only the exact selected scope; no model or file
                // content operations, no auto restart or arbitrary action.
                let current = match mode { Mode::Capture => pilot.review(session), Mode::Reply => pilot.review_reply_clock(session) };
                if !current.is_some_and(|r|
                    r.start_id == start_id && r.review_id == review_id && !r.execution_authorized)
                {
                    return Terminal::Closed;
                }
            }
        }
    }
}

async fn run_forward(
    pilot: &DesktopUtcPilot,
    session: &str,
    start_id: &str,
    review: DesktopUtcForwardReview,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
    events: &mpsc::Sender<Event>,
    repaint: &Context,
) -> Terminal {
    let forward_id=review.forward_id.clone();
    let timestamp=review.timestamp_utc.clone();
    let destination=review.destination.clone();
    if events.send(Event::Forward(review)).is_err() { return Terminal::Closed; }
    repaint.request_repaint();
    loop {
        tokio::select! {
            biased;
            command = commands.recv() => {
                return match command {
                    Some(Command::Forward(decision)) => match pilot.forward_reply(session,&forward_id,decision).await {
                        Ok(outcome) => Terminal::Reply { outcome,timestamp,destination },
                        Err(_) => Terminal::Unavailable,
                    },
                    _ => Terminal::Closed,
                };
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                if !pilot.review_forward(session).is_some_and(|r|
                    r.start_id==start_id && r.forward_id==forward_id &&
                    r.timestamp_utc==timestamp && r.destination==destination) {
                    return Terminal::Closed;
                }
            }
        }
    }
}

//! Dedicated opt-in local owner UTC utility page. All routes are merged
//! inside native_web's direct-loopback/same-origin/no-store boundary.
//! This page never accepts a prompt, arbitrary tool, model or destination,
//! never forwards a clock result and never writes conversation history.
use std::sync::Arc;

use axum::extract::{Form, Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;

use crate::native_chat::{
    reviewed_turn::{manager::{PendingView, UtcPilotManager, UtcPilotOutcome}, UtcReadDecision},
    ChatFailure, NativeTextContext,
};
use crate::native_workspace::{escape, valid_session_id, THEME};
use crate::HttpServerState;

pub(crate) fn router() -> Router<HttpServerState> {
    Router::new()
        .route("/native/chat/{session_id}/utc", get(page))
        .route("/native/chat/{session_id}/utc/start", post(start))
        .route("/native/chat/{session_id}/utc/decide", post(decide))
        .route("/native/chat/{session_id}/utc/cancel", post(cancel))
}

pub(crate) fn available(state: &HttpServerState) -> bool {
    crate::native_mode_admission::utc_allowed(state)&&state.native_utc.as_ref().zip(state.native_text.as_ref().ok())
        .is_some_and(|(manager, context)| manager.available(context))
}

pub(crate) fn leave_view(state: &HttpServerState) {
    if let Some(manager) = &state.native_utc { manager.leave_view(); }
}

fn parts(state: &HttpServerState) -> Result<(&Arc<UtcPilotManager>, &NativeTextContext), Response> {
    // OFF or invalid startup context: no session read, intent or provider call.
    state.native_utc.as_ref().zip(state.native_text.as_ref().ok())
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Local UTC pilot is not enabled.").into_response())
}
fn invalid() -> Response {
    (StatusCode::BAD_REQUEST, "UTC pilot request was not accepted.").into_response()
}
fn failure(error: ChatFailure) -> Response {
    let message = match error.status {
        StatusCode::BAD_GATEWAY => "The configured local provider did not return a verified UTC proposal. No clock result was forwarded or history saved.",
        StatusCode::CONFLICT => "UTC pilot request expired, changed or was cancelled. No clock result was forwarded or history saved.",
        _ => error.message,
    };
    (error.status, message).into_response()
}
fn token_ok(token: &str) -> bool {
    token.len() == 36 && uuid::Uuid::parse_str(token).is_ok()
}

fn frame(session: &str, content: &str) -> Html<String> {
    let session = escape(session);
    // Reuse the native neutral light/dark theme and local assets only.
    Html(format!(r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Nero · UTC pilot</title><style>{THEME}</style></head><body><main class="utc-pilot-page"><header class="utc-pilot-header"><div class="utc-pilot-brand"><span class="chat-avatar" aria-hidden="true">N</span><strong>Nero</strong></div><a class="utc-return" href="/native/chat/{session}">Back to conversation</a></header><p class="eyebrow">Separate local owner utility · opt-in</p><h1>Local UTC tool pilot</h1><p class="muted">Only a fixed UTC question goes to the configured unauthenticated local provider. No conversation history, files, memory, browser, shell or other tools are sent or used.</p><section class="card utc-pilot-card" aria-label="Current UTC pilot step">{content}</section><p class="muted utc-pilot-note">Returning to the conversation closes any pending pilot review. The UTC result is never saved to chat or sent back to the model.</p></main></body></html>"#))
}
fn cancel_form(session: &str, id: &str) -> String {
    format!(r#"<form method="post" action="/native/chat/{}/utc/cancel"><input type="hidden" name="start_id" value="{}"><button type="submit">Cancel and close</button></form>"#, escape(session), escape(id))
}
fn start_page(session: &str, id: &str) -> Html<String> {
    frame(session, &format!(r#"<h2>Request UTC proposal</h2><p class="eyebrow">Fixed question</p><blockquote>What is the current UTC date and time? Request the defined UTC time function exactly once.</blockquote><p>The provider may propose one argument-free UTC read. A second, exact owner decision is required before the host reads the clock.</p><form method="post" action="/native/chat/{}/utc/start"><input type="hidden" name="start_id" value="{}"><button class="utc-primary" type="submit">Request UTC time proposal</button></form>{}"#,
        escape(session), escape(id), cancel_form(session,id)))
}
fn review_page(session: &str, pending: &PendingView) -> Html<String> {
    frame(session, &format!(r#"<h2>{}</h2><p>{}</p><p>This review is one-use and expires within the current turn (at most 60 seconds). No clock has been read yet.</p><form method="post" action="/native/chat/{}/utc/decide"><input type="hidden" name="review_id" value="{}"><button class="utc-primary" name="decision" value="approve_utc_read" type="submit">Approve UTC read</button><button name="decision" value="deny" type="submit">Deny</button></form>{}"#,
        escape(pending.review.title), escape(pending.review.scope), escape(session),
        escape(&pending.review.id), cancel_form(session,&pending.start_id)))
}
fn in_flight_page(session: &str, id: &str) -> Html<String> {
    frame(session, &format!(r#"<h2>UTC request in progress</h2><p>Refresh this dedicated page to see the pending review, or cancel the current request.</p>{}"#, cancel_form(session,id)))
}
fn outcome_page(session: &str, outcome: UtcPilotOutcome) -> Html<String> {
    let content = match outcome {
        UtcPilotOutcome::Denied => "<h2>UTC read denied</h2><p>No clock result was forwarded or conversation history saved.</p>".into(),
        UtcPilotOutcome::Captured { timestamp_utc, meaning } => format!(
            r#"<h2>UTC time captured</h2><p><time class="utc-clock-value" id="utc-captured" datetime="{}">{}</time></p><p>{}</p>"#,
            escape(&timestamp_utc), escape(&timestamp_utc), escape(meaning)),
    };
    frame(session, &format!(r#"{content}<p><a href="/native/chat/{}/utc">Request another UTC proposal</a></p>"#, escape(session)))
}

async fn page(State(state): State<HttpServerState>, Path(session): Path<String>) -> Response {
    let (manager, context) = match parts(&state) { Ok(parts) => parts, Err(response) => return response };
    if !valid_session_id(&session) { return invalid(); }
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    crate::native_reviewed_agent_web::leave_view(&state);
    if !crate::native_mode_admission::utc_allowed(&state){return crate::native_mode_admission::conflict();}
    crate::native_model_setup_web::leave_view(&state);
    crate::native_project_text::leave_view(&state);
    // Matching stale pending reviews are released before an unavailable
    // session/profile is reported, never revived.
    let existing = manager.review(context, &session);
    if nero_agent::session_scope::snapshot_http_session(&state.nero_home, &session).is_err() {
        return (StatusCode::NOT_FOUND, "UTC pilot conversation is unavailable.").into_response();
    }
    manager.enter_capture_view(&session);
    if let Some(review) = existing { return review_page(&session, &review).into_response(); }
    if let Some(id) = manager.in_flight(context, &session) { return in_flight_page(&session, &id).into_response(); }
    if !manager.available(context) {
        return (StatusCode::CONFLICT, "UTC pilot configuration changed or is unavailable. Reload the local server.").into_response();
    }
    match manager.issue(context, &session) {
        Ok(id) => start_page(&session, &id).into_response(),
        Err(error) => failure(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartForm { start_id: String }
async fn start(State(state): State<HttpServerState>, Path(session): Path<String>, Form(form): Form<StartForm>) -> Response {
    let (manager, context) = match parts(&state) { Ok(parts) => parts, Err(response) => return response };
    if !valid_session_id(&session) || !token_ok(&form.start_id) { return invalid(); }
    let reserved={
        let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
        if !crate::native_mode_admission::utc_allowed(&state){return crate::native_mode_admission::conflict();}
        match manager.reserve_start(context,&session,&form.start_id){Ok(reserved)=>reserved,Err(error)=>return failure(error)}
    };
    // Only the reservation and claim survive admission, never the lock.
    match manager.complete_start(reserved).await {
        Ok(review) => review_page(&session, &review).into_response(),
        Err(error) => failure(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionForm { review_id: String, decision: String }
async fn decide(State(state): State<HttpServerState>, Path(session): Path<String>, Form(form): Form<DecisionForm>) -> Response {
    let (manager, context) = match parts(&state) { Ok(parts) => parts, Err(response) => return response };
    if !valid_session_id(&session) || !token_ok(&form.review_id) { return invalid(); }
    let decision = match form.decision.as_str() {
        "approve_utc_read" => UtcReadDecision::ApproveUtcRead,
        "deny" => UtcReadDecision::Deny,
        _ => return invalid(),
    };
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::utc_allowed(&state){return crate::native_mode_admission::conflict();}
    match manager.decide(context, &session, &form.review_id, decision) {
        Ok(outcome) => outcome_page(&session, outcome).into_response(),
        Err(error) => failure(error),
    }
}

async fn cancel(State(state): State<HttpServerState>, Path(session): Path<String>, Form(form): Form<StartForm>) -> Response {
    let (manager, context) = match parts(&state) { Ok(parts) => parts, Err(response) => return response };
    if !valid_session_id(&session) || !token_ok(&form.start_id) { return invalid(); }
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !manager.cancel(context, &session, &form.start_id) {
        return (StatusCode::CONFLICT, "UTC pilot cancellation was not accepted.").into_response();
    }
    Redirect::to(&format!("/native/chat/{session}")).into_response()
}

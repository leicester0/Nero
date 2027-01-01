//! Separate default-off exact owner UTC reply pilot. All routes are beneath
//! native_web's direct loopback/same-origin/CSP boundary. First owner review
//! reads/retains only the clock; a second distinct review forwards the exact
//! captured timestamp/fixed prompt to the same verified local provider.
//! The response is escaped literal text, never a tool or saved history.
use std::sync::Arc;
use axum::{extract::{Form,Path,State},http::StatusCode,response::{Html,IntoResponse,Redirect,Response},routing::{get,post},Router};
use serde::Deserialize;
use crate::native_chat::{
    reviewed_turn::manager::{UtcPilotManager,PendingView,ReplyReadDecision,ReplyCaptureOutcome,ForwardReview,ForwardDecision,ReplyOutcome},
    ChatFailure,NativeTextContext,
};
use crate::native_workspace::{escape,valid_session_id,THEME};
use crate::HttpServerState;

pub(crate) fn router()->Router<HttpServerState>{
    Router::new()
        .route("/native/chat/{session_id}/utc/reply",get(page))
        .route("/native/chat/{session_id}/utc/reply/start",post(start))
        .route("/native/chat/{session_id}/utc/reply/capture",post(capture))
        .route("/native/chat/{session_id}/utc/reply/forward",post(forward))
        .route("/native/chat/{session_id}/utc/reply/cancel",post(cancel))
}
pub(crate) fn available(state:&HttpServerState)->bool {
    crate::native_mode_admission::utc_allowed(state)&&state.native_utc.as_ref().zip(state.native_text.as_ref().ok())
        .is_some_and(|(manager,context)|manager.reply_available(context))
}
fn parts(state:&HttpServerState)->Result<(&Arc<UtcPilotManager>,&NativeTextContext),Response>{
    state.native_utc.as_ref().zip(state.native_text.as_ref().ok())
        .filter(|(manager,context)|manager.reply_enabled(context))
        .ok_or_else(||(StatusCode::NOT_FOUND,"Local UTC reply pilot is not enabled.").into_response())
}
fn invalid()->Response{(StatusCode::BAD_REQUEST,"UTC reply pilot request was not accepted.").into_response()}
fn failed(error:ChatFailure,forward_stage:bool)->Response{
    let message=if forward_stage {
        // After an approved POST begins, a provider could have received the
        // timestamp despite a timeout, cancellation, malformed answer or CAS
        // rejection. Never imply that forwarding did not happen.
        "UTC reply request did not return a verified answer. An approved timestamp may have reached the configured local endpoint. No conversation history was saved."
    } else {
        "UTC reply pilot request failed, expired or changed. This request did not forward a captured timestamp or save conversation history."
    };
    (error.status,message).into_response()
}
fn token_ok(token:&str)->bool{token.len()==36&&uuid::Uuid::parse_str(token).is_ok()}
fn frame(session:&str,content:&str)->Html<String>{
    let session=escape(session);
    Html(format!(r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Nero · UTC reply pilot</title><style>{THEME}</style></head><body><main class="utc-pilot-page"><header class="utc-pilot-header"><div class="utc-pilot-brand"><span class="chat-avatar" aria-hidden="true">N</span><strong>Nero</strong></div><a class="utc-return" href="/native/chat/{session}">Back to conversation</a></header><p class="eyebrow">Separate opt-in · two owner decisions</p><h1>Local UTC + reply pilot</h1><p class="muted">One fixed UTC question, one read-only clock utility, one optional local model reply. The clock is read only with your first explicit approval and sent to the same configured local endpoint only with your second distinct approval. Nero does not establish whether that endpoint forwards requests elsewhere. No chat history, files, memory or arbitrary tools are sent.</p><section class="card utc-pilot-card" aria-label="Current UTC reply pilot step">{content}</section><p class="muted utc-pilot-note">Returning to the conversation closes any pending pilot review. Nothing is saved to chat.</p></main></body></html>"#))
}
fn cancel_form(session:&str,id:&str)->String{
    format!(r#"<form method="post" action="/native/chat/{}/utc/reply/cancel"><input type="hidden" name="start_id" value="{}"><button type="submit">Cancel and close</button></form>"#,escape(session),escape(id))
}
fn start_page(session:&str,id:&str)->Html<String>{
    frame(session,&format!(r#"<h2>Request UTC proposal</h2><p class="eyebrow">Fixed question</p><blockquote>What is the current UTC date and time? Request the defined UTC time function exactly once.</blockquote><p>This sends the fixed question only. No clock is read or sent until separate owner decisions.</p><form method="post" action="/native/chat/{}/utc/reply/start"><input type="hidden" name="start_id" value="{}"><button class="utc-primary" type="submit">Request reply-mode UTC proposal</button></form>{}"#,escape(session),escape(id),cancel_form(session,id)))
}
fn clock_page(session:&str,pending:&PendingView)->Html<String>{
    frame(session,&format!(r#"<h2>{}</h2><p>{}</p><p>This one-use first review reads only the host clock and retains the timestamp under the original turn deadline. Nothing is sent now.</p><form method="post" action="/native/chat/{}/utc/reply/capture"><input type="hidden" name="review_id" value="{}"><button class="utc-primary" name="decision" value="capture_for_optional_reply" type="submit">Read UTC and retain for optional reply</button><button name="decision" value="deny" type="submit">Deny</button></form>{}"#,escape(pending.review.title),escape(pending.review.scope),escape(session),escape(&pending.review.id),cancel_form(session,&pending.start_id)))
}
fn forward_page(session:&str,review:&ForwardReview)->Html<String>{
    frame(session,&format!(r#"<h2>Review exact UTC result before sending</h2><p><time class="utc-clock-value" id="utc-forward-timestamp" datetime="{}">{}</time></p><p>Configured local endpoint and model: <code id="utc-forward-destination">{}</code></p><p>{}</p><p>No captured timestamp has been sent. Approving sends only this timestamp together with the fixed question and exact validated UTC tool call. This second review expires within the original turn (at most 60 seconds).</p><form method="post" action="/native/chat/{}/utc/reply/forward"><input type="hidden" name="forward_id" value="{}"><button class="utc-primary" name="decision" value="approve_forward" type="submit">Approve sending UTC result and request local reply</button><button name="decision" value="deny" type="submit">Deny forwarding</button></form>{}"#,escape(&review.timestamp_utc),escape(&review.timestamp_utc),escape(&review.destination),escape(review.meaning),escape(session),escape(&review.forward_id),cancel_form(session,&review.start_id)))
}
fn in_flight_page(session:&str,id:&str)->Html<String>{
    frame(session,&format!(r#"<h2>Local UTC reply request in progress</h2><p>Refresh for the current step or cancel. If an approved second request has already started, the timestamp may have reached the configured local endpoint. Nothing will be saved.</p>{}"#,cancel_form(session,id)))
}
fn outcome_page(session:&str,outcome:ReplyOutcome)->Html<String>{
    let content=match outcome {
        ReplyOutcome::Denied=>"<h2>UTC forwarding denied</h2><p>No captured timestamp was forwarded or history saved.</p>".into(),
        ReplyOutcome::TextProposal{proposal,meaning}=>format!(r#"<h2>Local model reply</h2><pre id="utc-reply-text" style="white-space:pre-wrap;overflow-wrap:anywhere">{}</pre><p>{}</p>"#,proposal.escaped_html(),escape(meaning)),
    };
    frame(session,&format!(r#"{content}<p><a href="/native/chat/{}/utc/reply">Request another UTC reply proposal</a></p>"#,escape(session)))
}
async fn page(State(state):State<HttpServerState>,Path(session):Path<String>)->Response{
    let (manager,context)=match parts(&state){Ok(parts)=>parts,Err(r)=>return r};
    if !valid_session_id(&session){return invalid();}
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    crate::native_reviewed_agent_web::leave_view(&state);
    if !crate::native_mode_admission::utc_allowed(&state){return crate::native_mode_admission::conflict();}
    crate::native_model_setup_web::leave_view(&state);
    crate::native_project_text::leave_view(&state);
    let clock=manager.review_reply_clock(context,&session);
    let forward=manager.review_forward(context,&session);
    if nero_agent::session_scope::snapshot_http_session(&state.nero_home,&session).is_err(){
        return (StatusCode::NOT_FOUND,"UTC reply conversation is unavailable.").into_response();
    }
    manager.enter_reply_view(&session);
    if let Some(review)=forward{return forward_page(&session,&review).into_response();}
    if let Some(review)=clock{return clock_page(&session,&review).into_response();}
    if let Some(id)=manager.in_flight_reply(context,&session){return in_flight_page(&session,&id).into_response();}
    if !manager.reply_available(context){
        return (StatusCode::CONFLICT,"UTC reply pilot configuration changed or is unavailable. Reload the local server.").into_response();
    }
    match manager.issue_reply(context,&session){Ok(id)=>start_page(&session,&id).into_response(),Err(e)=>failed(e,false)}
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartForm{start_id:String}
async fn start(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<StartForm>)->Response{
    let(manager,context)=match parts(&state){Ok(parts)=>parts,Err(r)=>return r};
    if !valid_session_id(&session)||!token_ok(&form.start_id){return invalid();}
    let reserved={
        let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
        if !crate::native_mode_admission::utc_allowed(&state){return crate::native_mode_admission::conflict();}
        match manager.reserve_start_reply(context,&session,&form.start_id){Ok(r)=>r,Err(e)=>return failed(e,false)}
    };
    match manager.complete_start(reserved).await{Ok(review)=>clock_page(&session,&review).into_response(),Err(e)=>failed(e,false)}
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadForm{review_id:String,decision:String}
async fn capture(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ReadForm>)->Response{
    let(manager,context)=match parts(&state){Ok(parts)=>parts,Err(r)=>return r};
    if !valid_session_id(&session)||!token_ok(&form.review_id){return invalid();}
    let decision=match form.decision.as_str(){"capture_for_optional_reply"=>ReplyReadDecision::CaptureForOptionalReply,"deny"=>ReplyReadDecision::Deny,_=>return invalid()};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::utc_allowed(&state){return crate::native_mode_admission::conflict();}
    match manager.capture_reply_clock(context,&session,&form.review_id,decision){
        Ok(ReplyCaptureOutcome::Captured(review))=>forward_page(&session,&review).into_response(),
        Ok(ReplyCaptureOutcome::Denied)=>frame(&session,"<h2>UTC read denied</h2><p>No clock result was forwarded or history saved.</p>").into_response(),
        Err(e)=>failed(e,false)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForwardForm{forward_id:String,decision:String}
async fn forward(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ForwardForm>)->Response{
    let(manager,context)=match parts(&state){Ok(parts)=>parts,Err(r)=>return r};
    if !valid_session_id(&session)||!token_ok(&form.forward_id){return invalid();}
    let decision=match form.decision.as_str(){"approve_forward"=>ForwardDecision::ApproveForward,"deny"=>ForwardDecision::Deny,_=>return invalid()};
    let reserved={
        let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
        if !crate::native_mode_admission::utc_allowed(&state){return crate::native_mode_admission::conflict();}
        match manager.reserve_forward(context,&session,&form.forward_id,decision){Ok(r)=>r,Err(e)=>return failed(e,false)}
    };
    match manager.complete_forward(reserved).await{
        Ok(outcome)=>outcome_page(&session,outcome).into_response(),
        Err(e)=>failed(e,true)
    }
}
async fn cancel(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<StartForm>)->Response{
    let(manager,context)=match parts(&state){Ok(parts)=>parts,Err(r)=>return r};
    if !valid_session_id(&session)||!token_ok(&form.start_id){return invalid();}
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !manager.cancel_reply(context,&session,&form.start_id){return (StatusCode::CONFLICT,"UTC reply pilot cancellation was not accepted.").into_response();}
    Redirect::to(&format!("/native/chat/{session}")).into_response()
}

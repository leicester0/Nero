//! Short selected-listener mode admission. Shared across the native reviewed
//! Agent and UTC capture/reply routes. Never hold this mutex across inference.
//! Actual managers retain exact phase/worker ownership and durable claims.
use crate::HttpServerState;
use axum::{http::StatusCode,response::{IntoResponse,Response}};

pub(crate) fn lock(state:&HttpServerState)->Result<std::sync::MutexGuard<'_,()>,Response>{
    state.native_mode_admission.lock().map_err(|_|conflict())
}
pub(crate) fn conflict()->Response{
    (StatusCode::CONFLICT,"Finish or close the previous native Agent or UTC operation before changing modes.").into_response()
}
pub(crate) fn utc_allowed(state:&HttpServerState)->bool{
    !crate::native_model_setup_web::restart_required(state)&&crate::native_reviewed_agent_web::ordinary_allowed(state)
}
pub(crate) fn utc_idle(state:&HttpServerState)->bool{
    state.native_utc.as_ref().is_none_or(|manager|manager.idle())
}
/// Include actual retained claim state, not merely a manager display phase.
/// The expiry path may drop a pending claim just after clearing its phase;
/// refusing live durable claims closes that narrow cleanup window.
pub(crate) fn agent_start_allowed(state:&HttpServerState)->bool{
    if !utc_idle(state)||crate::native_model_setup_web::restart_required(state){return false;}
    let Ok((conn,_))=nero_agent::session_scope::open_existing_http_db(&state.nero_home,false)else{return false;};
    let claims=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",[],|r|r.get::<_,bool>(0));
    match claims{
        Ok(false)=>true,
        Ok(true)=>matches!(conn.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE expires_at>?1)",[chrono::Utc::now().timestamp()],|r|r.get::<_,bool>(0)),Ok(false)),
        Err(_)=>false,
    }
}

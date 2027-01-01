//! Local-only Rust-rendered workspace, restored from the user's saved UI
//! design. Explicit configured tool-free text-model POST only; no browser
//! provisioning, arbitrary file reads, tool execution, or hidden model requests.
use std::net::SocketAddr;

use crate::native_chat;
use crate::{native_files, native_tasks, native_settings::NativeSettings, native_search, native_skill_compat};
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Form, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use nero_agent::approval_broker::ReviewDecision;
use nero_agent::session_scope::{
    create_http_session, open_existing_http_db, snapshot_http_session, ScopeError,
};
use rusqlite::{params, Connection};
use serde::Deserialize;

use crate::native_workspace::{self as view, ProfileSummary, Session, MAX_OPEN_TABS};
use crate::{HttpServerState, HTTP_PLATFORM};

pub fn router() -> Router<HttpServerState> {
    Router::new()
        .route("/native", get(overview))
        .route("/native/chat/new", get(new_chat).post(create_chat))
        .route("/native/chat/{session_id}", get(chat))
        .route("/native/chat/{session_id}/settings", get(chat_settings))
        .route("/native/chat/{session_id}/send", post(send_chat))
        .route("/native/chat/{session_id}/rename", post(rename_chat))
        .route("/native/chat/{session_id}/approval", post(decide_approval))
        .route("/native/chat/{session_id}/files/choose", post(choose_files))
        .route("/native/chat/{session_id}/files/review", post(review_files))
        .route("/native/chat/{session_id}/files/confirm", post(confirm_files))
        .route("/native/chat/{session_id}/tasks/choose", post(choose_tasks))
        .route("/native/chat/{session_id}/tasks/select", post(select_tasks))
        .route("/native/search", get(search))
        .route("/native/settings", get(settings))
        .route("/native/settings/skills/load",post(settings_skill_load))
        .route("/native/settings/skills/select",post(settings_skill_select))
        .route("/native/settings/skills/description",post(settings_skill_description))
        .route("/native/chat/{session_id}/settings/skills/load",post(chat_skill_load))
        .route("/native/chat/{session_id}/settings/skills/select",post(chat_skill_select))
        .route("/native/chat/{session_id}/settings/skills/description",post(chat_skill_description))
        .merge(crate::native_utc_web::router())
        .merge(crate::native_utc_reply_web::router())
        .merge(crate::native_project_text::router())
        .merge(crate::native_model_setup_web::router())
        .merge(crate::native_reviewed_agent_web::router())
        .layer(DefaultBodyLimit::max(32 * 1024))
        .layer(middleware::from_fn(local_guard))
}

fn verified_host(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::HOST)?.to_str().ok()?;
    let authority = raw.parse::<axum::http::uri::Authority>().ok()?;
    let host = authority.host();
    if !matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1") {
        return None;
    }
    // Reject user-info, path, fragment, malformed ports, and ambiguous authority.
    if raw.contains('@') || raw.contains('/') || raw.contains('#') || raw.ends_with(':') {
        return None;
    }
    Some(raw.to_owned())
}

async fn local_guard(req: Request<Body>, next: Next) -> Response {
    let loopback = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|addr| addr.0.ip().is_loopback());
    let host = verified_host(req.headers());
    let forwarding = [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
    ]
    .iter()
    .any(|name| req.headers().contains_key(*name));
    let response = if !loopback || host.is_none() || forwarding {
        (
            StatusCode::FORBIDDEN,
            "Native workspace requires a direct local connection.",
        )
            .into_response()
    } else {
        let origin = req.headers().get(header::ORIGIN);
        let expected = format!("http://{}", host.unwrap_or_default());
        // Cross-site navigations/fetches must not expose local conversations.
        let fetch_site_ok = req.headers().get("sec-fetch-site").is_none_or(|v| {
            v.to_str()
                .ok()
                .is_some_and(|s| matches!(s, "same-origin" | "none"))
        });
        let origin_ok = origin
            .map(|v| v.to_str().ok() == Some(expected.as_str()))
            .unwrap_or_else(|| req.method() == axum::http::Method::GET);
        if !fetch_site_ok || !origin_ok {
            (
                StatusCode::FORBIDDEN,
                "Native workspace origin was not accepted.",
            )
                .into_response()
        } else {
            next.run(req).await
        }
    };
    let mut response = response;
    let headers = response.headers_mut();
    for (key,value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
    ] { headers.insert(key, HeaderValue::from_static(value)); }
    response
}

fn scope_status(err: ScopeError) -> StatusCode {
    match err {
        ScopeError::NotFound => StatusCode::NOT_FOUND,
        ScopeError::Invalid => StatusCode::BAD_REQUEST,
        ScopeError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        ScopeError::Conflict => StatusCode::CONFLICT,
    }
}
fn db(state: &HttpServerState) -> Result<Connection, StatusCode> {
    open_existing_http_db(&state.nero_home, false)
        .map(|(conn, _)| conn)
        .map_err(scope_status)
}

fn sessions(conn: &Connection, search: Option<&str>) -> Result<Vec<Session>, StatusCode> {
    let mut statement = conn
        .prepare(
            "SELECT id, substr(COALESCE(title,'New chat'),1,200) FROM sessions
         WHERE platform=?1 AND (?2 IS NULL OR instr(lower(COALESCE(title,'New chat')),lower(?2))>0)
         ORDER BY updated_at DESC LIMIT 100",
        )
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let rows = statement
        .query_map(params![HTTP_PLATFORM, search], |row| {
            Ok(Session {
                id: row.get(0)?,
                title: row.get(1)?,
            })
        })
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let rows: Result<Vec<_>, _> = rows.collect();
    Ok(rows
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .into_iter()
        .filter(|row| view::valid_session_id(&row.id))
        .collect())
}

fn summary(state: &HttpServerState) -> ProfileSummary {
    ProfileSummary {
        available_tools: state.tool_registry.get_definitions().len(),
        model_configured: state
            .config
            .model
            .as_ref()
            .is_some_and(|s| !s.trim().is_empty()),
        scheduler_connected: state.cron_scheduler.is_some(),
        utc_pilot_available: false,
        utc_reply_available: false,
        model_setup_available:crate::native_model_setup_web::available(state),
        model_restart_required:crate::native_model_setup_web::restart_required(state),
        model_picker:None,
        restored_draft:None,
        reviewed_agent_available:false,
        reviewed_agent_view:None,
        default_agent_composer:None,
        profile_policy_present:nero_config::profile_context_policy::profile_context_policy_status(&state.nero_home).is_some_and(|p|p!=nero_config::profile_context_policy::ProfileContextPolicyStatus::Absent),
        default_context_entry:None,
        agent_default:false,
        conversation_block:None,
        local_skill_candidates:None,
        memory_receipt:None,
        skill_receipt:None,
        skill_patch_receipt:None,
        effective: None,
        rename: None,
        skill_compat: None,
    }
}

fn clear_files(state:&HttpServerState) {
    crate::native_model_setup_web::leave_view(state);
    crate::native_project_text::leave_view(state);
    if let Ok(mut flow)=state.native_files.lock(){flow.clear();}
}
fn clear_tasks(state:&HttpServerState) {
    if let Ok(mut flow)=state.native_tasks.lock(){flow.clear();}
}
fn clear_skill(state:&HttpServerState){if let Ok(mut flow)=state.native_skill_compat.lock(){flow.clear();}}
pub(crate) fn clear_panels(state:&HttpServerState) {
    clear_skill(state);
    clear_files(state);
    clear_tasks(state);
    if let Ok(mut flow)=state.native_rename.lock(){flow.clear();}
}
async fn overview(State(state): State<HttpServerState>) -> Result<Html<String>, StatusCode> {
    crate::native_reviewed_agent_web::leave_view(&state);
    crate::native_utc_web::leave_view(&state);
    clear_panels(&state);
    let sessions = sessions(&db(&state)?, None)?;
    Ok(Html(view::render_overview(&sessions, &summary(&state))))
}

#[derive(Deserialize,Default)]
#[serde(deny_unknown_fields)]
struct SettingsQuery{section:Option<view::SettingsCategory>}
async fn settings(State(state):State<HttpServerState>,Query(query):Query<SettingsQuery>)->Result<Html<String>,StatusCode>{
    crate::native_reviewed_agent_web::leave_view(&state);
    crate::native_utc_web::leave_view(&state);
    clear_panels(&state);
    render_settings_page(&state,None,query.section.unwrap_or_default(),query.section.is_none())
}
pub(crate) fn model_setup_frame(state:&HttpServerState,body:&str,category:view::SettingsCategory)->Result<Html<String>,StatusCode>{
    let sessions=sessions(&db(state)?,None)?;
    Ok(Html(view::render_model_setup(&sessions,body,category)))
}
fn render_settings_page(state:&HttpServerState,skill:Option<native_skill_compat::SkillView>,category:view::SettingsCategory,legacy_all:bool)->Result<Html<String>,StatusCode>{
    let sessions=sessions(&db(state)?,None)?;
    let mut data=summary(state);
    // Do not read private effective skill settings or prepare a skill
    // intent for unrelated read-only category pages.
    if legacy_all||category==view::SettingsCategory::Memory{
        data.effective=Some(NativeSettings::load_web(&state.nero_home,&state.config));
        data.skill_compat=Some(match skill{Some(view)=>view,None=>state.native_skill_compat.lock().map_err(|_|StatusCode::SERVICE_UNAVAILABLE)?.begin(&state.nero_home,None,vec![],None).map_err(scope_status)?});
    }
    Ok(Html(view::render_settings_category(&sessions,&data,category,legacy_all)))
}

#[derive(Deserialize, Default)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

async fn search(
    State(state): State<HttpServerState>,
    Query(query): Query<SearchQuery>,
) -> Result<Html<String>, StatusCode> {
    crate::native_reviewed_agent_web::leave_view(&state);
    crate::native_utc_web::leave_view(&state);
    clear_panels(&state);
    let requested=!query.q.is_empty();
    if requested && !native_search::valid_query(&query.q) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let db = db(&state)?;
    let sessions = sessions(&db, None)?;
    let matching=if requested {
        native_search::search(&state.nero_home,&query.q).map_err(scope_status)?.into_iter().map(|hit|hit.session).collect()
    }else{vec![]};
    Ok(Html(view::render_search(&sessions, &matching, &query.q)))
}

async fn new_chat(State(state): State<HttpServerState>) -> Result<Html<String>, StatusCode> {
    crate::native_reviewed_agent_web::leave_view(&state);
    crate::native_utc_web::leave_view(&state);
    clear_panels(&state);
    let sessions = sessions(&db(&state)?, None)?;
    Ok(Html(view::render_new(&sessions)))
}

#[derive(Deserialize)]
struct NewChat {
    title: String,
}

async fn create_chat(
    State(state): State<HttpServerState>,
    Form(form): Form<NewChat>,
) -> Result<Redirect, StatusCode> {
    let _mutation=crate::native_mode_admission::reserve_non_skill_dispatch(&state).map_err(|_|StatusCode::CONFLICT)?;
    crate::native_reviewed_agent_web::leave_view(&state);
    crate::native_utc_web::leave_view(&state);
    clear_panels(&state);
    let title = form.title.trim();
    if title.is_empty() || title.chars().count() > 100 || title.chars().any(char::is_control) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let id = uuid::Uuid::new_v4().to_string();
    create_http_session(&state.nero_home, &id, title, state.config.model.as_deref())
        .map_err(scope_status)?;
    Ok(Redirect::to(&format!("/native/chat/{id}")))
}

#[derive(Deserialize, Default)]
pub(crate) struct ChatQuery {
    pub(crate) tabs: Option<String>,
    pub(crate) active: Option<i64>,
}

pub(crate) fn requested_tabs(query: &ChatQuery) -> Result<Vec<i64>, StatusCode> {
    let Some(raw) = query.tabs.as_deref() else {
        return Ok(vec![]);
    };
    if raw.len() > MAX_OPEN_TABS * 21 || raw.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut out = Vec::new();
    for part in raw.split(',') {
        if out.len() >= MAX_OPEN_TABS
            || part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let id = part.parse::<i64>().map_err(|_| StatusCode::BAD_REQUEST)?;
        if id <= 0 {
            return Err(StatusCode::BAD_REQUEST);
        }
        out.push(id);
    }
    Ok(out)
}

pub(crate) fn reviewed_agent_href(state:&HttpServerState,session:&str,tabs:Option<String>,active:Option<i64>)->Result<String,StatusCode>{
    if !view::valid_session_id(session){return Err(StatusCode::BAD_REQUEST);}
    let requested=requested_tabs(&ChatQuery{tabs,active})?;
    let snapshot=snapshot_http_session(&state.nero_home,session).map_err(scope_status)?;
    Ok(view::PreviewTabs::resolve(&native_chat::visible(&snapshot),&requested,active).href(session))
}
async fn chat(
    State(state): State<HttpServerState>,
    Path(session_id): Path<String>,
    Query(query): Query<ChatQuery>,
) -> Result<Html<String>, StatusCode> {
    clear_panels(&state);
    let requested=requested_tabs(&query)?;
    render_chat_page(&state,session_id,requested,query.active,None,None,false,None)
}

async fn chat_settings(State(state):State<HttpServerState>,Path(session_id):Path<String>,Query(query):Query<ChatQuery>)->Result<Html<String>,StatusCode>{
    clear_panels(&state);
    let requested=requested_tabs(&query)?;
    render_chat_page(&state,session_id,requested,query.active,None,None,true,None)
}

fn render_chat_page(
    state:&HttpServerState,session_id:String,requested:Vec<i64>,active:Option<i64>,files:Option<view::FilesView>,tasks:Option<native_tasks::TaskView>,show_settings:bool,skill:Option<native_skill_compat::SkillView>,
) -> Result<Html<String>, StatusCode> {
    render_chat_page_artifact(state,session_id,requested,active,files,tasks,show_settings,skill,None)
}
pub(crate) fn render_reviewed_artifact(state:&HttpServerState,scope:&native_files::Scope,artifact:&nero_config::project_registry::ReviewedProjectText,deadline:std::time::Instant)->Result<Html<String>,StatusCode>{
    let current=||std::time::Instant::now()<deadline&&scope.validate(state).is_ok()
        &&nero_config::project_registry::ProjectStore::open(&state.nero_home).is_ok_and(|s|s.artifact_current(artifact))
        &&scope.validate(state).is_ok()&&std::time::Instant::now()<deadline;
    if !current(){return Err(StatusCode::CONFLICT);}
    let result=render_chat_page_artifact(state,scope.session.clone(),scope.tabs.clone(),scope.active,None,None,false,None,Some(artifact))?;
    if !current(){return Err(StatusCode::CONFLICT);}
    Ok(result)
}
// Terminal outcomes are polled/joined after the initial conversation
// snapshot. A receipt confirming a chat commit must not be rendered beside
// the pre-commit transcript. Retrying the GET leaves the receipt retained.
fn require_current_chat_snapshot(
    home:&std::path::Path,session:&str,expected:&nero_agent::session_scope::HttpSessionSnapshot,
)->Result<(),StatusCode>{
    let current=snapshot_http_session(home,session).map_err(scope_status)?;
    if current.identity!=expected.identity||current.revision!=expected.revision{
        return Err(StatusCode::CONFLICT);
    }
    Ok(())
}
fn render_chat_page_artifact(
    state:&HttpServerState,session_id:String,requested:Vec<i64>,active:Option<i64>,files:Option<view::FilesView>,tasks:Option<native_tasks::TaskView>,show_settings:bool,skill:Option<native_skill_compat::SkillView>,
    artifact:Option<&nero_config::project_registry::ReviewedProjectText>,
)->Result<Html<String>,StatusCode>{
    if !view::valid_session_id(&session_id) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if show_settings{crate::native_reviewed_agent_web::leave_view(state);}
    let mut agent_view=crate::native_reviewed_agent_web::chat_view(state,&session_id);
    let snapshot = snapshot_http_session(&state.nero_home, &session_id).map_err(scope_status)?;
    if let Some(crate::reviewed_agent_ui::AgentView::SkillReview{review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::skill_review_matches(state,&session_id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ProjectContextReview{review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::project_context_review_matches(state,&session_id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::MemoryContextReview{review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::memory_context_review_matches(state,&session_id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::HistoryReview{review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::history_review_matches(state,&session_id,&review.id,&snapshot){agent_view=None;}
    }
    #[cfg(unix)]
    if let Some(crate::reviewed_agent_ui::AgentView::ProfileHistoryReview{review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::profile_history_review_matches(state,&session_id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::SelectedFilesScopeReview{review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::selected_files_scope_matches(state,&session_id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::SelectedFilesToolReview{id,review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::selected_files_tool_matches(state,&session_id,id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedSkillPatchScopeReview{review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::skill_patch_scope_matches(state,&session_id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedSkillPatchReview{id,review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::skill_patch_review_matches(state,&session_id,id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedSkillCreateScopeReview{review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::skill_create_scope_matches(state,&session_id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedSkillCreateReview{id,review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::skill_create_review_matches(state,&session_id,id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedScopeReview{review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::scoped_review_matches(state,&session_id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedToolReview{id,review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::scoped_tool_review_matches(state,&session_id,id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedMemoryWriteReview{id,review,..})=&agent_view{
        if !crate::native_reviewed_agent_web::scoped_memory_write_review_matches(state,&session_id,id,&review.id,&snapshot){agent_view=None;}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::Saved{id,..})=&agent_view{
        if !crate::native_reviewed_agent_web::saved_matches(state,&session_id,id,&snapshot){
            agent_view=Some(crate::reviewed_agent_ui::AgentView::Failed{id:id.clone()});
        }
    }
    let (conn, identity) = open_existing_http_db(&state.nero_home, false).map_err(scope_status)?;
    if identity != snapshot.identity {
        return Err(StatusCode::CONFLICT);
    }
    crate::native_utc_web::leave_view(state);
    crate::native_project_text::leave_view(state);
    crate::native_model_setup_web::leave_view(state);
    let mut sessions = sessions(&conn, None)?;
    let selected = Session {
        id: session_id.clone(),
        title: snapshot
            .title
            .as_deref()
            .unwrap_or("New chat")
            .chars()
            .take(200)
            .collect(),
    };
    if !sessions.iter().any(|s|s.id==selected.id) {
        sessions.insert(0,selected.clone());sessions.truncate(100);
    }
    let messages = native_chat::visible(&snapshot);
    use nero_config::local_model_setup::ConversationMode;
    let mode=crate::native_reviewed_agent_web::conversation_mode(state);
    let composer = if agent_view.is_some()||!crate::native_reviewed_agent_web::text_mode_allowed(state) {None}else{
        state.native_text.as_ref().ok()
            .and_then(|context| native_chat::composer(context, &session_id, &snapshot))
    };
    let review = state.native_approvals.review(&state.nero_home, &session_id);
    let files = match files { Some(view)=>view, None=>state.native_files.lock().map_err(|_|StatusCode::SERVICE_UNAVAILABLE)?.begin(native_files::Scope::from_selected(state,session_id.clone(),requested.clone(),active).map_err(|_|StatusCode::CONFLICT)?), };
    let tasks=match tasks { Some(view)=>view,None=>state.native_tasks.lock().map_err(|_|StatusCode::SERVICE_UNAVAILABLE)?.begin(&state.nero_home,&session_id,requested.clone(),active).map_err(|_|StatusCode::CONFLICT)? };
    let mut data=summary(state);
    data.reviewed_agent_available=!show_settings&&review.is_none()&&crate::native_reviewed_agent_web::on_demand_available(state);
    data.agent_default=mode==ConversationMode::AgentDefault;
    data.memory_receipt=crate::native_reviewed_agent_web::memory_receipt(state);
    data.skill_receipt=crate::native_reviewed_agent_web::skill_receipt(state);
    data.skill_patch_receipt=crate::native_reviewed_agent_web::skill_patch_receipt(state);
    let receipt_confirms_chat=data.memory_receipt.as_ref().is_some_and(|r|r.chat_saved)
        ||data.skill_receipt.as_ref().is_some_and(|r|r.chat_saved)
        ||data.skill_patch_receipt.as_ref().is_some_and(|r|r.chat_saved);
    if receipt_confirms_chat{
        require_current_chat_snapshot(&state.nero_home,&session_id,&snapshot)?;
    }
    // A held patch intentionally stops after publication instead of replaying
    // a stale source artifact; the exact receipt, not a generic chat-failure
    // card, is the primary result.
    if data.skill_patch_receipt.as_ref().is_some_and(|r|matches!(&agent_view,Some(crate::reviewed_agent_ui::AgentView::Failed{id}) if id==&r.id)){
        agent_view=None;
    }
    if data.agent_default&&matches!(&agent_view,None|Some(crate::reviewed_agent_ui::AgentView::Saved{..})){
        if !show_settings&&review.is_none()&&data.memory_receipt.is_none()&&data.skill_receipt.is_none()&&data.skill_patch_receipt.is_none(){
            data.default_agent_composer=crate::native_reviewed_agent_web::default_composer(state,&session_id,&snapshot);
            data.default_context_entry=crate::native_reviewed_agent_web::default_context_entry(state,&session_id,&snapshot);
        }
        if data.default_agent_composer.is_none(){
            data.conversation_block=Some(if data.skill_patch_receipt.is_some(){"Acknowledge the pending skill enhancement outcome before sending."}
                else if data.skill_receipt.is_some(){"Acknowledge the pending reusable skill outcome before sending."}
                else if data.memory_receipt.is_some(){"Acknowledge the pending memory outcome before sending."}
                else if nero_config::local_model_setup::stale_history_preference(&state.nero_home)||nero_config::local_model_setup::history_mode_status(&state.nero_home).is_none(){"Reviewed history needs review. Review its stale setting in Settings. Prior history will not be silently omitted."}
                else if data.profile_policy_present{"Reviewed profile context or remembered selection needs review. Open Agent context in Settings. No text-only fallback."}
                else{"The selected Agent composer is unavailable. Return to this conversation or review its settings. No text-only fallback."});
        }
        // Saved is a terminal receipt; the default path must never expose
        // the old OnDemand context/form or an ordinary text-send ticket.
        agent_view=None;
    }else if mode==ConversationMode::ReviewRequired{
        data.conversation_block=Some("Conversation default needs review or settings need restart. No message can be sent until the selected profile is reviewed. No text-only fallback.");
    }
    data.reviewed_agent_view=agent_view;
    if !show_settings&&review.is_none()&&data.memory_receipt.is_none()&&data.skill_receipt.is_none()&&data.skill_patch_receipt.is_none()&&data.reviewed_agent_view.is_none()
        &&(data.default_agent_composer.is_some()||composer.is_some()){
        data.model_picker=crate::native_model_setup_web::model_picker(state,&session_id,&snapshot,
            data.default_agent_composer.as_ref().map(|display|display.ticket.as_str()),composer.as_ref().map(|display|display.ticket.as_str()));
        data.restored_draft=crate::native_model_setup_web::draft_view(state,&session_id,&snapshot);
    }
    if let Some(crate::reviewed_agent_ui::AgentView::Ready{id,..}|crate::reviewed_agent_ui::AgentView::Saved{id,..})=&data.reviewed_agent_view{
        data.local_skill_candidates=crate::native_reviewed_agent_web::local_skill_projection(state,&session_id,id,&snapshot);
    }
    // Only a strict, currently admitted listener context exposes the separate
    // owner pilot link. GET rendering neither issues an intent nor calls a model.
    data.utc_pilot_available=!show_settings && crate::native_utc_web::available(state);
    data.utc_reply_available=!show_settings && crate::native_utc_reply_web::available(state);
    if review.is_none()&&data.reviewed_agent_view.is_none(){data.rename=Some(state.native_rename.lock().map_err(|_|StatusCode::SERVICE_UNAVAILABLE)?.begin(&state.nero_home,&session_id,&snapshot).map_err(scope_status)?);}else if let Ok(mut flow)=state.native_rename.lock(){flow.clear();}
    if show_settings {
        data.effective=Some(NativeSettings::load_web(&state.nero_home,&state.config));
        data.skill_compat=Some(match skill{Some(view)=>view,None=>state.native_skill_compat.lock().map_err(|_|StatusCode::SERVICE_UNAVAILABLE)?.begin(&state.nero_home,Some(&session_id),requested.clone(),active).map_err(scope_status)?});
        let current=snapshot_http_session(&state.nero_home,&session_id).map_err(scope_status)?;
        if current.identity!=snapshot.identity || current.revision!=snapshot.revision{return Err(StatusCode::CONFLICT);}
    }
    let rendered=view::render_chat_with_panels_artifact(
        &sessions,
        &selected,
        &messages,
        &requested,
        active,
        &data,
        composer.as_ref(),
        review.as_ref(),
        Some(&files),
        Some(&tasks),
        artifact,
    );
    if let Some(draft)=&data.restored_draft{
        if !crate::native_model_setup_web::draft_current(state,&session_id,&snapshot,draft){return Err(StatusCode::CONFLICT);}
    }
    if let Some(picker)=&data.model_picker{
        if !crate::native_model_setup_web::model_picker_current(state,&session_id,&snapshot,picker){return Err(StatusCode::CONFLICT);}
    }
    if let Some(ticket)=&data.default_context_entry{
        if !crate::native_reviewed_agent_web::default_context_entry_current(state,&session_id,ticket,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(display)=&data.default_agent_composer{
        if !crate::native_reviewed_agent_web::default_composer_current(state,&session_id,&display.ticket,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let (Some(expected),Some(crate::reviewed_agent_ui::AgentView::Ready{id,..}|crate::reviewed_agent_ui::AgentView::Saved{id,..}))=(&data.local_skill_candidates,&data.reviewed_agent_view){
        if crate::native_reviewed_agent_web::local_skill_projection(state,&session_id,id,&snapshot).as_ref()!=Some(expected){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ProjectContextReview{review,..})=&data.reviewed_agent_view {
        if !crate::native_reviewed_agent_web::project_context_review_matches(state,&session_id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::MemoryContextReview{review,..})=&data.reviewed_agent_view {
        if !crate::native_reviewed_agent_web::memory_context_review_matches(state,&session_id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    #[cfg(unix)]
    if let Some(crate::reviewed_agent_ui::AgentView::ProfileHistoryReview{review,..})=&data.reviewed_agent_view{
        if !crate::native_reviewed_agent_web::profile_history_review_matches(state,&session_id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::HistoryReview{review,..})=&data.reviewed_agent_view {
        if !crate::native_reviewed_agent_web::history_review_matches(state,&session_id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::SelectedFilesScopeReview{review,..})=&data.reviewed_agent_view{
        if !crate::native_reviewed_agent_web::selected_files_scope_matches(state,&session_id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::SelectedFilesToolReview{id,review,..})=&data.reviewed_agent_view{
        if !crate::native_reviewed_agent_web::selected_files_tool_matches(state,&session_id,id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedSkillPatchScopeReview{review,..})=&data.reviewed_agent_view{
        if !crate::native_reviewed_agent_web::skill_patch_scope_matches(state,&session_id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedSkillPatchReview{id,review,..})=&data.reviewed_agent_view{
        if !crate::native_reviewed_agent_web::skill_patch_review_matches(state,&session_id,id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedSkillCreateScopeReview{review,..})=&data.reviewed_agent_view{
        if !crate::native_reviewed_agent_web::skill_create_scope_matches(state,&session_id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedSkillCreateReview{id,review,..})=&data.reviewed_agent_view{
        if !crate::native_reviewed_agent_web::skill_create_review_matches(state,&session_id,id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedScopeReview{review,..})=&data.reviewed_agent_view{
        if !crate::native_reviewed_agent_web::scoped_review_matches(state,&session_id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedToolReview{id,review,..})=&data.reviewed_agent_view{
        if !crate::native_reviewed_agent_web::scoped_tool_review_matches(state,&session_id,id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(crate::reviewed_agent_ui::AgentView::ScopedMemoryWriteReview{id,review,..})=&data.reviewed_agent_view{
        if !crate::native_reviewed_agent_web::scoped_memory_write_review_matches(state,&session_id,id,&review.id,&snapshot){return Err(StatusCode::CONFLICT);}
    }
    if let Some(expected)=&data.memory_receipt{
        if crate::native_reviewed_agent_web::memory_receipt(state).as_ref()!=Some(expected){return Err(StatusCode::CONFLICT);}
    }
    if let Some(expected)=&data.skill_receipt{
        if crate::native_reviewed_agent_web::skill_receipt(state).as_ref()!=Some(expected){return Err(StatusCode::CONFLICT);}
    }
    if let Some(expected)=&data.skill_patch_receipt{
        if crate::native_reviewed_agent_web::skill_patch_receipt(state).as_ref()!=Some(expected){return Err(StatusCode::CONFLICT);}
    }
    // Recheck after rendering and after receipt polling. No receipt is
    // consumed on conflict; refresh obtains the coherent committed transcript.
    if receipt_confirms_chat{
        require_current_chat_snapshot(&state.nero_home,&session_id,&snapshot)?;
    }
    Ok(Html(rendered))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillLoadForm{skill_token:String}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillSelectForm{skill_token:String,name:String}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillDescriptionForm{description_token:String}
fn clear_other_panels(state:&HttpServerState){
    clear_files(state);clear_tasks(state);if let Ok(mut flow)=state.native_rename.lock(){flow.clear();}
}
fn render_skill_page(state:&HttpServerState,session:Option<String>,tabs:Vec<i64>,active:Option<i64>,skill:native_skill_compat::SkillView)->Response{
    let result=if let Some(id)=session{render_chat_page(state,id,tabs,active,None,None,true,Some(skill))}else{render_settings_page(state,Some(skill),view::SettingsCategory::Memory,false)};
    match result{Ok(html)=>html.into_response(),Err(status)=>(status,"Selected settings view unavailable.").into_response()}
}
fn skill_load(state:&HttpServerState,session:Option<String>,form:SkillLoadForm)->Response{
    clear_other_panels(state);
    let result=state.native_skill_compat.lock().map_err(|_|ScopeError::Unavailable).and_then(|mut flow|flow.load(&state.nero_home,session.as_deref(),&form.skill_token,&state.config));
    match result{
        Ok((tabs,active,view))=>render_skill_page(state,session,tabs,active,view),
        Err(err)=>(scope_status(err),"Skill compatibility selection unavailable or expired.").into_response(),
    }
}
async fn skill_select(state:&HttpServerState,session:Option<String>,form:SkillSelectForm)->Response{
    clear_other_panels(state);
    let result=state.native_skill_compat.lock().map_err(|_|ScopeError::Unavailable).and_then(|mut flow|flow.take_selection(&state.nero_home,session.as_deref(),&form.skill_token));
    let (selection,tabs,active,generation)=match result{Ok(value)=>value,Err(err)=>return(scope_status(err),"Skill selection unavailable or expired.").into_response()};
    let reviewed=native_skill_compat::review_web(selection,&state.nero_home,session.as_deref(),&form.name,&state.config).await;
    let result=reviewed.and_then(|reviewed|state.native_skill_compat.lock().map_err(|_|ScopeError::Unavailable)?
        .finish_selection(generation,tabs.clone(),active,reviewed));
    match result{
        Ok(view)=>render_skill_page(state,session,tabs,active,view),
        Err(err)=>(scope_status(err),"Selected local skill metadata unavailable or not permitted.").into_response()
    }
}
async fn skill_description(state:&HttpServerState,session:Option<String>,form:SkillDescriptionForm)->Response{
    clear_other_panels(state);
    let result=state.native_skill_compat.lock().map_err(|_|ScopeError::Unavailable)
        .and_then(|mut flow|flow.take_description(&state.nero_home,session.as_deref(),&form.description_token));
    let (selection,report,tabs,active,generation)=match result{
        Ok(value)=>value,
        Err(err)=>return (scope_status(err),"Selected description review unavailable or expired.").into_response(),
    };
    let description=native_skill_compat::review_description_web(selection,&state.nero_home,session.as_deref(),&state.config).await;
    if !state.native_skill_compat.lock().is_ok_and(|flow|flow.current(generation)){
        return (StatusCode::CONFLICT,"Selected settings view changed.").into_response();
    }
    match description{
        Ok(description)=>render_skill_page(state,session,tabs,active,native_skill_compat::SkillView::Report{
            report,description:native_skill_compat::DescriptionView::Reviewed(description),
        }),
        Err(err)=>(scope_status(err),"Selected description unavailable or not permitted.").into_response(),
    }
}
async fn settings_skill_load(State(state):State<HttpServerState>,Form(form):Form<SkillLoadForm>)->Response{skill_load(&state,None,form)}
async fn settings_skill_select(State(state):State<HttpServerState>,Form(form):Form<SkillSelectForm>)->Response{skill_select(&state,None,form).await}
async fn chat_skill_load(State(state):State<HttpServerState>,Path(id):Path<String>,Form(form):Form<SkillLoadForm>)->Response{skill_load(&state,Some(id),form)}
async fn chat_skill_select(State(state):State<HttpServerState>,Path(id):Path<String>,Form(form):Form<SkillSelectForm>)->Response{skill_select(&state,Some(id),form).await}
async fn settings_skill_description(State(state):State<HttpServerState>,Form(form):Form<SkillDescriptionForm>)->Response{skill_description(&state,None,form).await}
async fn chat_skill_description(State(state):State<HttpServerState>,Path(id):Path<String>,Form(form):Form<SkillDescriptionForm>)->Response{skill_description(&state,Some(id),form).await}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameForm{rename_ticket:String,title:String,tabs:Option<String>,active:Option<i64>}
async fn rename_chat(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<RenameForm>)->Response{
    let _mutation=match crate::native_mode_admission::reserve_non_skill_dispatch(&state){Ok(lease)=>lease,Err(response)=>return response};
    clear_files(&state);clear_tasks(&state);clear_skill(&state);
    if !view::valid_session_id(&session){clear_panels(&state);return (StatusCode::BAD_REQUEST,"Rename scope not accepted.").into_response();}
    if !crate::native_reviewed_agent_web::ordinary_allowed(&state){return (StatusCode::CONFLICT,"Exit Agent mode before renaming.").into_response();}
    if state.native_approvals.review(&state.nero_home,&session).is_some(){clear_panels(&state);return (StatusCode::CONFLICT,"Resolve pending review before renaming.").into_response();}
    let query=ChatQuery{tabs:form.tabs,active:form.active};
    let requested=match requested_tabs(&query){Ok(ids)=>ids,Err(status)=>{clear_panels(&state);return(status,"Preview state was not accepted.").into_response();}};
    let result=state.native_rename.lock().map_err(|_|ScopeError::Unavailable).and_then(|mut flow|flow.confirm(&state.nero_home,&session,&form.rename_ticket,&form.title));
    match result{
        Ok(snapshot)=>{
            let href=view::PreviewTabs::resolve(&native_chat::visible(&snapshot),&requested,query.active).href(&session);
            Redirect::to(&href).into_response()
        }
        Err(err)=>(scope_status(err),"Rename expired, changed or was not accepted. No title change was saved. Reopen the conversation.").into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilesForm { token: String }

enum FilesAction { Choose, Review, Confirm }

fn files_step(state:&HttpServerState,session:&str,form:FilesForm,action:FilesAction) -> Response {
    clear_tasks(state);clear_skill(state);
    if !view::valid_session_id(session) || uuid::Uuid::parse_str(&form.token).is_err() {
        clear_panels(state);
        return (StatusCode::BAD_REQUEST,"Review request not accepted.").into_response();
    }
    let Ok(mut flow) = state.native_files.lock() else {
        return (StatusCode::SERVICE_UNAVAILABLE,"File review unavailable.").into_response();
    };
    let result=match action {
        FilesAction::Choose => flow.choose(state,session,&form.token),
        FilesAction::Review => flow.review(state,session,&form.token),
        FilesAction::Confirm => flow.confirm(state,session,&form.token),
    };

    drop(flow);
    match result {
        Ok((scope,files)) => match render_chat_page(state,scope.session,scope.tabs,scope.active,Some(files),None,false,None) {
            Ok(html)=>html.into_response(),
            Err(status)=>{clear_panels(state);(status,"Selected conversation unavailable.").into_response()}
        },
        Err(_) => (StatusCode::CONFLICT,"Review expired, changed or unavailable. No file access granted. Return to the conversation.").into_response(),
    }
}
async fn choose_files(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<FilesForm>)->Response {
    files_step(&state,&session,form,FilesAction::Choose)
}
async fn review_files(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<FilesForm>)->Response {
    files_step(&state,&session,form,FilesAction::Review)
}
async fn confirm_files(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<FilesForm>)->Response {
    files_step(&state,&session,form,FilesAction::Confirm)
}

fn tasks_step(state:&HttpServerState, session:&str, form:FilesForm, choose:bool)->Response {
    clear_files(state);clear_skill(state);
    if !view::valid_session_id(session) || uuid::Uuid::parse_str(&form.token).is_err() {
        clear_panels(state);
        return (StatusCode::BAD_REQUEST,"Project selection not accepted.").into_response();
    }
    let Ok(mut flow)=state.native_tasks.lock() else {return (StatusCode::SERVICE_UNAVAILABLE,"Project tasks unavailable.").into_response();};
    let result=if choose {flow.choose(&state.nero_home,session,&form.token)} else {flow.select(&state.nero_home,session,&form.token)};
    drop(flow);
    match result {
        Ok((tabs,active,tasks))=>match render_chat_page(state,session.into(),tabs,active,None,Some(tasks),false,None) {
            Ok(html)=>html.into_response(),
            Err(status)=>{clear_panels(state);(status,"Selected conversation unavailable.").into_response()}
        },
        Err(_)=>(StatusCode::CONFLICT,"Project selection expired, changed or unavailable. Return to the conversation.").into_response(),
    }
}
async fn choose_tasks(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<FilesForm>)->Response {
    tasks_step(&state,&session,form,true)
}
async fn select_tasks(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<FilesForm>)->Response {
    tasks_step(&state,&session,form,false)
}


#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalForm {
    review_id: String,
    decision: String,
    tabs: Option<String>,
    active: Option<i64>,
}
async fn decide_approval(
    State(state): State<HttpServerState>,
    Path(session_id): Path<String>,
    Form(form): Form<ApprovalForm>,
) -> Response {
    clear_panels(&state);
    if !view::valid_session_id(&session_id) {
        return (StatusCode::BAD_REQUEST, "Review scope was not accepted.").into_response();
    }
    let snapshot = match snapshot_http_session(&state.nero_home, &session_id) {
        Ok(snapshot) => snapshot,
        Err(err) => return (scope_status(err), "Review scope is unavailable.").into_response(),
    };
    let query = ChatQuery {
        tabs: form.tabs,
        active: form.active,
    };
    let requested = match requested_tabs(&query) {
        Ok(ids) => ids,
        Err(status) => return (status, "Preview state was not accepted.").into_response(),
    };
    let decision = match form.decision.as_str() {
        "approve" => ReviewDecision::Approve,
        "deny" => ReviewDecision::Deny,
        _ => return (StatusCode::BAD_REQUEST, "Review decision was not accepted.").into_response(),
    };
    // Legacy generic approval cannot authorize a retained skill operation.
    // Exact denial remains possible and is serialized with mode admission.
    let _approve_lease=if decision==ReviewDecision::Approve{
        match crate::native_mode_admission::reserve_non_skill_dispatch(&state){Ok(lease)=>Some(lease),Err(response)=>return response}
    }else{None};
    let _deny_admission=if decision==ReviewDecision::Deny{
        match crate::native_mode_admission::lock(&state){Ok(guard)=>Some(guard),Err(response)=>return response}
    }else{None};
    if !state
        .native_approvals
        .decide(&state.nero_home, &session_id, &form.review_id, decision)
    {
        return (
            StatusCode::CONFLICT,
            "Review expired, changed, or was not accepted. No approval was granted.",
        )
            .into_response();
    }
    let href =
        view::PreviewTabs::resolve(&native_chat::visible(&snapshot), &requested, query.active)
            .href(&session_id);
    Redirect::to(&format!("{href}#native-review")).into_response()
}

async fn send_chat(
    State(state): State<HttpServerState>,
    Path(session_id): Path<String>,
    Form(form): Form<native_chat::SendForm>,
) -> Response {
    clear_panels(&state);
    if !view::valid_session_id(&session_id) {
        return (
            StatusCode::BAD_REQUEST,
            "Native conversation was not accepted.",
        )
            .into_response();
    }
    if state
        .native_approvals
        .review(&state.nero_home, &session_id)
        .is_some()
    {
        return (
            StatusCode::CONFLICT,
            "Resolve the pending review before sending text.",
        )
            .into_response();
    }
    if crate::native_model_setup_web::restart_required(&state){
        return (StatusCode::CONFLICT,"Local model settings need a server restart before sending. No message sent.").into_response();
    }
    if !crate::native_reviewed_agent_web::text_mode_allowed(&state){
        if let Err(error)=native_chat::profile_stamp(&state.nero_home){return (error.status,error.message).into_response();}
        return (StatusCode::CONFLICT,"The selected conversation default does not admit text-only sending. No message sent.").into_response();
    }
    if !crate::native_reviewed_agent_web::ordinary_allowed(&state){
        return (StatusCode::CONFLICT,"Finish or exit Agent mode before sending another text message.").into_response();
    }
    // Validate and later resolve preview IDs, but never let them choose input
    // context or model destination. Existing tabs can survive a saved turn.
    let query = ChatQuery {
        tabs: form.tabs.clone(),
        active: form.active,
    };
    let requested = match requested_tabs(&query) {
        Ok(ids) => ids,
        Err(status) => return (status, "Preview state was not accepted.").into_response(),
    };
    let context = match state.native_text.as_ref() {
        Ok(context) => context,
        Err(failure) => return (failure.status, failure.message).into_response(),
    };
    // Retain the listener reservation from before the actual claim until
    // the submission future ends, including cancellation. Recheck after
    // admission: a settings change or Agent selection earlier in this
    // request cannot silently fall back to ordinary text.
    let _dispatch=match crate::native_mode_admission::reserve_non_skill_dispatch(&state){
        Ok(lease)=>lease,Err(response)=>return response,
    };
    if crate::native_model_setup_web::restart_required(&state)
        ||!crate::native_reviewed_agent_web::text_mode_allowed(&state)
        ||!crate::native_reviewed_agent_web::ordinary_allowed(&state)
        ||state.native_approvals.review(&state.nero_home,&session_id).is_some(){
        return (StatusCode::CONFLICT,"Native conversation changed or another operation is active. No message sent.").into_response();
    }
    let before=snapshot_http_session(&state.nero_home,&session_id).ok();
    match native_chat::submit(context, &session_id, &form).await {
        Ok(()) => {
            if let Some(snapshot)=&before{crate::native_model_setup_web::retire_sent_draft(&state,&session_id,snapshot);}
            let href = snapshot_http_session(&state.nero_home, &session_id)
                .ok()
                .map(|snapshot| {
                    view::PreviewTabs::resolve(
                        &native_chat::visible(&snapshot),
                        &requested,
                        query.active,
                    )
                    .href(&session_id)
                })
                .unwrap_or_else(|| format!("/native/chat/{session_id}"));
            Redirect::to(&href).into_response()
        }
        Err(failure) => {
            let body = format!(
                r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Nero conversation</title></head><body><h1>Message not saved</h1><p>{}</p><p><a href="/native/chat/{}">Return to conversation</a></p></body></html>"#,
                view::escape(failure.message),
                view::escape(&session_id)
            );
            (failure.status, Html(body)).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn confirmed_chat_receipt_rejects_precommit_transcript_snapshot(){
        use nero_agent::session_scope::{initialize_http_db,append_http_turn};
        let fixture=tempfile::tempdir().unwrap();
        let home=fixture.path().canonicalize().unwrap();
        initialize_http_db(&home).unwrap();
        create_http_session(&home,"owned","Selected fixture",None).unwrap();
        let precommit=snapshot_http_session(&home,"owned").unwrap();
        assert!(require_current_chat_snapshot(&home,"owned",&precommit).is_ok());
        // Deterministically commit between capturing messages and joining
        // the worker receipt (the race in the actual browser fixture).
        append_http_turn(&home,"owned",&precommit.identity,&precommit.revision,
            "Synthetic question","Synthetic committed reply",None).unwrap();
        assert_eq!(require_current_chat_snapshot(&home,"owned",&precommit),Err(StatusCode::CONFLICT));
        assert!(precommit.messages.is_empty());
        let committed=snapshot_http_session(&home,"owned").unwrap();
        assert_eq!(committed.messages.len(),2);
        assert_eq!(committed.messages[1].content.as_deref(),Some("Synthetic committed reply"));
        assert!(require_current_chat_snapshot(&home,"owned",&committed).is_ok());
    }
    #[test]
    fn tab_query_bounds() {
        assert!(requested_tabs(&ChatQuery {
            tabs: Some("1,2".into()),
            active: Some(2)
        })
        .is_ok());
        for text in [
            "",
            "1,-2",
            "1,no",
            "1,",
            "0",
            "1,2,3,4,5,6,7,8,9",
            "9223372036854775808",
        ] {
            assert!(
                requested_tabs(&ChatQuery {
                    tabs: Some(text.into()),
                    active: None
                })
                .is_err(),
                "{text}"
            );
        }
    }
    #[test]
    fn hosts_fail_closed() {
        for host in ["localhost:8080", "127.0.0.1:8080", "[::1]:8080"] {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
            assert!(verified_host(&h).is_some(), "{host}");
        }
        for host in [
            "evil.example",
            "localhost.evil.example",
            "localhost@evil.example",
            "localhost/path",
            "localhost:",
        ] {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
            assert!(verified_host(&h).is_none(), "{host}");
        }
    }
}

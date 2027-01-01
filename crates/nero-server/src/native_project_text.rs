//! Dedicated local owner project text viewer. Explicit registered project,
//! approved metadata inventory, and separate exact one-use file review. Content
//! never reaches a model, history, model tool registry, logs or persistent cache.
use crate::{
    native_files::Scope,
    native_workspace::{escape, valid_session_id, THEME},
    HttpServerState,
};
use axum::{
    extract::{Form, Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Router,
};
use nero_config::project_registry::{
    ProjectEntryKind, ProjectInventory, ProjectInventoryReview, ProjectStatus, ProjectStore,
    ProjectTextReview, MAX_PROJECT_TEXT_BYTES,
};
use serde::Deserialize;
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(60);
fn token() -> String {
    uuid::Uuid::new_v4().to_string()
}
enum Phase {
    Project(Vec<(String, String)>),
    Inventory(String, ProjectInventoryReview),
    File(Vec<(String, String)>, ProjectInventory),
    Read(String, ProjectTextReview),
}
struct Pending {
    scope: Scope,
    deadline: Instant,
    phase: Phase,
}
#[derive(Default)]
pub(crate) struct Flow {
    pending: Option<Pending>,
}

pub(crate) fn leave_view(state: &HttpServerState) {
    if let Ok(mut flow) = state.native_project_text.lock() {
        flow.pending = None;
    }
}
pub(crate) fn router() -> Router<HttpServerState> {
    Router::new()
        .route("/native/chat/{session}/project-text", get(page))
        .route("/native/chat/{session}/project-text/step", post(advance))
}
fn unavailable() -> Response {
    (
        StatusCode::CONFLICT,
        "Project text review expired, changed, or was not accepted. No content displayed.",
    )
        .into_response()
}
fn frame(session: &str, inner: &str) -> Html<String> {
    Html(format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Nero · Project text</title><style>{THEME} pre{{white-space:pre-wrap;overflow-wrap:anywhere;max-height:65vh;overflow:auto}}</style></head><body><main class="utc-pilot-page"><header class="utc-pilot-header"><strong>Nero</strong><a href="/native/chat/{}">Back to conversation (close review)</a></header><h1>Review project text</h1><p>Local owner-only view of one reviewed immediate plain-text file (at most 32 KiB). No model request, execution, file change or conversation history. Obvious sensitive names and high-confidence credentials are rejected, not a guarantee of secret-free text.</p><section class="card utc-pilot-card">{inner}</section></main></body></html>"#,
        escape(session)
    ))
}
fn button(session: &str, id: &str, label: &str) -> String {
    format!(
        r#"<form method="post" action="/native/chat/{}/project-text/step"><button type="submit" name="token" value="{}">{}</button></form>"#,
        escape(session),
        escape(id),
        escape(label)
    )
}
async fn page(State(state): State<HttpServerState>, Path(session): Path<String>,Query(query):Query<crate::native_web::ChatQuery>) -> Response {
    if !valid_session_id(&session) {
        return unavailable();
    }
    crate::native_reviewed_agent_web::leave_view(&state);
    crate::native_utc_web::leave_view(&state);
    crate::native_web::clear_panels(&state);
    let Ok(tabs)=crate::native_web::requested_tabs(&query)else{return unavailable();};
    let scope = match Scope::from_selected(&state, session.clone(), tabs, query.active) {
        Ok(s) => s,
        Err(_) => return unavailable(),
    };
    let projects = match ProjectStore::open(&state.nero_home).and_then(|s| s.list()) {
        Ok(p) => p,
        Err(_) => return unavailable(),
    };
    let mut choices = Vec::new();
    let mut html = "<h2>Select a registered project</h2>".to_owned();
    for p in projects
        .into_iter()
        .filter(|p| p.status == ProjectStatus::Ready)
    {
        let id = token();
        html.push_str(&button(&session, &id, &format!("{} ({})", p.name, p.id)));
        choices.push((id, p.id));
    }
    if choices.is_empty() {
        html.push_str("<p>No ready registered projects.</p>");
    }
    if scope.validate(&state).is_err() {
        return unavailable();
    }
    let Ok(mut flow) = state.native_project_text.lock() else {
        return unavailable();
    };
    flow.pending = Some(Pending {
        scope,
        deadline: Instant::now() + TTL,
        phase: Phase::Project(choices),
    });
    frame(&session, &html).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StepForm {
    token: String,
}
async fn advance(
    State(state): State<HttpServerState>,
    Path(session): Path<String>,
    Form(form): Form<StepForm>,
) -> Response {
    if !valid_session_id(&session)
        || form.token.len() != 36
        || uuid::Uuid::parse_str(&form.token).is_err()
    {
        return unavailable();
    }
    let Ok(mut flow) = state.native_project_text.lock() else {
        return unavailable();
    };
    let Some(pending) = flow.pending.take() else {
        return unavailable();
    };
    if pending.deadline <= Instant::now()
        || pending.scope.session != session
        || pending.scope.validate(&state).is_err()
    {
        return unavailable();
    }
    let store = match ProjectStore::open(&state.nero_home) {
        Ok(s) => s,
        Err(_) => return unavailable(),
    };
    let (next, html) = match pending.phase {
        Phase::Project(choices) => {
            let Some((_, project)) = choices.into_iter().find(|(id, _)| id == &form.token) else {
                return unavailable();
            };
            let review = match store.review_inventory(&project) {
                Ok(r) => r,
                Err(_) => return unavailable(),
            };
            let id = token();
            let html = format!(
                "<h2>Review metadata inventory</h2><p>Project: {}<br>Folder: {}</p>{}",
                escape(review.project_id()),
                escape(&review.path().to_string_lossy()),
                button(&session, &id, "Approve immediate metadata inventory")
            );
            (Some(Phase::Inventory(id, review)), html)
        }
        Phase::Inventory(id, review) => {
            if id != form.token {
                return unavailable();
            }
            let inventory = match store.inventory_reviewed(review) {
                Ok(i) => i,
                Err(_) => return unavailable(),
            };
            let entries = match store.inventory_entries(&inventory) {
                Ok(e) => e,
                Err(_) => return unavailable(),
            };
            let mut choices = Vec::new();
            let mut html = "<h2>Select one file for separate read review</h2><p>Only eligible bounded plain-text files can be read; unsupported entries will be refused.</p>".to_owned();
            for entry in entries.iter().filter(|e| e.kind == ProjectEntryKind::File) {
                let id = token();
                html.push_str(&button(&session, &id, &entry.name));
                choices.push((id, entry.name.clone()));
            }
            if choices.is_empty() {
                html.push_str("<p>No immediate regular files available.</p>");
            }
            (Some(Phase::File(choices, inventory)), html)
        }
        Phase::File(choices, inventory) => {
            let Some((_, name)) = choices.into_iter().find(|(id, _)| id == &form.token) else {
                return unavailable();
            };
            let review = match store.review_text(inventory, &name) {
                Ok(r) => r,
                Err(_) => return unavailable(),
            };
            let id = token();
            let html = format!("<h2>Confirm exact local text read</h2><p>Conversation: {}<br>Project: {}<br>Folder: {}<br>File: {}<br>Bytes: {} (maximum {})</p><p>One-use review; file identity, size and timestamps will be checked again. No file content has been read.</p>{}", escape(&session), escape(review.project_id()), escape(&review.folder().to_string_lossy()), escape(review.name()), review.bytes(), MAX_PROJECT_TEXT_BYTES, button(&session, &id, "Approve this file read"));
            (Some(Phase::Read(id, review)), html)
        }
        Phase::Read(id, review) => {
            if id != form.token {
                return unavailable();
            }
            let artifact=match store.read_reviewed_artifact(review){Ok(a)=>a,Err(_)=>return unavailable()};
            if pending.deadline<=Instant::now()||pending.scope.validate(&state).is_err(){return unavailable();}
            // No bytes are retained in listener state. The one-shot POST
            // result renders the actual conversation/dock, and all later
            // navigation closes this artifact until separately reviewed.
            drop(flow);
            return match crate::native_web::render_reviewed_artifact(&state,&pending.scope,&artifact,pending.deadline){
                Ok(html)=>html.into_response(),Err(_)=>unavailable()
            };

        }
    };
    if pending.deadline <= Instant::now() || pending.scope.validate(&state).is_err() {
        return unavailable();
    }
    if let Some(phase) = next {
        flow.pending = Some(Pending {
            scope: pending.scope,
            deadline: pending.deadline,
            phase,
        });
    }
    frame(&session, &html).into_response()
}

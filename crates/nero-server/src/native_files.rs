//! One active, owner-local, in-memory Files review flow per server profile.
//! Every action requires a server-issued opaque token, selected conversation,
//! and existing local-origin boundary. No caller path or profile field.
use std::time::{Duration, Instant};

use nero_agent::project_files::{FilesReview, ProjectFilesPanel};
use nero_config::project_registry::{ProjectStatus, ProjectStore};
use uuid::Uuid;

use crate::native_workspace::{FilesChoice, FilesView};
use crate::HttpServerState;

#[derive(Clone)]
pub(crate) struct Scope {
    pub session: String,
    pub tabs: Vec<i64>,
    pub active: Option<i64>,
    binding: Binding,
}
#[derive(Clone, PartialEq, Eq)]
struct Binding {
    db: nero_agent::session_scope::SessionDbIdentity,
    rowid: i64,
    created_at: String,
}
impl Scope {
    pub fn from_selected(
        state: &HttpServerState,
        session: String,
        tabs: Vec<i64>,
        active: Option<i64>,
    ) -> Result<Self, &'static str> {
        let binding = session_binding(state, &session)?;
        Ok(Self {
            session,
            tabs,
            active,
            binding,
        })
    }
    pub(crate) fn validate(&self, state: &HttpServerState) -> Result<(), &'static str> {
        if session_binding(state, &self.session)? != self.binding {
            return Err("Selected conversation changed.");
        }
        Ok(())
    }
}
enum Phase {
    Start(String),
    Choices(Vec<(String, String)>),
    Review {
        token: String,
        panel: ProjectFilesPanel,
        review: FilesReview,
    },
}
struct Pending {
    scope: Scope,
    expires: Instant,
    phase: Phase,
}

#[derive(Default)]
pub(crate) struct Flow {
    pending: Option<Pending>,
}
impl Flow {
    pub fn clear(&mut self) {
        self.pending = None;
    }
    pub fn begin(&mut self, scope: Scope) -> FilesView {
        let token = Uuid::new_v4().to_string();
        self.pending = Some(Pending {
            scope,
            expires: Instant::now() + Duration::from_secs(120),
            phase: Phase::Start(token.clone()),
        });
        FilesView::Start { token }
    }
    fn take(&mut self, session: &str) -> Result<Pending, &'static str> {
        let p = self.pending.take().ok_or("No pending review.")?;
        if p.expires <= Instant::now() || p.scope.session != session {
            return Err("Review expired or selection changed.");
        }
        Ok(p)
    }
    pub fn choose(
        &mut self,
        state: &HttpServerState,
        session: &str,
        token: &str,
    ) -> Result<(Scope, FilesView), &'static str> {
        let pending = self.take(session)?;
        let Phase::Start(expected) = pending.phase else {
            return Err("Review step not accepted.");
        };
        if expected != token {
            return Err("Review token not accepted.");
        }
        pending.scope.validate(state)?;
        let projects = ProjectStore::open(&state.nero_home)
            .and_then(|s| s.list())
            .map_err(|_| "Project registry unavailable.")?;
        let mut choices = Vec::new();
        let mut ids = Vec::new();
        for project in projects
            .into_iter()
            .filter(|p| p.status == ProjectStatus::Ready)
        {
            let token = Uuid::new_v4().to_string();
            ids.push((token.clone(), project.id.clone()));
            choices.push(FilesChoice {
                token,
                id: project.id,
                name: project.name,
            });
        }
        let scope = pending.scope;
        self.pending = Some(Pending {
            scope: scope.clone(),
            expires: Instant::now() + Duration::from_secs(120),
            phase: Phase::Choices(ids),
        });
        Ok((scope, FilesView::Choose { choices }))
    }
    pub fn review(
        &mut self,
        state: &HttpServerState,
        session: &str,
        token: &str,
    ) -> Result<(Scope, FilesView), &'static str> {
        let pending = self.take(session)?;
        let Phase::Choices(ids) = pending.phase else {
            return Err("Review step not accepted.");
        };
        let (_, project_id) = ids
            .into_iter()
            .find(|(candidate, _)| candidate == token)
            .ok_or("Review token not accepted.")?;
        pending.scope.validate(state)?;
        let mut panel = ProjectFilesPanel::new(state.nero_home.clone());
        panel.select(session.to_owned(), project_id);
        let review = panel
            .prepare_review()
            .map_err(|_| "Review selection unavailable.")?;
        let token = Uuid::new_v4().to_string();
        let view = FilesView::Review {
            token: token.clone(),
            session: review.session_id().to_owned(),
            project: review.project_id().to_owned(),
            folder: review.folder().to_string_lossy().into_owned(),
        };
        let scope = pending.scope;
        self.pending = Some(Pending {
            scope: scope.clone(),
            expires: Instant::now() + Duration::from_secs(120),
            phase: Phase::Review {
                token,
                panel,
                review,
            },
        });
        Ok((scope, view))
    }
    pub fn confirm(
        &mut self,
        state: &HttpServerState,
        session: &str,
        token: &str,
    ) -> Result<(Scope, FilesView), &'static str> {
        let pending = self.take(session)?;
        let Phase::Review {
            token: expected,
            mut panel,
            review,
        } = pending.phase
        else {
            return Err("Review step not accepted.");
        };
        if expected != token {
            return Err("Review token not accepted.");
        }
        pending.scope.validate(state)?;
        panel
            .show_reviewed(review)
            .map_err(|_| "Review expired or changed; no inventory displayed.")?;
        let entries = panel
            .current_entries()
            .map_err(|_| "Inventory changed; no inventory displayed.")?;
        // Only a single no-store rendered result. Never retain entries server-side.
        pending.scope.validate(state)?;
        panel.clear();
        Ok((pending.scope, FilesView::Entries { entries }))
    }
}

fn session_binding(state: &HttpServerState, session: &str) -> Result<Binding, &'static str> {
    use rusqlite::OptionalExtension;
    if !nero_agent::session_scope::valid_http_session_id(session) {
        return Err("Selected conversation unavailable.");
    }
    let (conn, db) = nero_agent::session_scope::open_existing_http_db(&state.nero_home, false)
        .map_err(|_| "Selected conversation store unavailable.")?;
    let row:Option<(i64,String)>=conn.query_row("SELECT rowid,created_at FROM sessions WHERE id=?1 AND platform=?2 AND length(created_at) BETWEEN 1 AND 128",rusqlite::params![session,nero_agent::session_scope::HTTP_PLATFORM],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|"Selected conversation store unavailable.")?;
    let (rowid, created_at) = row.ok_or("Selected conversation unavailable.")?;
    let (_, current) = nero_agent::session_scope::open_existing_http_db(&state.nero_home, false)
        .map_err(|_| "Selected conversation store unavailable.")?;
    if current != db {
        return Err("Selected conversation store changed.");
    }
    Ok(Binding {
        db,
        rowid,
        created_at,
    })
}

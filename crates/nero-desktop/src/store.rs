//! Desktop and native web share the same no-follow selected-profile session
//! ownership, bounded snapshot and atomic append primitives.
use nero_agent::session_scope::{
    create_http_session, initialize_http_db, open_existing_http_db, snapshot_http_session,
    HttpSessionSnapshot, ScopeError,
};
use nero_server::native_chat::{self, NativeTextContext};
use nero_server::native_search::{self, SearchHit};
use nero_server::native_workspace::{valid_session_id, Session, VisibleMessage};
use std::path::PathBuf;

#[derive(Clone)]
pub struct Store {
    home: PathBuf,
}
fn message(error: ScopeError) -> &'static str {
    match error {
        ScopeError::NotFound => "Native conversation not found.",
        ScopeError::Invalid => "Conversation ID or request was not accepted.",
        ScopeError::Conflict => {
            "Selected native conversation store changed. Refresh before retrying."
        }
        ScopeError::Unavailable => "Saved conversation store is unavailable.",
    }
}
impl Store {
    pub fn new(home: PathBuf) -> Self {
        Self { home }
    }
    pub(crate) fn home(&self) -> &std::path::Path {
        &self.home
    }
    pub fn text_context(&self) -> Option<NativeTextContext> {
        NativeTextContext::from_explicit_profile(self.home.clone()).ok()
    }
    pub fn recent(&self) -> Result<Vec<Session>, &'static str> {
        let (conn, _identity) = open_existing_http_db(&self.home, false).map_err(message)?;
        let mut st=conn.prepare(
            "SELECT id,substr(COALESCE(title,'New chat'),1,200) FROM sessions WHERE platform='http' ORDER BY updated_at DESC LIMIT 100"
        ).map_err(|_|"Saved conversation store is unavailable.")?;
        let rows = st
            .query_map([], |r| {
                Ok(Session {
                    id: r.get(0)?,
                    title: r.get(1)?,
                })
            })
            .map_err(|_| "Saved conversation store is unavailable.")?;
        let rows: Result<Vec<_>, _> = rows.collect();
        Ok(rows
            .map_err(|_| "Saved conversation store is unavailable.")?
            .into_iter()
            .filter(|s| valid_session_id(&s.id))
            .collect())
    }
    pub fn search(&self, query:&str)->Result<Vec<SearchHit>,&'static str> {
        native_search::search(&self.home,query).map_err(message)
    }
    pub fn open_search_hit(&self,hit:&SearchHit)->Result<(Session,Vec<VisibleMessage>,HttpSessionSnapshot),&'static str> {
        let (session,snapshot)=native_search::open_hit(&self.home,hit).map_err(message)?;
        let visible=native_chat::visible(&snapshot);
        Ok((session,visible,snapshot))
    }
    pub fn load_snapshot(
        &self,
        id: &str,
    ) -> Result<(Session, Vec<VisibleMessage>, HttpSessionSnapshot), &'static str> {
        let snapshot = snapshot_http_session(&self.home, id).map_err(message)?;
        let session = Session {
            id: id.to_owned(),
            title: snapshot
                .title
                .as_deref()
                .unwrap_or("New chat")
                .chars()
                .take(200)
                .collect(),
        };
        let visible = native_chat::visible(&snapshot);
        Ok((session, visible, snapshot))
    }
    pub fn load(&self, id: &str) -> Result<(Session, Vec<VisibleMessage>), &'static str> {
        self.load_snapshot(id).map(|(s, m, _)| (s, m))
    }
    /// Explicit New chat only; no model or tool request. Shared helper refuses
    /// unsafe profile paths and existing IDs instead of upserting a session.
    pub fn create_empty(&self) -> Result<String, &'static str> {
        initialize_http_db(&self.home).map_err(message)?;
        let id = uuid::Uuid::new_v4().to_string();
        create_http_session(&self.home, &id, "New chat", None).map_err(message)?;
        Ok(id)
    }
}

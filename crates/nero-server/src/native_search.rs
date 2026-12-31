//! Explicit owner-local title search. No message text, system prompts, raw
//! provider config, external filesystem traversal, or writes. Desktop opens
//! a hit through its opaque exact DB/session binding, not a caller-provided ID.
use crate::native_workspace::Session;
use nero_agent::session_scope::{
    open_existing_http_db, snapshot_http_session, valid_http_session_id, HttpSessionSnapshot,
    ScopeError, SessionDbIdentity, HTTP_PLATFORM,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub const MAX_QUERY_CHARS: usize = 100;
pub const MAX_SEARCH_RESULTS: usize = 100;
pub fn valid_query(query: &str) -> bool {
    query.len() <= MAX_QUERY_CHARS * 4
        && query.chars().count() <= MAX_QUERY_CHARS
        && !query.trim().is_empty()
        && !query.chars().any(char::is_control)
}
fn bounded_title(value: Option<&str>) -> String {
    value.unwrap_or("New chat").chars().take(200).collect()
}
#[derive(Clone, PartialEq, Eq)]
struct Binding {
    db: SessionDbIdentity,
    rowid: i64,
    created_at: String,
    title: String,
}
#[derive(Clone)]
pub struct SearchHit {
    pub session: Session,
    binding: Binding,
}
fn binding(conn: &Connection, db: &SessionDbIdentity, id: &str) -> Result<Binding, ScopeError> {
    if !valid_http_session_id(id) {
        return Err(ScopeError::Invalid);
    }
    let row: Option<(i64, String, String)>=conn.query_row(
        "SELECT rowid,created_at,substr(COALESCE(title,'New chat'),1,200) FROM sessions WHERE id=?1 AND platform=?2 AND length(created_at) BETWEEN 1 AND 128",
        params![id, HTTP_PLATFORM], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))
    ).optional()?;
    let (rowid, created_at, title) = row.ok_or(ScopeError::NotFound)?;
    Ok(Binding {
        db: db.clone(),
        rowid,
        created_at,
        title,
    })
}
/// Search only first 200 displayed title characters of HTTP sessions in the
/// exact selected store. Query parameters are bound, not interpolated.
pub fn search(home: &Path, query: &str) -> Result<Vec<SearchHit>, ScopeError> {
    if !valid_query(query) {
        return Err(ScopeError::Invalid);
    }
    let (conn, identity) = open_existing_http_db(home, false)?;
    let mut statement = conn.prepare(
        "SELECT id,substr(COALESCE(title,'New chat'),1,200),rowid,created_at FROM sessions
         WHERE platform=?1 AND length(created_at) BETWEEN 1 AND 128
         AND instr(lower(substr(COALESCE(title,'New chat'),1,200)),lower(?2))>0
         ORDER BY updated_at DESC,id ASC LIMIT ?3",
    )?;
    let rows = statement.query_map(
        params![HTTP_PLATFORM, query.trim(), MAX_SEARCH_RESULTS as i64],
        |row| {
            let session = Session {
                id: row.get(0)?,
                title: row.get(1)?,
            };
            let binding = Binding {
                db: identity.clone(),
                rowid: row.get(2)?,
                created_at: row.get(3)?,
                title: session.title.clone(),
            };
            Ok(SearchHit { session, binding })
        },
    )?;
    let hits: Vec<SearchHit> = rows.collect::<Result<_, _>>()?;
    let (_, current) = open_existing_http_db(home, false)?;
    if current != identity {
        return Err(ScopeError::Conflict);
    }
    Ok(hits
        .into_iter()
        .filter(|h| valid_http_session_id(&h.session.id))
        .collect())
}
/// Open one exact previously selected result. A stale title/row/profile is
/// refused before loading any message snapshot, and checked again afterwards.
pub fn open_hit(
    home: &Path,
    hit: &SearchHit,
) -> Result<(Session, HttpSessionSnapshot), ScopeError> {
    let (conn, identity) = open_existing_http_db(home, false)?;
    if identity != hit.binding.db || binding(&conn, &identity, &hit.session.id)? != hit.binding {
        return Err(ScopeError::Conflict);
    }
    let snapshot = snapshot_http_session(home, &hit.session.id)?;
    let (current_conn, current) = open_existing_http_db(home, false)?;
    if snapshot.identity != identity
        || current != identity
        || binding(&current_conn, &current, &hit.session.id)? != hit.binding
        || bounded_title(snapshot.title.as_deref()) != hit.binding.title
    {
        return Err(ScopeError::Conflict);
    }
    Ok((
        Session {
            id: hit.session.id.clone(),
            title: hit.binding.title.clone(),
        },
        snapshot,
    ))
}

//! Selected-profile HTTP session endpoints. The legacy dashboard must not
//! bypass the same platform ownership and transaction boundary as /v1.

use axum::extract::{Path, Query, State};
use axum::Json;
use nero_agent::session_scope::{self, ScopeError, HTTP_PLATFORM};
use rusqlite::{params, OptionalExtension, Row};
use serde::Deserialize;

use super::types::*;
use crate::{HttpError, HttpServerState};

#[derive(Debug, Deserialize)]
pub struct ListParams {
    #[serde(default = "default_limit")]
    pub limit: u32,
    #[serde(default)]
    pub offset: u32,
}

fn default_limit() -> u32 {
    20
}

fn session_info(row: &Row<'_>) -> rusqlite::Result<SessionInfo> {
    let created_at: String = row.get(3)?;
    let updated_at: String = row.get(4)?;
    let timestamp = |s: &str| {
        chrono::DateTime::parse_from_rfc3339(s)
            .map(|d| d.timestamp_millis() as f64 / 1000.0)
            .unwrap_or(0.0)
    };
    let count: Option<i64> = row.get(6)?;
    Ok(SessionInfo {
        id: row.get(0)?,
        model: row.get(1)?,
        source: row.get(2)?,
        title: row.get(5)?,
        started_at: timestamp(&created_at),
        ended_at: None,
        last_active: timestamp(&updated_at),
        is_active: false,
        message_count: count.unwrap_or(0).clamp(0, u32::MAX as i64) as u32,
        tool_call_count: 0,
        input_tokens: 0,
        output_tokens: 0,
        preview: None,
    })
}

/// GET /api/sessions
pub async fn list_sessions(
    State(state): State<HttpServerState>,
    Query(request): Query<ListParams>,
) -> Result<Json<PaginatedSessions>, HttpError> {
    let limit = request.limit.clamp(1, 100);
    let (mut conn, _) = session_scope::open_existing_http_db(&state.nero_home, false)?;
    let tx = conn.transaction().map_err(ScopeError::from)?;
    let total: u32 = tx
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE platform=?1
        AND length(id) BETWEEN 1 AND 128 AND id NOT GLOB '*[^A-Za-z0-9_-]*'",
            params![HTTP_PLATFORM],
            |r| r.get(0),
        )
        .map_err(ScopeError::from)?;
    let sessions = {
        let mut stmt=tx.prepare("SELECT id,model,platform,created_at,updated_at,title,message_count
            FROM sessions WHERE platform=?1 AND length(id) BETWEEN 1 AND 128 AND id NOT GLOB '*[^A-Za-z0-9_-]*'
            ORDER BY updated_at DESC LIMIT ?2 OFFSET ?3").map_err(ScopeError::from)?;
        let rows = stmt
            .query_map(params![HTTP_PLATFORM, limit, request.offset], session_info)
            .map_err(ScopeError::from)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(ScopeError::from)?
    };
    tx.commit().map_err(ScopeError::from)?;
    Ok(Json(PaginatedSessions {
        sessions,
        total,
        limit,
        offset: request.offset,
    }))
}

#[derive(Debug, Deserialize)]
pub struct SearchParams {
    #[serde(default)]
    pub q: String,
    #[serde(default = "default_limit")]
    pub limit: u32,
}

/// GET /api/sessions/search: only human-visible messages within exact HTTP
/// platform. Invalid/empty queries never become unscoped searches.
pub async fn search_sessions(
    State(state): State<HttpServerState>,
    Query(request): Query<SearchParams>,
) -> Result<Json<SessionSearchResponse>, HttpError> {
    let (conn, _) = session_scope::open_existing_http_db(&state.nero_home, false)?;
    let query = request.q.trim();
    if query.len() > 512 {
        return Err(ScopeError::Invalid.into());
    }
    if query.is_empty() {
        return Ok(Json(SessionSearchResponse { results: vec![] }));
    }
    // Literal FTS phrase escapes quotes; don't grant operators over hidden
    // context or accept the model/user's raw query as an SQL expression.
    let safe_query = format!("\"{}\"", query.replace('"', "\"\""));
    let mut stmt=conn.prepare(
        "SELECT m.session_id,snippet(messages_fts,0,'>>>','<<<','...',48),m.role,s.platform,s.model,s.created_at
         FROM messages_fts AS mf JOIN messages AS m ON m.id=mf.rowid JOIN sessions AS s ON s.id=m.session_id
         WHERE messages_fts MATCH ?1 AND s.platform=?2 AND m.role IN ('user','assistant')
         AND length(s.id) BETWEEN 1 AND 128 AND s.id NOT GLOB '*[^A-Za-z0-9_-]*'
         ORDER BY rank LIMIT ?3").map_err(ScopeError::from)?;
    let results = stmt
        .query_map(
            params![safe_query, HTTP_PLATFORM, request.limit.clamp(1, 100)],
            |row| {
                let created_at: Option<String> = row.get(5)?;
                Ok(SessionSearchResult {
                    session_id: row.get(0)?,
                    snippet: row.get(1)?,
                    role: row.get(2)?,
                    source: row.get(3)?,
                    model: row.get(4)?,
                    session_started: created_at
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                        .map(|d| d.timestamp_millis() as f64 / 1000.0),
                })
            },
        )
        .map_err(ScopeError::from)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(ScopeError::from)?;
    Ok(Json(SessionSearchResponse { results }))
}

/// GET /api/sessions/{session_id}
pub async fn get_session_detail(
    State(state): State<HttpServerState>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionInfo>, HttpError> {
    if !session_scope::valid_http_session_id(&session_id) {
        return Err(ScopeError::NotFound.into());
    }
    let (conn, _) = session_scope::open_existing_http_db(&state.nero_home, false)?;
    let info = conn
        .query_row(
            "SELECT id,model,platform,created_at,updated_at,title,message_count
        FROM sessions WHERE id=?1 AND platform=?2",
            params![session_id, HTTP_PLATFORM],
            session_info,
        )
        .optional()
        .map_err(ScopeError::from)?
        .ok_or(ScopeError::NotFound)?;
    Ok(Json(info))
}

/// GET /api/sessions/{session_id}/messages
pub async fn get_session_messages(
    State(state): State<HttpServerState>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionMessagesResponse>, HttpError> {
    let snapshot = session_scope::snapshot_http_session(&state.nero_home, &session_id)?;
    let messages = snapshot
        .messages
        .into_iter()
        .filter(|m| matches!(m.role.as_str(), "user" | "assistant"))
        .map(|m| SessionMessage {
            role: m.role,
            content: m.content,
            tool_calls: None,
            tool_name: None,
            tool_call_id: None,
            timestamp: chrono::DateTime::parse_from_rfc3339(&m.created_at)
                .ok()
                .map(|d| d.timestamp_millis() as f64 / 1000.0),
        })
        .collect();
    Ok(Json(SessionMessagesResponse {
        session_id,
        messages,
    }))
}

/// DELETE /api/sessions/{session_id}
pub async fn delete_session(
    State(state): State<HttpServerState>,
    Path(session_id): Path<String>,
) -> Result<Json<OkResponse>, HttpError> {
    session_scope::delete_http_session(&state.nero_home, &session_id)?;
    Ok(Json(OkResponse { ok: true }))
}

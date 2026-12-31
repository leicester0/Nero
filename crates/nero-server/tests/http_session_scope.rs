#![cfg(unix)]
// Actual Axum HTTP routes against an isolated synthetic profile. No provider
// call, live service, credential or external browser is needed.
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use nero_agent::session_scope::{open_existing_http_db, snapshot_http_session};
use rusqlite::params;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tower::ServiceExt;

async fn app() -> (tempfile::TempDir, PathBuf, Router) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let state = nero_server::HttpServerState::build_with_nero_home(
        nero_config::GatewayConfig::default(),
        home.clone(),
    )
    .await
    .unwrap();
    let router = nero_server::router(state);
    (tmp, home, router)
}
fn seed(home: &Path) {
    let (conn, _) = open_existing_http_db(home, true).unwrap();
    for (id, platform, body) in [
        ("owned", "http", "shared synthetic owned"),
        ("foreign", "cli", "shared private foreign marker"),
    ] {
        conn.execute("INSERT INTO sessions(id,model,platform,created_at,updated_at,title,message_count,system_prompt)
            VALUES(?1,'fixture',?2,'2020-01-01T00:00:00Z','2020-01-01T00:00:01Z','Original',2,'private-system-marker')",
            params![id,platform]).unwrap();
        for (role, content) in [("user", body), ("system", "shared private system marker")] {
            conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES(?1,?2,?3,'2020-01-01T00:00:02Z')",
                params![id,role,content]).unwrap();
        }
    }
}
async fn request(
    app: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(
                    body.map(|v| Body::from(v.to_string()))
                        .unwrap_or_else(Body::empty),
                )
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    // All synthetic public responses must carry JSON contract even on errors.
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"nonjson":true}));
    (status, json)
}

#[tokio::test]
async fn both_http_apis_filter_foreign_and_hide_system_payload_and_show_stored_timestamp() {
    let (_tmp, home, app) = app().await;
    seed(&home);
    for url in ["/v1/sessions", "/api/sessions"] {
        let (status, data) = request(&app, "GET", url, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(data["total"], 1);
        assert_eq!(data["sessions"][0]["id"], "owned");
        assert!(!data.to_string().contains("foreign"));
    }
    let (status, messages) = request(&app, "GET", "/v1/sessions/owned/messages", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(messages["messages"].as_array().unwrap().len(), 1);
    assert_eq!(messages["messages"][0]["timestamp"], "2020-01-01T00:00:02Z");
    let (status, messages) = request(&app, "GET", "/api/sessions/owned/messages", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(messages["messages"].as_array().unwrap().len(), 1);
    assert!(!messages.to_string().contains("private system marker"));
    let (status, results) = request(&app, "GET", "/api/sessions/search?q=shared", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(results["results"].as_array().unwrap().len(), 1);
    assert_eq!(results["results"][0]["session_id"], "owned");
    assert!(!results.to_string().contains("foreign"));
    assert!(!results.to_string().contains("system marker"));

    for id in ["foreign", "absent"] {
        for prefix in ["/v1/sessions", "/api/sessions"] {
            let (status, data) =
                request(&app, "GET", &format!("{prefix}/{id}/messages"), None).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(data["error"], "Session not found");
            let (status, _) = request(&app, "DELETE", &format!("{prefix}/{id}"), None).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
        let (status, _) = request(
            &app,
            "POST",
            &format!("/v1/sessions/{id}"),
            Some(json!({"title":"forbidden"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = request(
            &app,
            "POST",
            &format!("/v1/sessions/{id}/messages"),
            Some(json!({"text":"must not go to provider"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = request(
            &app,
            "POST",
            "/v1/commands",
            Some(json!({"command":"/help","session_id":id})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = request(&app, "GET", &format!("/api/sessions/{id}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, _) = request(
        &app,
        "POST",
        "/v1/commands",
        Some(json!({"command":"/help"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (conn, _) = open_existing_http_db(&home, false).unwrap();
    let foreign: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id='foreign'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(foreign, 2);
}

#[tokio::test]
async fn actual_rename_and_delete_are_scoped_and_transactional_and_preserve_history() {
    let (_tmp, home, app) = app().await;
    seed(&home);
    let before = snapshot_http_session(&home, "owned").unwrap();
    let (status, _) = request(
        &app,
        "POST",
        "/v1/sessions/owned",
        Some(json!({"title":"Changed"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let after = snapshot_http_session(&home, "owned").unwrap();
    assert_eq!(after.title.as_deref(), Some("Changed"));
    for (x, y) in before.messages.iter().zip(after.messages.iter()) {
        assert_eq!(x.id, y.id);
        assert_eq!(x.role, y.role);
        assert_eq!(x.content, y.content);
        assert_eq!(x.created_at, y.created_at);
        assert_eq!(x.tool_call_id, y.tool_call_id);
        assert_eq!(x.tool_calls, y.tool_calls);
    }
    {
        let (conn, _) = open_existing_http_db(&home, true).unwrap();
        let updated: String = conn
            .query_row(
                "SELECT updated_at FROM sessions WHERE id='owned'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(updated, "2020-01-01T00:00:01Z");
        conn.execute_batch(
            "CREATE TRIGGER block_delete BEFORE DELETE ON sessions
            WHEN old.id='owned' BEGIN SELECT RAISE(ABORT,'synthetic abort'); END;",
        )
        .unwrap();
    }
    let (status, _) = request(&app, "DELETE", "/v1/sessions/owned", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        snapshot_http_session(&home, "owned")
            .unwrap()
            .messages
            .len(),
        2
    );
    {
        let (conn, _) = open_existing_http_db(&home, true).unwrap();
        conn.execute("DROP TRIGGER block_delete", []).unwrap();
    }
    let (status, _) = request(&app, "DELETE", "/api/sessions/owned", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request(&app, "GET", "/v1/sessions/owned/messages", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (conn, _) = open_existing_http_db(&home, false).unwrap();
    let foreign: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id='foreign'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(foreign, 2);
}

#[tokio::test]
async fn legacy_rename_refuses_live_native_turn_and_preserves_exact_revision() {
    let (_tmp, home, app) = app().await;
    seed(&home);
    let before = snapshot_http_session(&home, "owned").unwrap();
    {
        let (conn, _) = open_existing_http_db(&home, true).unwrap();
        conn.execute("CREATE TABLE nero_native_turn_claims(session_id TEXT PRIMARY KEY,claim_id TEXT NOT NULL,expires_at INTEGER NOT NULL)", []).unwrap();
        conn.execute(
            "INSERT INTO nero_native_turn_claims VALUES ('owned','synthetic-active',?1)",
            params![chrono::Utc::now().timestamp() + 60],
        )
        .unwrap();
    }
    let (status, body) = request(
        &app,
        "POST",
        "/v1/sessions/owned",
        Some(json!({"title":"must not change"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "Session changed; please retry");
    let unchanged = snapshot_http_session(&home, "owned").unwrap();
    // Revision covers original metadata, timestamps and all stored messages.
    assert_eq!(unchanged.revision, before.revision);
    assert_eq!(unchanged.title, before.title);
    {
        let (conn, _) = open_existing_http_db(&home, true).unwrap();
        conn.execute(
            "UPDATE nero_native_turn_claims SET expires_at=0 WHERE session_id='owned'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO nero_native_turn_claims VALUES ('foreign','synthetic-other',?1)",
            params![chrono::Utc::now().timestamp() + 60],
        )
        .unwrap();
    }
    // Expired claim and another session's live claim do not block owner rename.
    let (status, _) = request(
        &app,
        "POST",
        "/v1/sessions/owned",
        Some(json!({"title":"idle owner title"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let after = snapshot_http_session(&home, "owned").unwrap();
    assert_eq!(after.title.as_deref(), Some("idle owner title"));
    for (x, y) in before.messages.iter().zip(after.messages.iter()) {
        assert_eq!(x.id, y.id);
        assert_eq!(x.role, y.role);
        assert_eq!(x.content, y.content);
        assert_eq!(x.created_at, y.created_at);
        assert_eq!(x.tool_call_id, y.tool_call_id);
        assert_eq!(x.tool_calls, y.tool_calls);
    }
    assert_eq!(before.messages.len(), after.messages.len());
    let (conn, _) = open_existing_http_db(&home, false).unwrap();
    let updated: String = conn
        .query_row(
            "SELECT updated_at FROM sessions WHERE id='owned'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(updated, "2020-01-01T00:00:01Z");
}

#[tokio::test]
async fn unavailable_or_symlink_db_returns_service_unavailable_and_does_not_recreate() {
    let (_tmp, home, app) = app().await;
    seed(&home);
    let original = home.join("sessions.db");
    let saved = home.join("saved.db");
    std::fs::rename(&original, &saved).unwrap();
    for url in [
        "/v1/sessions",
        "/api/sessions",
        "/api/sessions/search?q=shared",
        "/v1/sessions/owned/messages",
        "/api/sessions/owned",
    ] {
        let (status, data) = request(&app, "GET", url, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(data["error"], "Session storage unavailable");
    }
    let (status, _) = request(&app, "POST", "/v1/sessions", Some(json!({"title":"new"}))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!original.exists());
    std::os::unix::fs::symlink(&saved, &original).unwrap();
    let (status, _) = request(&app, "DELETE", "/v1/sessions/owned", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    std::fs::remove_file(&original).unwrap();
    std::fs::rename(&saved, &original).unwrap();
    assert_eq!(
        snapshot_http_session(&home, "owned")
            .unwrap()
            .messages
            .len(),
        2
    );
}

/// Actual synchronous initialization behind parallel HTTP constructors on a
/// genuinely absent profile. A separate runtime per thread forces overlap.
#[test]
fn concurrent_first_http_constructors_share_one_complete_database() {
    let temp = tempfile::tempdir().expect("isolated profile parent");
    let home = temp.path().join("new-profile");
    let n = 16;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(n));
    let workers: Vec<_> = (0..n)
        .map(|_| {
            let home = home.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                barrier.wait();
                runtime.block_on(async move {
                    let state = nero_server::HttpServerState::build_with_nero_home(
                        nero_config::GatewayConfig::default(),
                        home,
                    )
                    .await
                    .expect("concurrent constructor");
                    let router = nero_server::router(state);
                    let (status, data) = request(&router, "GET", "/api/sessions", None).await;
                    assert_eq!(status, StatusCode::OK);
                    assert_eq!(data["total"], 0);
                });
            })
        })
        .collect();
    for worker in workers {
        worker.join().expect("successful constructor");
    }
    let (conn, _) = open_existing_http_db(&home, false).unwrap();
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

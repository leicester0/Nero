//! Smoke tests for the dashboard management API endpoints.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

fn private_tempdir() -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

/// Each unrelated API test retains its own private temporary profile.
async fn test_app() -> (tempfile::TempDir, axum::Router) {
    let home = private_tempdir().expect("isolated profile");
    let app = test_app_with_nero_home(home.path().to_path_buf()).await;
    (home, app)
}

/// Isolated Nero home (no reliance on `NERO_HOME` env).
async fn test_app_with_nero_home(home: std::path::PathBuf) -> axum::Router {
    let _ = tracing_subscriber::fmt::try_init();
    let cfg = nero_config::GatewayConfig::default();
    let state = nero_server::HttpServerState::build_with_nero_home(cfg, home)
        .await
        .unwrap();
    nero_server::router(state)
}

/// Helper: GET request and return (status, body_json).
async fn get_json(app: axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let res = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, json)
}

/// PUT JSON body to `uri`, return (status, parsed JSON).
async fn put_json(
    app: axum::Router,
    uri: &str,
    payload: &serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let bytes = serde_json::to_vec(payload).unwrap();
    let res = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, json)
}

/// POST with empty body, return (status, parsed JSON).
async fn post_json(app: axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, json)
}

// ── /api/dashboard/plugins ───────────────────────────────────────────

#[tokio::test]
async fn dashboard_plugins_get_returns_shape() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/dashboard/plugins").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["plugins"].is_object());
    assert!(body["persisted"].is_boolean());
    let plugins = body["plugins"].as_object().unwrap();
    assert!(plugins.contains_key("mcp_filesystem"));
    assert!(plugins.contains_key("tool_code_exec"));
}

#[tokio::test]
async fn dashboard_plugins_put_then_get_roundtrip() {
    let dir = private_tempdir().expect("tempdir");
    let home = dir.path().to_path_buf();
    let app = test_app_with_nero_home(home.clone()).await;

    let (s0, b0) = get_json(app.clone(), "/api/dashboard/plugins").await;
    assert_eq!(s0, StatusCode::OK);
    assert_eq!(b0["persisted"], false);

    let payload = serde_json::json!({
        "plugins": {
            "mcp_filesystem": false,
            "mcp_terminal": true,
            "mcp_browser": true,
            "mcp_database": false,
            "tool_code_exec": false
        }
    });
    let (s1, b1) = put_json(app.clone(), "/api/dashboard/plugins", &payload).await;
    assert_eq!(s1, StatusCode::OK);
    assert_eq!(b1["ok"], true);
    assert_eq!(b1["persisted"], true);

    let plugin_file = home.join("dashboard_plugins.json");
    assert!(plugin_file.is_file(), "expected {}", plugin_file.display());

    let (s2, b2) = get_json(app, "/api/dashboard/plugins").await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(b2["persisted"], true);
    let plugins = b2["plugins"].as_object().unwrap();
    assert_eq!(plugins["mcp_filesystem"], false);
    assert_eq!(plugins["mcp_terminal"], true);
    assert_eq!(plugins["mcp_browser"], true);
    assert_eq!(plugins["mcp_database"], false);
    assert_eq!(plugins["tool_code_exec"], false);
}

// ── /api/dashboard/themes & theme ───────────────────────────────────

#[tokio::test]
async fn dashboard_themes_get_returns_builtin_list() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/dashboard/themes").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active"].as_str().unwrap(), "default");
    assert!(body["persisted"].is_boolean());
    let themes = body["themes"].as_array().unwrap();
    assert!(themes.len() >= 7);
    assert!(themes.iter().any(|t| t["name"] == "midnight"));
}

#[tokio::test]
async fn dashboard_theme_put_then_get_roundtrip() {
    let dir = private_tempdir().expect("tempdir");
    let home = dir.path().to_path_buf();
    let app = test_app_with_nero_home(home.clone()).await;

    let (s1, b1) = put_json(
        app.clone(),
        "/api/dashboard/theme",
        &serde_json::json!({ "name": "midnight" }),
    )
    .await;
    assert_eq!(s1, StatusCode::OK);
    assert_eq!(b1["ok"], true);
    assert_eq!(b1["theme"].as_str().unwrap(), "midnight");

    let theme_file = home.join("dashboard_theme.json");
    assert!(theme_file.is_file(), "expected {}", theme_file.display());

    let (s2, b2) = get_json(app, "/api/dashboard/themes").await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(b2["active"].as_str().unwrap(), "midnight");
    assert_eq!(b2["persisted"], true);
}

#[tokio::test]
async fn dashboard_theme_put_unknown_returns_400() {
    let (_home, app) = test_app().await;
    let (status, body) = put_json(
        app,
        "/api/dashboard/theme",
        &serde_json::json!({ "name": "not-a-real-theme" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["ok"], false);
}

#[tokio::test]
async fn dashboard_plugin_manifests_returns_array() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/dashboard/plugin-manifests").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_array());
    assert_eq!(body.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn dashboard_plugin_manifests_and_rescan_use_disk_bundles() {
    let dir = private_tempdir().expect("tempdir");
    let home = dir.path().to_path_buf();
    let demo = home.join("dashboard-plugins").join("demo");
    std::fs::create_dir_all(&demo).expect("mkdir");
    std::fs::write(
        demo.join("manifest.json"),
        r#"{"name":"demo","label":"Demo","description":"test","icon":"🔗","version":"0.0.1","tab":{"path":"/","position":"sidebar"},"entry":"main.js","has_api":false,"source":"local"}"#,
    )
    .expect("write manifest");

    let app = test_app_with_nero_home(home).await;

    let (st, body) = get_json(app.clone(), "/api/dashboard/plugin-manifests").await;
    assert_eq!(st, StatusCode::OK);
    let arr = body.as_array().expect("array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"].as_str().unwrap(), "demo");

    let (st2, b2) = post_json(app.clone(), "/api/dashboard/plugins/rescan").await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(b2["ok"], true);
    assert_eq!(b2["count"], 1);

    let (st3, mf) = get_json(app, "/dashboard-plugins/demo/manifest.json").await;
    assert_eq!(st3, StatusCode::OK);
    assert_eq!(mf["name"].as_str().unwrap(), "demo");
}

// ── /api/status ─────────────────────────────────────────────────────

#[tokio::test]
async fn status_returns_version() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/status").await;
    assert_eq!(status, StatusCode::OK);
    // Must contain version field matching Cargo.toml
    let version = body["version"].as_str().unwrap();
    assert!(!version.is_empty(), "version should not be empty");
    // Must contain nero_home path
    assert!(body["nero_home"].is_string());
    assert!(body["config_path"].is_string());
    assert!(body["env_path"].is_string());
    // gateway_running should be a boolean
    assert!(body["gateway_running"].is_boolean());
}

// ── /api/sessions ───────────────────────────────────────────────────

#[tokio::test]
async fn sessions_list_returns_paginated() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/sessions").await;
    assert_eq!(status, StatusCode::OK);
    // Should have pagination fields
    assert!(body["sessions"].is_array());
    assert!(body["total"].is_number());
    assert!(body["limit"].is_number());
    assert!(body["offset"].is_number());
}

#[tokio::test]
async fn sessions_list_respects_limit_offset() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/sessions?limit=5&offset=0").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["limit"].as_u64().unwrap(), 5);
    assert_eq!(body["offset"].as_u64().unwrap(), 0);
}

#[tokio::test]
async fn session_detail_not_found() {
    let (_home, app) = test_app().await;
    let (status, _body) = get_json(app, "/api/sessions/nonexistent-id-12345").await;
    // Should return 404 for a session that doesn't exist
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn session_messages_not_found_does_not_reveal_or_create_session() {
    let dir = private_tempdir().expect("isolated home");
    let app = test_app_with_nero_home(dir.path().to_path_buf()).await;
    let uri = "/api/sessions/unknown-session";
    let (before_status, before) = get_json(app.clone(), "/api/sessions").await;
    assert_eq!(before_status, StatusCode::OK);
    assert_eq!(before["total"], 0);

    // A missing ID is indistinguishable from a session outside HTTP scope.
    // Never return successful empty history or create an unknown session.
    let (status, body) = get_json(app.clone(), &format!("{uri}/messages")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, serde_json::json!({"error": "Session not found"}));
    let (detail_status, detail) = get_json(app.clone(), uri).await;
    assert_eq!(detail_status, StatusCode::NOT_FOUND);
    assert_eq!(detail, body);
    let (after_status, after) = get_json(app, "/api/sessions").await;
    assert_eq!(after_status, StatusCode::OK);
    assert_eq!(after, before);
}

#[tokio::test]
async fn session_search_returns_results_array() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/sessions/search?q=hello").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["results"].is_array());
}

// ── /api/config ─────────────────────────────────────────────────────

#[tokio::test]
async fn config_get_requires_configured_owner_bearer() {
    let (_home, app) = test_app().await;
    let (status, _) = get_json(app, "/api/config").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn config_defaults_returns_json() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/config/defaults").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_object());
}

#[tokio::test]
async fn config_schema_returns_fields() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/config/schema").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["category_order"].is_array());
}

#[tokio::test]
async fn config_raw_requires_configured_owner_bearer() {
    let (_home, app) = test_app().await;
    let (status, _) = get_json(app, "/api/config/raw").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── /api/model/info ─────────────────────────────────────────────────

#[tokio::test]
async fn model_info_returns_provider_and_model() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/model/info").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["model"].is_string());
    assert!(body["provider"].is_string());
    assert!(body["effective_context_length"].is_number());
    assert!(body["capabilities"].is_object());
}

// ── /api/env ────────────────────────────────────────────────────────

#[tokio::test]
async fn env_vars_returns_known_keys() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/env").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_object());
    // Should contain at least OPENAI_API_KEY
    assert!(body["OPENAI_API_KEY"].is_object());
    assert!(body["ANTHROPIC_API_KEY"].is_object());
    // Each entry should have expected fields
    let openai = &body["OPENAI_API_KEY"];
    assert!(openai["is_set"].is_boolean());
    assert!(openai["description"].is_string());
    assert!(openai["category"].is_string());
}

// ── /api/logs ───────────────────────────────────────────────────────

#[tokio::test]
async fn logs_returns_lines_array() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/logs").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["file"].is_string());
    assert!(body["lines"].is_array());
}

#[tokio::test]
async fn logs_accepts_params() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/logs?file=agent&lines=10&level=ERROR").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["file"].as_str().unwrap(), "agent");
}

// ── /api/cron/jobs ──────────────────────────────────────────────────

#[tokio::test]
async fn cron_jobs_unavailable_without_scheduler() {
    let (_home, app) = test_app().await;
    let (status, _body) = get_json(app, "/api/cron/jobs").await;
    assert_eq!(status, StatusCode::OK);
}

#[cfg(unix)]
#[tokio::test]
async fn dashboard_cron_stale_scheduler_cannot_mutate_owned_running_claim_or_stub_trigger() {
    use nero_cron::{FileJobPersistence, JobPersistence, JobStatus, ProfileCronLease};
    let home = private_tempdir().unwrap();
    let app = test_app_with_nero_home(home.path().to_path_buf()).await;
    let cron = home.path().join("cron");
    let payload = serde_json::json!({"schedule":"* * * * *","prompt":"synthetic fixture"});
    // The dashboard previously cached its own Active record. Create idle
    // local CRUD through the exact independent scheduler first.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/cron/jobs")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let created: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let id = created["id"].as_str().unwrap();
    let store = FileJobPersistence::with_dir(cron.clone());
    let owner = ProfileCronLease::acquire(home.path()).unwrap();
    let mut job = store
        .load_jobs()
        .await
        .unwrap()
        .into_iter()
        .find(|job| job.id == id)
        .unwrap();
    // Synthetic already-claimed owner state. Actual scheduler fixture tests
    // verify the real pre-dispatch path; this checks HTTP boundary no writes.
    job.status = JobStatus::Running;
    store.save_job(&job).await.unwrap();
    let path = cron.join(format!("{id}.json"));
    let before = std::fs::read(&path).unwrap();
    let (status, body) = get_json(app.clone(), "/api/cron/jobs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["state"], "running");
    for action in ["pause", "resume"] {
        let (status, _) = post_json(app.clone(), &format!("/api/cron/jobs/{id}/{action}")).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
    let trigger = post_json(app.clone(), &format!("/api/cron/jobs/{id}/trigger")).await;
    assert_eq!(trigger.0, StatusCode::SERVICE_UNAVAILABLE);
    let deleted = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/cron/jobs/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::CONFLICT);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    drop(owner);
    // A read-only snapshot does not convert the durable claim into recovery;
    // idle independent trigger never invokes the minimal stub runner.
    let (status, body) = get_json(app.clone(), "/api/cron/jobs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["state"], "running");
    assert_eq!(
        post_json(app.clone(), &format!("/api/cron/jobs/{id}/trigger"))
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        post_json(app, &format!("/api/cron/jobs/{id}/pause"))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

// ── /api/skills ─────────────────────────────────────────────────────

#[tokio::test]
async fn skills_list_returns_array() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/skills").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_array());
}

// ── /api/tools/toolsets ─────────────────────────────────────────────

#[tokio::test]
async fn toolsets_list_returns_array() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/tools/toolsets").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_array());
    // Should have registered builtin tools
    let arr = body.as_array().unwrap();
    assert!(
        !arr.is_empty(),
        "toolsets should not be empty after builtin registration"
    );
}

// ── /api/analytics/usage ────────────────────────────────────────────

#[tokio::test]
async fn analytics_usage_returns_structure() {
    let (_home, app) = test_app().await;
    let (status, body) = get_json(app, "/api/analytics/usage").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["daily"].is_array());
    assert!(body["by_model"].is_array());
    assert!(body["totals"].is_object());
    assert!(body["skills"].is_object());
}

// ── DELETE /api/sessions/{id} ───────────────────────────────────────

#[tokio::test]
async fn delete_session_returns_ok() {
    let (_home, app) = test_app().await;
    let res = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/sessions/nonexistent-session")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // Even for non-existent session, delete should succeed gracefully
    // (the DB may not exist, but the handler should not panic)
    let status = res.status();
    assert!(
        status == StatusCode::OK || status == StatusCode::NOT_FOUND,
        "unexpected status: {}",
        status
    );
}

// ── PUT /api/config/raw ─────────────────────────────────────────────

#[tokio::test]
async fn update_config_raw_rejects_invalid_yaml() {
    let (_home, app) = test_app().await;
    let payload = serde_json::json!({ "yaml_text": "{{invalid yaml" });
    let res = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/config/raw")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

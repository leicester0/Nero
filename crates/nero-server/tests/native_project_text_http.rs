#![cfg(unix)]
use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{header, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use nero_agent::session_scope::{create_http_session, snapshot_http_session};
use nero_config::{project_registry::ProjectStore, GatewayConfig};
use nero_server::HttpServerState;
use std::{net::SocketAddr, os::unix::fs::PermissionsExt, path::PathBuf};
use tower::ServiceExt;

const PAGE: &str = "/native/chat/native-one/project-text";
const ORIGIN: &str = "http://127.0.0.1:8080";
const FIXTURE: &str = "reviewed literal <script>synthetic</script>";
struct Fixture {
    _temp: tempfile::TempDir,
    app: Router,
    home: PathBuf,
    project: PathBuf,
}
impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let home = base.join("profile");
        let project = base.join("project");
        std::fs::create_dir(&home).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("README.md"), FIXTURE).unwrap();
        std::fs::write(project.join("private.txt"), "-----BEGIN PRIVATE KEY-----").unwrap();
        let store = ProjectStore::open(&home).unwrap();
        store
            .register_reviewed(store.review("project-k", "Project K", &project).unwrap())
            .unwrap();
        let state = HttpServerState::build_with_nero_home(GatewayConfig::default(), home.clone())
            .await
            .unwrap();
        create_http_session(&home, "native-one", "One", None).unwrap();
        create_http_session(&home, "native-two", "Two", None).unwrap();
        let app = nero_server::router(state);
        Self {
            _temp: temp,
            app,
            home,
            project,
        }
    }
    async fn request(
        &self,
        path: &str,
        form: Option<String>,
        origin: &str,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .uri(path)
            .header(header::HOST, "127.0.0.1:8080")
            .header(header::ORIGIN, origin)
            .extension(ConnectInfo(
                "127.0.0.1:54321".parse::<SocketAddr>().unwrap(),
            ));
        let body = if let Some(form) = form {
            req = req
                .method("POST")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            Body::from(form)
        } else {
            Body::empty()
        };
        let response = self
            .app
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        // The outer origin gate denies before entering the native route.
        // All route responses (including review failures) must be no-store;
        // an outer 403 must instead contain no reviewed content or token.
        if status != StatusCode::FORBIDDEN {
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "no-store"
            );
        }
        let body = String::from_utf8(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        (status, body)
    }
    async fn step_to(&self, path: &str, token: &str, origin: &str) -> (StatusCode, String) {
        self.request(
            &format!("{path}/step"),
            Some(format!("token={token}")),
            origin,
        )
        .await
    }
    async fn step(&self, token: &str) -> (StatusCode, String) {
        self.step_to(PAGE, token, ORIGIN).await
    }
    async fn pending(&self, file: &str) -> String {
        let (status, page) = self.request(PAGE, None, ORIGIN).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!page.contains(FIXTURE));
        let (status, review) = self.step(&token(&page, "Project K (project-k)")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!review.contains("README.md"));
        let (status, inventory) = self
            .step(&token(&review, "Approve immediate metadata inventory"))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!inventory.contains(FIXTURE));
        let (status, confirm) = self.step(&token(&inventory, file)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!confirm.contains(FIXTURE));
        token(&confirm, "Approve this file read")
    }
}
fn token(html: &str, label: &str) -> String {
    let end = html
        .find(&format!(">{label}</button>"))
        .expect("review button");
    html[..end]
        .rsplit_once("name=\"token\" value=\"")
        .unwrap()
        .1
        .trim_end_matches('"')
        .to_owned()
}
#[tokio::test]
async fn exact_review_reads_escaped_literal_once_without_history_mutation() {
    let f = Fixture::new().await;
    let (status, chat) = f.request("/native/chat/native-one", None, ORIGIN).await;
    assert_eq!(status, StatusCode::OK);
    assert!(chat.contains("href=\"/native/chat/native-one/project-text\""));
    assert!(chat.contains("Open reviewed text file"));
    assert!(!chat.contains(FIXTURE));
    let before = snapshot_http_session(&f.home, "native-one").unwrap();
    let t = f.pending("README.md").await;
    let (status, html) = f.step(&t).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("id=\"reviewed-project-text\""));
    assert!(html.contains("reviewed literal &lt;script&gt;synthetic&lt;/script&gt;"));
    assert!(!html.contains(FIXTURE));
    assert_eq!(f.step(&t).await.0, StatusCode::CONFLICT);
    assert_eq!(
        snapshot_http_session(&f.home, "native-one")
            .unwrap()
            .revision,
        before.revision
    );
    assert_eq!(
        std::fs::read_to_string(f.project.join("README.md")).unwrap(),
        FIXTURE
    );
}
#[tokio::test]
async fn wrong_origin_session_replay_navigation_stale_and_credential_refuse() {
    let f = Fixture::new().await;
    let t = f.pending("README.md").await;
    let (status, forbidden) = f.step_to(PAGE, &t, "https://outside.invalid").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!forbidden.contains(FIXTURE));
    assert!(!forbidden.contains(&t));
    assert!(!forbidden.contains("reviewed-project-text"));
    // The cross-origin refusal never reached the flow or consumed approval.
    let (status, reviewed) = f.step(&t).await;
    assert_eq!(status, StatusCode::OK);
    assert!(reviewed.contains("reviewed literal &lt;script&gt;synthetic&lt;/script&gt;"));
    let t = f.pending("README.md").await;
    assert_eq!(
        f.step_to("/native/chat/native-two/project-text", &t, ORIGIN)
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.step(&t).await.0, StatusCode::CONFLICT);
    let t = f.pending("README.md").await;
    assert_eq!(
        f.request("/native/chat/native-two", None, ORIGIN).await.0,
        StatusCode::OK
    );
    assert_eq!(f.step(&t).await.0, StatusCode::CONFLICT);
    let t = f.pending("README.md").await;
    std::fs::write(f.project.join("README.md"), "changed after review").unwrap();
    let (status, html) = f.step(&t).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(!html.contains("changed after review"));
    let t = f.pending("private.txt").await;
    let (status, html) = f.step(&t).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(!html.contains("PRIVATE KEY"));
    assert!(snapshot_http_session(&f.home, "native-one")
        .unwrap()
        .messages
        .is_empty());
}

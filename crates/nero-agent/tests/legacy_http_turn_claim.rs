#![cfg(unix)]
use futures::stream::BoxStream;
use nero_agent::{
    local_agent_service::LocalAgentService,
    session_persistence::SessionPersistence,
    session_scope::{
        clear_http_history, create_http_session, delete_http_session, initialize_http_db,
        snapshot_http_session,
    },
};
use nero_core::{
    traits::{AgentOverrides, AgentService},
    AgentError, LlmProvider, LlmResponse, Message, StreamChunk, ToolSchema,
};
use nero_tools::ToolRegistry;
use serde_json::Value;
use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{Notify, Semaphore};

struct FixtureProvider {
    calls: AtomicUsize,
    started: Notify,
    release: Semaphore,
}
#[async_trait::async_trait]
impl LlmProvider for FixtureProvider {
    async fn chat_completion(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        self.release.acquire().await.unwrap().forget();
        Ok(LlmResponse {
            message: Message::assistant("fixture answer"),
            usage: None,
            model: "fixture".into(),
            finish_reason: Some("stop".into()),
        })
    }
    fn chat_completion_stream(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        panic!("blocked competing stream reached provider")
    }
}
struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    provider: Arc<FixtureProvider>,
    factories: Arc<AtomicUsize>,
    persistence: Arc<SessionPersistence>,
}
impl Fixture {
    fn new() -> Self {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        initialize_http_db(&home).unwrap();
        create_http_session(&home, "owned", "Owned", None).unwrap();
        create_http_session(&home, "other", "Other", None).unwrap();
        let persistence = Arc::new(SessionPersistence::new(&home));
        Self {
            _temp: t,
            home,
            provider: Arc::new(FixtureProvider {
                calls: AtomicUsize::new(0),
                started: Notify::new(),
                release: Semaphore::new(0),
            }),
            factories: Arc::new(AtomicUsize::new(0)),
            persistence,
        }
    }
    fn service(&self, scoped: bool) -> LocalAgentService {
        let mut cfg = nero_config::GatewayConfig::default();
        cfg.model = Some("fixture".into());
        cfg.home_dir = Some(self.home.to_string_lossy().into());
        cfg.agent.background_review_enabled = false;
        let p = self.provider.clone();
        let count = self.factories.clone();
        let service = LocalAgentService::new_with_provider_factory(
            Arc::new(cfg),
            Arc::new(ToolRegistry::new()),
            self.persistence.clone(),
            Arc::new(move |_, _| {
                count.fetch_add(1, Ordering::SeqCst);
                p.clone()
            }),
        );
        if scoped {
            service.with_http_session_scope(self.home.clone())
        } else {
            service
        }
    }
    fn live_rows(&self) -> usize {
        rusqlite::Connection::open(self.home.join("sessions.db"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM nero_native_turn_claims", [], |r| {
                r.get(0)
            })
            .unwrap()
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_claim_precedes_factory_and_blocks_other_sends_and_mutation() {
    let f = Fixture::new();
    let first = f.service(true);
    let second = f.service(true);
    let task = tokio::spawn(async move {
        first
            .send_message("owned", "first", AgentOverrides::default())
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), f.provider.started.notified())
        .await
        .unwrap();
    assert_eq!(f.live_rows(), 1);
    assert!(second
        .send_message("owned", "second", AgentOverrides::default())
        .await
        .is_err());
    assert!(second
        .send_message_stream(
            "owned",
            "stream",
            AgentOverrides::default(),
            Arc::new(|_| {})
        )
        .await
        .is_err());
    assert!(f
        .service(false)
        .send_message("owned", "foreign", AgentOverrides::default())
        .await
        .is_err());
    assert!(delete_http_session(&f.home, "owned").is_err());
    assert!(clear_http_history(&f.home, "owned").is_err());
    assert!(f
        .persistence
        .persist_session(
            "owned",
            &[Message::user("overwrite")],
            None,
            Some("http"),
            None,
            None
        )
        .is_err());
    let snapshot = snapshot_http_session(&f.home, "owned").unwrap();
    assert!(nero_agent::session_scope::append_http_turn(
        &f.home,
        "owned",
        &snapshot.identity,
        &snapshot.revision,
        "overwrite",
        "overwrite",
        None
    )
    .is_err());
    assert!(nero_agent::session_scope::append_claimed_http_turn(
        &f.home,
        "owned",
        &snapshot.identity,
        &snapshot.revision,
        "overwrite",
        "overwrite",
        None,
        &uuid::Uuid::new_v4().to_string()
    )
    .is_err());
    assert_eq!(f.factories.load(Ordering::SeqCst), 1);
    assert_eq!(f.provider.calls.load(Ordering::SeqCst), 1);
    // Same profile but different session can independently own a turn.
    let other = f.service(true);
    let independent = tokio::spawn(async move {
        other
            .send_message("other", "other", AgentOverrides::default())
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), f.provider.started.notified())
        .await
        .unwrap();
    assert_eq!(f.live_rows(), 2);
    f.provider.release.add_permits(2);
    task.await.unwrap().unwrap();
    independent.await.unwrap().unwrap();
    assert_eq!(f.live_rows(), 0);
    assert_eq!(
        snapshot_http_session(&f.home, "owned")
            .unwrap()
            .messages
            .len(),
        2
    );
    assert_eq!(
        snapshot_http_session(&f.home, "other")
            .unwrap()
            .messages
            .len(),
        2
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_refuses_existing_native_claim_and_cancel_releases_only_own_row() {
    let f = Fixture::new();
    let conn = rusqlite::Connection::open(f.home.join("sessions.db")).unwrap();
    conn.execute_batch("CREATE TABLE nero_native_turn_claims(session_id TEXT PRIMARY KEY,claim_id TEXT NOT NULL,expires_at INTEGER NOT NULL)").unwrap();
    conn.execute(
        "INSERT INTO nero_native_turn_claims VALUES('owned','native-fixture',?1)",
        [chrono::Utc::now().timestamp() + 60],
    )
    .unwrap();
    assert!(f
        .service(true)
        .send_message("owned", "conflict", AgentOverrides::default())
        .await
        .is_err());
    assert_eq!(f.factories.load(Ordering::SeqCst), 0);
    let service = f.service(true);
    let task = tokio::spawn(async move {
        service
            .send_message("other", "cancel", AgentOverrides::default())
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), f.provider.started.notified())
        .await
        .unwrap();
    assert_eq!(f.live_rows(), 2);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(f.live_rows(), 1);
    let owner: String = conn
        .query_row(
            "SELECT claim_id FROM nero_native_turn_claims WHERE session_id='owned'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(owner, "native-fixture");
    assert!(snapshot_http_session(&f.home, "other")
        .unwrap()
        .messages
        .is_empty());
    let retry = f.service(true);
    let task = tokio::spawn(async move {
        retry
            .send_message("other", "retry", AgentOverrides::default())
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), f.provider.started.notified())
        .await
        .unwrap();
    f.provider.release.add_permits(1);
    task.await.unwrap().unwrap();
    assert_eq!(f.live_rows(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sticky_restart_latch_refuses_factory_and_stream_until_new_service() {
    let f = Fixture::new();
    let latch = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let old = f.service(true).with_model_restart_latch(latch.clone());
    assert!(old
        .send_message("owned", "stale old provider", AgentOverrides::default())
        .await
        .is_err());
    assert!(old
        .send_message_stream(
            "owned",
            "stale stream",
            AgentOverrides::default(),
            Arc::new(|_| {})
        )
        .await
        .is_err());
    assert_eq!(f.factories.load(Ordering::SeqCst), 0);
    assert_eq!(f.provider.calls.load(Ordering::SeqCst), 0);
    assert!(snapshot_http_session(&f.home, "owned")
        .unwrap()
        .messages
        .is_empty());
    // A newly constructed listener/service owns a new false latch. The old
    // instance never clears its own latch, even after the replacement runs.
    let fresh = f
        .service(true)
        .with_model_restart_latch(Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let task = tokio::spawn(async move {
        fresh
            .send_message("owned", "new listener", AgentOverrides::default())
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), f.provider.started.notified())
        .await
        .unwrap();
    f.provider.release.add_permits(1);
    task.await.unwrap().unwrap();
    assert_eq!(f.factories.load(Ordering::SeqCst), 1);
    assert!(old
        .send_message("owned", "still stale", AgentOverrides::default())
        .await
        .is_err());
    assert_eq!(f.factories.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unscoped_absent_id_reservation_blocks_concurrent_http_adoption_without_empty_row() {
    let f = Fixture::new();
    let service = f.service(false);
    let pending = tokio::spawn(async move {
        service
            .send_message("new-local", "local request", AgentOverrides::default())
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), f.provider.started.notified())
        .await
        .unwrap();
    let conn = rusqlite::Connection::open(f.home.join("sessions.db")).unwrap();
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE id='new-local'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0, "reservation is not an empty conversation");
    assert!(create_http_session(&f.home, "new-local", "Concurrent HTTP", None).is_err());
    assert!(f
        .service(true)
        .send_message("new-local", "HTTP attempt", AgentOverrides::default())
        .await
        .is_err());
    assert_eq!(f.factories.load(Ordering::SeqCst), 1);
    f.provider.release.add_permits(1);
    pending.await.unwrap().unwrap();
    let platform: String = conn
        .query_row(
            "SELECT platform FROM sessions WHERE id='new-local'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(platform, "local");
    assert_eq!(f.live_rows(), 0);
    assert!(create_http_session(&f.home, "new-local", "Still foreign", None).is_err());

    let service = f.service(false);
    let pending = tokio::spawn(async move {
        service
            .send_message("cancel-local", "cancel", AgentOverrides::default())
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), f.provider.started.notified())
        .await
        .unwrap();
    assert!(create_http_session(&f.home, "cancel-local", "Before release", None).is_err());
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    assert_eq!(f.live_rows(), 0);
    create_http_session(&f.home, "cancel-local", "After release", None).unwrap();
    assert!(f
        .service(false)
        .send_message(
            "cancel-local",
            "foreign adoption",
            AgentOverrides::default()
        )
        .await
        .is_err());
    assert_eq!(f.factories.load(Ordering::SeqCst), 2);
}

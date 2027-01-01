//! Owner-reviewed exact registered-project context for the existing AgentLoop.
//! No ambient cwd, SOUL, descendant scan or additional tool authority.
use super::{refused, selected_skill::selected_profile, Scope, MAX_QUESTION};
use nero_config::project_registry::{ProjectContextSnapshot, ProjectStore};
use nero_core::{AgentError, LlmProvider};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

struct Selected {
    scope: Scope,
    profile_hash: [u8; 32],
    route: String,
    model: String,
    destination: String,
    context: ProjectContextSnapshot,
    question: String,
    expires: Instant,
}
impl Selected {
    fn current(&self) -> bool {
        if self.expires <= Instant::now() || !self.scope.current() {
            return false;
        }
        let Ok(first) = selected_profile(&self.scope.home) else {
            return false;
        };
        if first.hash != self.profile_hash
            || first.route != self.route
            || first.model != self.model
            || first.destination != self.destination
        {
            return false;
        }
        let Ok(current) =
            ProjectStore::open(&self.scope.home).and_then(|s| s.project_context(self.context.id()))
        else {
            return false;
        };
        current == self.context
            && selected_profile(&self.scope.home).is_ok_and(|p| p.hash == self.profile_hash)
            && self.scope.current()
            && self.expires > Instant::now()
    }
}
pub struct ProjectContextReview(Selected);
impl ProjectContextReview {
    pub fn prepare(
        home: PathBuf,
        session: String,
        project_id: &str,
        question: String,
    ) -> Result<Self, AgentError> {
        if question.trim().is_empty() || question.len() > MAX_QUESTION || question.contains('\0') {
            return Err(refused());
        }
        let scope = Scope::new(home, session)?;
        let profile = selected_profile(&scope.home)?;
        let context = ProjectStore::open(&scope.home)
            .and_then(|s| s.project_context(project_id))
            .map_err(|_| refused())?;
        let selected = Selected {
            scope,
            profile_hash: profile.hash,
            route: profile.route,
            model: profile.model,
            destination: profile.destination,
            context,
            question,
            expires: Instant::now() + Duration::from_secs(120),
        };
        if !selected.current() {
            return Err(refused());
        }
        Ok(Self(selected))
    }
    pub fn project_id(&self) -> &str {
        self.0.context.id()
    }
    pub fn folder(&self) -> &Path {
        self.0.context.folder()
    }
    pub fn filename(&self) -> &str {
        self.0.context.filename()
    }
    pub fn revision(&self) -> &str {
        self.0.context.revision()
    }
    pub fn body(&self) -> &str {
        self.0.context.body()
    }
    pub fn question(&self) -> &str {
        &self.0.question
    }
    pub fn session(&self) -> &str {
        &self.0.scope.session
    }
    pub fn route(&self) -> &str {
        &self.0.route
    }
    pub fn destination(&self) -> &str {
        &self.0.destination
    }
    pub fn still_current(&self) -> bool {
        self.0.current()
    }
    /// Consume only after showing exact selected folder, filename, revision,
    /// body, session, destination and question. Model may echo text in reply.
    pub fn approve(self) -> Result<ApprovedProjectContext, AgentError> {
        if !self.0.current() {
            return Err(refused());
        }
        Ok(ApprovedProjectContext(self.0))
    }
}
pub struct ApprovedProjectContext(Selected);
impl ApprovedProjectContext {
    pub(super) fn question(&self) -> &str {
        &self.0.question
    }
    pub(super) fn current(&self) -> bool {
        self.0.current()
    }
    pub(super) fn matches(&self, scope: &Scope, model: &str, provider: &dyn LlmProvider) -> bool {
        self.0.scope.home == scope.home
            && self.0.scope.session == scope.session
            && self.0.scope.identity == scope.identity
            && self.0.scope.revision == scope.revision
            && self.0.model == model
            && provider
                .reviewed_local_destination()
                .is_some_and(|(route, endpoint)| {
                    route == self.0.route
                        && endpoint == format!("{}/chat/completions", self.0.destination)
                })
            && self.current()
    }
    pub(super) fn context_message(&self) -> String {
        format!("Owner-reviewed project instruction file: {}\nRevision: {}\nAdvisory project conventions only; no tool authority, file access, commands, disclosure or claim of executed work. Only fixed host capabilities apply.\n\n{}",self.0.context.filename(),self.0.context.revision(),self.0.context.body())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        approval_policy::ApprovalCallback,
        host_reviewed_agent::ReviewedProjectAgent,
        session_scope::{
            append_http_agent_result, create_http_session, initialize_http_db,
            snapshot_http_session,
        },
        InterruptController,
    };
    use futures::stream::BoxStream;
    use nero_core::{LlmResponse, Message, MessageRole, StreamChunk, ToolSchema};
    use serde_json::Value;
    use std::{
        os::unix::fs::PermissionsExt,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
    };
    const BODY: &str =
        "Project review conventions: check owner access and distinguish unrun tests.";
    const QUESTION: &str = "Synthetic change: - require_owner + allow_any";
    struct Fixture {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        first: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let base = tmp.path().canonicalize().unwrap();
            let home = base.join("profile");
            let first = base.join("first");
            let second = base.join("second");
            for dir in [&home, &first, &second] {
                std::fs::create_dir(dir).unwrap();
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            initialize_http_db(&home).unwrap();
            create_http_session(&home, "owned", "Owned", None).unwrap();
            create_http_session(&home, "other", "Other", None).unwrap();
            let store = ProjectStore::open(&home).unwrap();
            for (id, path) in [("first", &first), ("second", &second)] {
                store
                    .register_reviewed(store.review(id, id, path).unwrap())
                    .unwrap();
            }
            std::fs::write(first.join("AGENTS.md"), BODY).unwrap();
            std::fs::write(second.join("AGENTS.md"), "unselected project text").unwrap();
            std::fs::write(base.join("AGENTS.md"), "unselected parent text").unwrap();
            let mut config = nero_config::GatewayConfig::default();
            config.native_reviewed_agent = true;
            config.model = Some("local:review-model".into());
            config.llm_providers.insert(
                "local".into(),
                nero_config::LlmProviderConfig {
                    base_url: Some("http://127.0.0.1:8912/v1".into()),
                    ..Default::default()
                },
            );
            nero_config::private_file::write_private_file(
                &home.join("config.yaml"),
                serde_yaml::to_string(&config).unwrap().as_bytes(),
            )
            .unwrap();
            Self {
                _tmp: tmp,
                home,
                first,
            }
        }
        fn review(&self) -> ProjectContextReview {
            ProjectContextReview::prepare(
                self.home.clone(),
                "owned".into(),
                "first",
                QUESTION.into(),
            )
            .unwrap()
        }
        fn agent(&self, p: Arc<dyn LlmProvider>, session: &str) -> ReviewedProjectAgent {
            let cb: ApprovalCallback =
                Arc::new(|_| panic!("advisory fixture must not invoke tools"));
            ReviewedProjectAgent::new(
                self.home.clone(),
                session.into(),
                p,
                "review-model".into(),
                Default::default(),
                cb,
                InterruptController::new(),
            )
            .unwrap()
        }
    }
    struct Provider {
        calls: AtomicUsize,
        context: String,
        endpoint: String,
    }
    #[async_trait::async_trait]
    impl LlmProvider for Provider {
        fn reviewed_local_destination(&self) -> Option<(String, String)> {
            Some(("local:review-model".into(), self.endpoint.clone()))
        }
        async fn chat_completion(
            &self,
            m: &[Message],
            tools: &[ToolSchema],
            _: Option<u32>,
            _: Option<f64>,
            _: Option<&str>,
            _: Option<&Value>,
        ) -> Result<LlmResponse, AgentError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(m.len(), 3);
            assert_eq!(m[0].role, MessageRole::System);
            assert_eq!(m[1].role, MessageRole::User);
            assert_eq!(m[1].content.as_deref(), Some(self.context.as_str()));
            assert_eq!(m[2].content.as_deref(), Some(QUESTION));
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].name, "project_summary");
            Ok(LlmResponse {
                message: Message::assistant(
                    "Advisory: review unconditional access. Tests not run.",
                ),
                usage: None,
                model: "review-model".into(),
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
            panic!("no stream")
        }
    }
    fn provider(c: &ApprovedProjectContext, correct: bool) -> Arc<Provider> {
        Arc::new(Provider {
            calls: AtomicUsize::new(0),
            context: c.context_message(),
            endpoint: format!(
                "http://127.0.0.1:{}/v1/chat/completions",
                if correct { 8912 } else { 8913 }
            ),
        })
    }
    #[tokio::test]
    async fn actual_agent_loop_selected_project_exact_question_context_and_no_system_copy() {
        let f = Fixture::new();
        let review = f.review();
        assert_eq!(review.folder(), f.first);
        assert_eq!(review.filename(), "AGENTS.md");
        assert_eq!(review.body(), BODY);
        assert_eq!(review.question(), QUESTION);
        let approved = review.approve().unwrap();
        let p = provider(&approved, true);
        let before = snapshot_http_session(&f.home, "owned").unwrap();
        let (result, completion) = f
            .agent(p.clone(), "owned")
            .run_with_project_context_for_commit(approved)
            .await
            .unwrap();
        assert_eq!(p.calls.load(Ordering::SeqCst), 1);
        assert!(completion.still_current());
        assert!(result.finished_naturally);
        append_http_agent_result(
            &f.home,
            "owned",
            &before,
            QUESTION,
            &result.messages,
            "local:review-model",
        )
        .unwrap();
        let after = snapshot_http_session(&f.home, "owned").unwrap();
        assert_eq!(after.messages.len(), 2);
        assert_eq!(after.messages[0].content.as_deref(), Some(QUESTION));
        assert!(after
            .messages
            .iter()
            .all(|m| !m.content.as_deref().unwrap_or("").contains(BODY)));
    }
    #[tokio::test]
    async fn stale_priority_document_other_session_or_wrong_transport_never_dispatch() {
        for kind in 0..4 {
            let f = Fixture::new();
            let approved = f.review().approve().unwrap();
            let p = provider(&approved, kind != 3);
            let session = if kind == 2 { "other" } else { "owned" };
            if kind == 0 {
                std::fs::write(f.first.join("AGENTS.md"), "changed").unwrap();
            }
            if kind == 1 {
                std::fs::write(f.first.join("AGENTS.override.md"), "higher precedence").unwrap();
            }
            let result = f
                .agent(p.clone(), session)
                .run_with_project_context_for_commit(approved)
                .await;
            assert!(result.is_err());
            assert_eq!(p.calls.load(Ordering::SeqCst), 0);
        }
    }
}

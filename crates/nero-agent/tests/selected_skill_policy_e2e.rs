//! Verify the actual registered skill handler and native loop, without a real model.
use futures::stream::BoxStream;
use nero_agent::{
    agent_builder::{bridge_tool_registry, build_agent_config},
    AgentLoop,
};
use nero_core::{
    AgentError, FunctionCall, LlmProvider, LlmResponse, Message, SkillProvider, StreamChunk,
    ToolCall, ToolSchema,
};
use nero_environments::LocalBackend;
use nero_skills::{FileSkillStore, SkillManager};
use nero_tools::ToolRegistry;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

struct FixtureProvider {
    call: ToolCall,
    seen: AtomicUsize,
    private_content_expected: bool,
}

#[async_trait::async_trait]
impl LlmProvider for FixtureProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let count = self.seen.fetch_add(1, Ordering::SeqCst);
        let (message, reason) = if count == 0 {
            let system = messages.first().unwrap().content.as_deref().unwrap_or("");
            assert!(system.contains("visible"));
            assert!(!system.contains("global-hidden"));
            assert!(!system.contains("cli-hidden"));
            assert!(!system.contains("foreign-only"));
            (
                Message::assistant_with_tool_calls(None, vec![self.call.clone()]),
                "tool_calls",
            )
        } else {
            let result = messages
                .iter()
                .find(|m| m.tool_call_id.as_deref() == Some(self.call.id.as_str()))
                .and_then(|m| m.content.as_deref())
                .expect("actual skill tool result");
            if self.private_content_expected {
                assert!(result.contains("VISIBLE SYNTHETIC CONTENT"));
            } else {
                assert!(result.contains("Skill is disabled"));
                assert!(!result.contains("HIDDEN SYNTHETIC CONTENT"));
            }
            (Message::assistant("fixture complete"), "stop")
        };
        Ok(LlmResponse {
            message,
            finish_reason: Some(reason.into()),
            model: "fixture".into(),
            usage: None,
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
        Box::pin(futures::stream::empty())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selected_profile_policy_refuses_disabled_tool_loading_and_catalog() {
    let fixture = tempfile::tempdir().unwrap();
    let selected = fixture.path().join("selected");
    let foreign = fixture.path().join("foreign");
    for (home, name, content) in [
        (&selected, "global-hidden", "HIDDEN SYNTHETIC CONTENT"),
        (&selected, "cli-hidden", "HIDDEN SYNTHETIC CONTENT"),
        (&selected, "visible", "VISIBLE SYNTHETIC CONTENT"),
        (&foreign, "foreign-only", "HIDDEN SYNTHETIC CONTENT"),
    ] {
        let dir = home.join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Fixture\n---\n# {content}\n"),
        )
        .unwrap();
    }

    let mut config = nero_config::GatewayConfig::default();
    config.home_dir = Some(selected.to_string_lossy().into_owned());
    config.skills.disabled = vec!["global-hidden".into()];
    config
        .skills
        .platform_disabled
        .insert("cli".into(), vec!["cli-hidden".into()]);
    let store = Arc::new(FileSkillStore::new(selected.join("skills")));
    let skill_provider: Arc<dyn SkillProvider> =
        Arc::new(SkillManager::new(store).with_policy(config.skills.clone(), Some("cli")));
    let registry = ToolRegistry::new();
    nero_tools::register_builtin_tools(
        &registry,
        Arc::new(LocalBackend::default()),
        skill_provider,
    );
    let result = registry.dispatch_async("skills_list", json!({})).await;
    assert!(result.contains("visible"));
    assert!(
        !result.contains("global-hidden")
            && !result.contains("cli-hidden")
            && !result.contains("foreign-only")
    );
    let result = registry
        .dispatch_async("skill_view", json!({"name":"cli-hidden"}))
        .await;
    assert!(result.contains("Skill is disabled") && !result.contains("HIDDEN SYNTHETIC CONTENT"));

    for (name, expected) in [
        ("global-hidden", false),
        ("cli-hidden", false),
        ("visible", true),
    ] {
        let provider = Arc::new(FixtureProvider {
            call: ToolCall {
                id: "skill-fixture-call".into(),
                function: FunctionCall {
                    name: "skill_view".into(),
                    arguments: json!({"name":name}).to_string(),
                },
            },
            seen: AtomicUsize::new(0),
            private_content_expected: expected,
        });
        let mut cfg = build_agent_config(&config, "fixture", Some("cli"));
        cfg.max_turns = 4;
        cfg.stored_system_prompt =
            Some("old cache\n<available_skills>\n- /global-hidden\n</available_skills>".into());
        let agent = AgentLoop::new(
            cfg,
            Arc::new(bridge_tool_registry(&registry)),
            provider.clone(),
        );
        let reply = agent
            .run(vec![Message::user("fixture check")], None)
            .await
            .unwrap();
        assert_eq!(provider.seen.load(Ordering::SeqCst), 2);
        assert!(reply
            .messages
            .iter()
            .any(|m| m.content.as_deref() == Some("fixture complete")));
    }
}

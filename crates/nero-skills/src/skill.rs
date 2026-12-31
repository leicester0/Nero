//! Skill management: SkillManager implementing the SkillProvider trait.

use std::sync::Arc;

use async_trait::async_trait;
use nero_core::errors::AgentError;
use nero_core::traits::SkillProvider;
use nero_core::types::{Skill, SkillMeta};
use tracing::{debug, info, instrument};

use crate::guard::SkillGuard;
use crate::hub::SkillsHubClient;
use crate::store::SkillStore;

// ---------------------------------------------------------------------------
// SkillError
// ---------------------------------------------------------------------------

/// Errors that can occur during skill operations.
#[derive(Debug, thiserror::Error)]
pub enum SkillError {
    #[error("Skill not found: {0}")]
    NotFound(String),

    #[error("I/O error: {0}")]
    Io(String),

    #[error("Parse error: {0}")]
    Parse(String),

    #[error("Hub error: {0}")]
    HubError(String),

    #[error("Guard violation: {0}")]
    GuardViolation(String),
}

impl From<SkillError> for AgentError {
    fn from(err: SkillError) -> Self {
        AgentError::Config(err.to_string())
    }
}

impl From<std::io::Error> for SkillError {
    fn from(err: std::io::Error) -> Self {
        SkillError::Io(err.to_string())
    }
}

// ---------------------------------------------------------------------------
// SkillManager
// ---------------------------------------------------------------------------

/// Central manager for skill CRUD operations.
///
/// Delegates storage to a [`SkillStore`] implementation and optionally
/// synchronises with a remote [`SkillsHubClient`].
pub struct SkillManager {
    store: Arc<dyn SkillStore>,
    hub_client: Option<SkillsHubClient>,
    guard: SkillGuard,
    policy: nero_config::SkillsSettings,
    platform: Option<String>,
}

impl SkillManager {
    /// Built-in skill names aligned with Python bundle footprint.
    pub const BUILTIN_SKILLS: [&'static str; 26] = [
        "planning",
        "debugging",
        "refactoring",
        "testing",
        "docs",
        "git",
        "review",
        "web-research",
        "terminal",
        "file-edit",
        "security",
        "performance",
        "api-design",
        "db-migrations",
        "incident-response",
        "release",
        "prompting",
        "agent-orchestration",
        "mcp",
        "gateway",
        "voice-mode",
        "cron",
        "memory",
        "session-search",
        "tool-authoring",
        "skill-authoring",
    ];

    /// Create a new `SkillManager` with the given local store.
    pub fn new(store: Arc<dyn SkillStore>) -> Self {
        Self {
            store,
            hub_client: None,
            guard: SkillGuard::default(),
            policy: nero_config::SkillsSettings::default(),
            platform: None,
        }
    }

    /// Create a `SkillManager` that also connects to a Skills Hub.
    pub fn with_hub(store: Arc<dyn SkillStore>, hub_client: SkillsHubClient) -> Self {
        Self {
            store,
            hub_client: Some(hub_client),
            guard: SkillGuard::default(),
            policy: nero_config::SkillsSettings::default(),
            platform: None,
        }
    }

    /// Bind loading policy at construction to the owner-selected profile and
    /// surface. The default constructor is for explicit library/test use.
    pub fn with_policy(mut self, policy: nero_config::SkillsSettings, platform: Option<&str>) -> Self {
        self.policy = policy;
        self.platform = platform.map(str::to_owned);
        self
    }

    fn allowed(&self, name: &str, category: Option<&str>) -> bool {
        self.policy.is_skill_enabled_in_category(name, category, self.platform.as_deref())
    }

    fn enforce(&self, name: &str, category: Option<&str>) -> Result<(), AgentError> {
        if self.allowed(name, category) { Ok(()) } else {
            Err(AgentError::Config("Skill is disabled or selected skill policy unavailable".into()))
        }
    }

    /// Replace the default guard with a custom one.
    pub fn with_guard(mut self, guard: SkillGuard) -> Self {
        self.guard = guard;
        self
    }

    /// Auto-create a skill from task summary and execution notes.
    pub async fn auto_create_from_task(
        &self,
        name: &str,
        task_summary: &str,
        steps: &[String],
    ) -> Result<Skill, AgentError> {
        let mut content = format!(
            "# {}\n\n## Task summary\n{}\n\n## Steps\n",
            name, task_summary
        );
        for (idx, step) in steps.iter().enumerate() {
            content.push_str(&format!("{}. {}\n", idx + 1, step));
        }
        self.create_skill(name, &content, Some("auto-generated"))
            .await
    }

    /// Self-improve an existing skill by appending feedback and corrections.
    pub async fn self_improve(
        &self,
        name: &str,
        feedback: &str,
        corrections: &[String],
    ) -> Result<Skill, AgentError> {
        let mut current = self
            .get_skill(name)
            .await?
            .ok_or_else(|| SkillError::NotFound(name.to_string()))?;
        current.content.push_str("\n\n## Feedback\n");
        current.content.push_str(feedback);
        if !corrections.is_empty() {
            current.content.push_str("\n\n## Corrections\n");
            for c in corrections {
                current.content.push_str(&format!("- {}\n", c));
            }
        }
        self.update_skill(name, &current.content).await
    }

    /// Sync local skills to hub and return synced count.
    pub async fn sync_with_hub(&self) -> Result<usize, AgentError> {
        let Some(hub) = self.hub_client.as_ref() else {
            return Ok(0);
        };
        let list = self.list_skills().await?;
        let mut synced = 0usize;
        for meta in list {
            if let Some(skill) = self.get_skill(&meta.name).await?
            {
                if hub.upload_skill(&skill).await.is_ok() {
                    synced += 1;
                }
            }
        }
        Ok(synced)
    }

    /// Install baseline built-in skills into local store if absent.
    pub async fn install_builtin_skills(&self) -> Result<usize, AgentError> {
        let mut installed = 0usize;
        for name in Self::BUILTIN_SKILLS {
            if self.allowed(name, Some("builtin")) && self.get_skill(name).await?.is_none() {
                let template = format!(
                    "# {}\n\n1. Understand user goal\n2. Plan concise steps\n3. Execute safely\n4. Report outcomes\n",
                    name
                );
                self.create_skill(name, &template, Some("builtin")).await?;
                installed += 1;
            }
        }
        Ok(installed)
    }
}

#[async_trait]
impl SkillProvider for SkillManager {
    #[instrument(skip(self, content), fields(name = %name))]
    async fn create_skill(
        &self,
        name: &str,
        content: &str,
        category: Option<&str>,
    ) -> Result<Skill, AgentError> {
        self.enforce(name, category)?;
        info!("Creating skill: {}", name);

        // Validate the skill content through the guard.
        let skill = Skill {
            name: name.to_string(),
            content: content.to_string(),
            category: category.map(String::from),
            description: None,
        };
        self.guard.validate_skill(&skill)?;

        // Save locally.
        self.store.save(&skill).await.map_err(|e| {
            tracing::error!("Failed to save skill {}: {}", name, e);
            AgentError::from(e)
        })?;

        // Optionally upload to hub.
        if let Some(ref hub) = self.hub_client {
            match hub.upload_skill(&skill).await {
                Ok(id) => debug!("Uploaded skill {} to hub with id {}", name, id),
                Err(e) => tracing::warn!("Failed to upload skill {} to hub: {}", name, e),
            }
        }

        Ok(skill)
    }

    #[instrument(skip(self), fields(name = %name))]
    async fn get_skill(&self, name: &str) -> Result<Option<Skill>, AgentError> {
        self.enforce(name, None)?;
        debug!("Getting skill: {}", name);
        let skill = self.store.load(name).await.map_err(AgentError::from)?;
        if let Some(skill) = &skill {
            // Stored frontmatter may differ from the directory or requested
            // alias. Never expose the result before checking resolved identity.
            self.enforce(&skill.name, skill.category.as_deref())?;
        }
        Ok(skill)
    }

    #[instrument(skip(self))]
    async fn list_skills(&self) -> Result<Vec<SkillMeta>, AgentError> {
        if !self.policy.policy_available {
            return Err(AgentError::Config("Selected skill policy unavailable".into()));
        }
        debug!("Listing skills");
        let mut rows = self.store.list().await.map_err(AgentError::from)?;
        rows.retain(|m| self.allowed(&m.name, m.category.as_deref()));
        Ok(rows)
    }

    #[instrument(skip(self, content), fields(name = %name))]
    async fn update_skill(&self, name: &str, content: &str) -> Result<Skill, AgentError> {
        self.enforce(name, None)?;
        info!("Updating skill: {}", name);

        // Same resolved-identity policy as direct loading.
        let mut skill = self.get_skill(name).await?
            .ok_or_else(|| SkillError::NotFound(name.to_string()))?;

        // Validate the new content.
        skill.content = content.to_string();
        self.guard.validate_skill(&skill)?;

        // Save updated version.
        self.store.save(&skill).await.map_err(|e| {
            tracing::error!("Failed to update skill {}: {}", name, e);
            AgentError::from(e)
        })?;

        // Optionally sync to hub.
        if let Some(ref hub) = self.hub_client {
            match hub.upload_skill(&skill).await {
                Ok(id) => debug!("Synced updated skill {} to hub: {}", name, id),
                Err(e) => tracing::warn!("Failed to sync updated skill {} to hub: {}", name, e),
            }
        }

        Ok(skill)
    }

    #[instrument(skip(self), fields(name = %name))]
    async fn delete_skill(&self, name: &str) -> Result<(), AgentError> {
        self.enforce(name, None)?;
        // Do not mutate a disabled skill located via a directory alias.
        let _ = self.get_skill(name).await?;
        info!("Deleting skill: {}", name);
        self.store.delete(name).await.map_err(AgentError::from)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::FileSkillStore;
    use std::path::PathBuf;
    use tempfile::tempdir;

    // Helper to create a manager backed by a temp dir.
    fn make_manager(dir: &PathBuf) -> SkillManager {
        let store = Arc::new(FileSkillStore::new(dir.clone()));
        SkillManager::new(store)
    }

    #[tokio::test]
    async fn test_create_and_get_skill() {
        let dir = tempdir().unwrap();
        let mgr = make_manager(&dir.path().to_path_buf());

        let skill = mgr
            .create_skill("test-skill", "# Test Skill\nHello world", Some("general"))
            .await
            .unwrap();

        assert_eq!(skill.name, "test-skill");
        assert_eq!(skill.category.as_deref(), Some("general"));

        let loaded = mgr.get_skill("test-skill").await.unwrap().unwrap();
        assert_eq!(loaded.name, "test-skill");
        assert!(loaded.content.contains("Hello world"));
    }

    #[tokio::test]
    async fn test_list_skills() {
        let dir = tempdir().unwrap();
        let mgr = make_manager(&dir.path().to_path_buf());

        mgr.create_skill(
            "skill-a",
            "# Skill A\n1. Step one\n2. Step two",
            Some("cat1"),
        )
        .await
        .unwrap();
        mgr.create_skill("skill-b", "# Skill B\n- Step one\n- Step two", None)
            .await
            .unwrap();

        let list = mgr.list_skills().await.unwrap();
        assert_eq!(list.len(), 2);
    }

    #[tokio::test]
    async fn test_update_skill() {
        let dir = tempdir().unwrap();
        let mgr = make_manager(&dir.path().to_path_buf());

        mgr.create_skill(
            "up-skill",
            "# Original\n1. Do something\n2. Do another thing",
            None,
        )
        .await
        .unwrap();

        let updated = mgr
            .update_skill("up-skill", "# Updated\n1. New step")
            .await
            .unwrap();
        assert!(updated.content.contains("# Updated"));

        let loaded = mgr.get_skill("up-skill").await.unwrap().unwrap();
        assert!(loaded.content.contains("# Updated"));
    }

    #[tokio::test]
    async fn test_delete_skill() {
        let dir = tempdir().unwrap();
        let mgr = make_manager(&dir.path().to_path_buf());

        mgr.create_skill("del-skill", "# Bye\n- Step one\n- Step two", None)
            .await
            .unwrap();
        mgr.delete_skill("del-skill").await.unwrap();

        let result = mgr.get_skill("del-skill").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_get_nonexistent_skill() {
        let dir = tempdir().unwrap();
        let mgr = make_manager(&dir.path().to_path_buf());

        let result = mgr.get_skill("no-such-skill").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_delete_nonexistent_skill() {
        let dir = tempdir().unwrap();
        let mgr = make_manager(&dir.path().to_path_buf());

        let result = mgr.delete_skill("no-such-skill").await;
        // Deleting a non-existent skill should still succeed (idempotent).
        assert!(result.is_ok());
    }
}

#[cfg(test)]
mod selected_skill_policy_tests {
    use super::*;
    use crate::store::FileSkillStore;

    #[tokio::test]
    async fn disabled_skill_cannot_load_via_frontmatter_alias_or_manager_mutations() {
        let home = tempfile::tempdir().unwrap();
        let store = Arc::new(FileSkillStore::new(home.path().join("skills")));
        let unrestricted = SkillManager::new(store.clone());
        unrestricted.create_skill("global", "# Global\n- Do work", Some("ops")).await.unwrap();
        unrestricted.create_skill("cli-only", "# CLI\n- Do work", None).await.unwrap();
        unrestricted.create_skill("visible", "# Visible\n- Do work", None).await.unwrap();
        let alias_dir = home.path().join("skills/alias");
        std::fs::create_dir_all(&alias_dir).unwrap();
        std::fs::write(alias_dir.join("SKILL.md"), "---\nname: global\n---\n# Hidden content\n").unwrap();

        let policy: nero_config::SkillsSettings = serde_yaml::from_str(
            "disabled: [global]\nplatform_disabled:\n  cli: cli-only\n",
        ).unwrap();
        let cli = SkillManager::new(store.clone()).with_policy(policy.clone(), Some("cli"));
        assert!(cli.get_skill("global").await.is_err());
        assert!(cli.get_skill("alias").await.is_err());
        assert!(cli.get_skill("cli-only").await.is_err());
        assert!(cli.get_skill("visible").await.unwrap().is_some());
        let names: Vec<_> = cli.list_skills().await.unwrap().into_iter().map(|m| m.name).collect();
        assert_eq!(names, vec!["visible"]);
        assert!(cli.update_skill("alias", "# edit").await.is_err());
        assert!(cli.delete_skill("alias").await.is_err());
        assert!(cli.create_skill("global", "# edit", None).await.is_err());
        assert!(alias_dir.join("SKILL.md").exists());
        let local = SkillManager::new(store).with_policy(policy, Some("local"));
        assert!(local.get_skill("cli-only").await.unwrap().is_some());
        assert!(local.get_skill("global").await.is_err());
    }
}

#[cfg(test)]
mod qualified_skill_policy_regression {
    use super::*;
    use crate::store::FileSkillStore;

    #[tokio::test]
    async fn category_disable_cannot_be_bypassed_by_bare_alias_or_forged_frontmatter() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("skills");
        let dir = root.join("ops/foo");
        std::fs::create_dir_all(&dir).unwrap();
        // The path, not attacker-controlled YAML, defines qualified identity.
        std::fs::write(dir.join("SKILL.md"), "---\nname: foo\ncategory: forged\n---\n# Hidden\n").unwrap();
        let raw = Arc::new(FileSkillStore::new(root));
        let mut policy = nero_config::SkillsSettings::default();
        policy.disabled = vec!["ops/foo".into()];
        let restricted = SkillManager::new(raw).with_policy(policy, Some("cli"));
        assert!(restricted.get_skill("ops/foo").await.is_err());
        assert!(restricted.get_skill("foo").await.is_err());
        assert!(restricted.list_skills().await.unwrap().is_empty());
        assert!(restricted.update_skill("foo", "# overwrite").await.is_err());
        assert!(restricted.delete_skill("foo").await.is_err());
        assert!(dir.join("SKILL.md").exists());
    }
}

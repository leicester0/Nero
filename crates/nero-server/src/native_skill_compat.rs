//! Explicit selected-profile compatibility metadata review, never activation,
//! skill text, broad inventory, model/plugin execution or mutation.
use crate::native_chat::ProfileStamp;
use crate::native_settings::read_private_profile;
use nero_agent::session_scope::{
    open_existing_http_db, snapshot_http_session, ScopeError, SessionDbIdentity,
};
use nero_config::{GatewayConfig, SkillsSettings};
use nero_core::SkillProvider;
use nero_skills::{FileSkillStore, SkillManager};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(120);
#[derive(Clone)]
struct Scope {
    home: PathBuf,
    identity: SessionDbIdentity,
    session: Option<(String, [u8; 32])>,
}
impl Scope {
    fn capture(home: &Path, session: Option<&str>) -> Result<Self, ScopeError> {
        let (_, identity) = open_existing_http_db(home, false)?;
        let session = if let Some(id) = session {
            let snapshot = snapshot_http_session(home, id)?;
            if snapshot.identity != identity {
                return Err(ScopeError::Conflict);
            }
            Some((id.to_owned(), snapshot.revision))
        } else {
            None
        };
        Ok(Self {
            home: home.into(),
            identity,
            session,
        })
    }
    fn current(&self, home: &Path, session: Option<&str>) -> Result<(), ScopeError> {
        if self.home != home || self.session.as_ref().map(|(id, _)| id.as_str()) != session {
            return Err(ScopeError::Conflict);
        }
        let (_, identity) = open_existing_http_db(home, false)?;
        if identity != self.identity {
            return Err(ScopeError::Conflict);
        }
        if let Some((id, revision)) = &self.session {
            let snapshot = snapshot_http_session(home, id)?;
            if snapshot.identity != identity || &snapshot.revision != revision {
                return Err(ScopeError::Conflict);
            }
        }
        Ok(())
    }
}
pub struct SkillSelection {
    scope: Scope,
    stamp: ProfileStamp,
    policy: SkillsSettings,
    choices: Vec<String>,
    expires: Instant,
}
impl SkillSelection {
    pub fn load(home: &Path, session: Option<&str>) -> Result<Self, ScopeError> {
        Self::load_scoped(home, session, None)
    }
    fn load_scoped(
        home: &Path,
        session: Option<&str>,
        loaded: Option<&GatewayConfig>,
    ) -> Result<Self, ScopeError> {
        let scope = Scope::capture(home, session)?;
        let private = read_private_profile(home, loaded).map_err(|_| ScopeError::Unavailable)?;
        if private.identity != scope.identity {
            return Err(ScopeError::Conflict);
        }
        let choices = private.choices();
        let policy = private.skills.ok_or(ScopeError::Unavailable)?;
        scope.current(home, session)?;
        Ok(Self {
            scope,
            stamp: private.stamp,
            policy,
            choices,
            expires: Instant::now() + TTL,
        })
    }
    pub fn choices(&self) -> &[String] {
        &self.choices
    }
    pub fn expires(&self) -> Instant {
        self.expires
    }
    pub async fn review(
        self,
        home: &Path,
        session: Option<&str>,
        name: &str,
    ) -> Result<SkillReport, ScopeError> {
        self.review_scoped(home, session, name, None).await
    }
    async fn review_scoped(
        self,
        home: &Path,
        session: Option<&str>,
        name: &str,
        loaded: Option<&GatewayConfig>,
    ) -> Result<SkillReport, ScopeError> {
        if self.expires <= Instant::now() {
            return Err(ScopeError::Conflict);
        }
        self.scope.current(home, session)?;
        let name = name.trim();
        // Bare names only; no path, env ref or arbitrary credential-like label.
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(ScopeError::Invalid);
        }
        let private = read_private_profile(home, loaded).map_err(|_| ScopeError::Unavailable)?;
        if private.identity != self.scope.identity
            || private.stamp != self.stamp
            || private.skills.as_ref() != Some(&self.policy)
        {
            return Err(ScopeError::Conflict);
        }
        if !private.allowed_name(name) {
            return Err(ScopeError::Invalid);
        }
        drop(private);
        // Existing reviewed API resolves only the explicitly named local
        // skill through the bounded ambiguity-checking resolver. No list()
        // inventory; no hub, plugin provider or execution capability.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let root = std::fs::symlink_metadata(home.join("skills"))
                .map_err(|_| ScopeError::Unavailable)?;
            if !root.is_dir()
                || root.file_type().is_symlink()
                || root.uid() != unsafe { libc::geteuid() }
                || root.mode() & 0o022 != 0
            {
                return Err(ScopeError::Unavailable);
            }
        }
        #[cfg(not(unix))]
        {
            return Err(ScopeError::Unavailable);
        }
        let manager = SkillManager::new(Arc::new(FileSkillStore::new(home.join("skills"))))
            .with_policy(self.policy.clone(), Some("local"));
        let raw = manager
            .skill_compatibility_summary(name)
            .await
            .map_err(|_| ScopeError::Unavailable)?;
        let projected = SkillReport::project(name, &raw)?;
        let current = read_private_profile(home, loaded).map_err(|_| ScopeError::Unavailable)?;
        if current.identity != self.scope.identity
            || current.stamp != self.stamp
            || current.skills.as_ref() != Some(&self.policy)
        {
            return Err(ScopeError::Conflict);
        }
        self.scope.current(home, session)?;
        if self.expires <= Instant::now() {
            return Err(ScopeError::Conflict);
        }
        Ok(projected)
    }
}
#[derive(Clone)]
pub struct SkillReport {
    pub name: String,
    pub status: &'static str,
    pub declarations: usize,
    pub counts: Vec<(&'static str, usize)>,
    pub advisory_lint: AdvisoryLint,
}

/// Fixed source-lint labels and bounded counts only. Do not pass arbitrary
/// fields or messages through from a skill, a future provider, or a plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvisoryLint {
    pub finding_count: usize,
    pub findings: Vec<LintFinding>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LintFinding {
    pub label: &'static str,
    pub severity: &'static str,
    pub count: usize,
}
impl AdvisoryLint {
    fn project(raw: &serde_json::Value) -> Result<Self, ScopeError> {
        // The reviewed native lint implementation has a finite, closed set of
        // rules and each has a bounded maximum count. Unknown schema changes
        // are rejected rather than rendered as trustworthy findings.
        const RULES: [(&str, &str, &str, &str, u64); 9] = [
            ("name-format", "error", "Name format", "Error", 1),
            ("description-length", "warning", "Description length", "Warning", 1),
            ("description-marketing", "warning", "Description wording", "Warning", 1),
            ("missing-metadata", "warning", "Missing metadata fields", "Warning", 3),
            ("platforms-value", "warning", "Platform declaration value", "Warning", 1),
            ("oversized-body", "warning", "Body length", "Warning", 1),
            ("shell-utility-reference", "warning", "Shell utility references", "Warning", 9),
            ("missing-section", "warning", "Missing usage section", "Warning", 1),
            ("incident-log-shape", "warning", "Incident-log structure", "Warning", 1),
        ];
        const MAX_TOTAL: u64 = 19;
        if raw.as_object().is_none_or(|m| m.len() != 6)
            || raw["scope"].as_str() != Some("advisory_source_only")
            || raw["description_budget_chars"].as_u64() != Some(60)
            || raw["body_budget_chars"].as_u64() != Some(24_000)
            || raw["limitations"].as_str() != Some("No safety verdict, attached file review, execution, compatibility guarantee or automatic edits.")
        {
            return Err(ScopeError::Unavailable);
        }
        let expected = raw["finding_count"].as_u64().ok_or(ScopeError::Unavailable)?;
        let findings = raw["findings"].as_array().ok_or(ScopeError::Unavailable)?;
        if expected > MAX_TOTAL || findings.len() > RULES.len() {
            return Err(ScopeError::Unavailable);
        }
        let mut seen = [false; RULES.len()];
        let mut total = 0;
        let mut projected = Vec::with_capacity(findings.len());
        for finding in findings {
            if finding.as_object().is_none_or(|m| m.len() != 3) {
                return Err(ScopeError::Unavailable);
            }
            let rule = finding["rule"].as_str().ok_or(ScopeError::Unavailable)?;
            let severity = finding["severity"].as_str().ok_or(ScopeError::Unavailable)?;
            let count = finding["count"].as_u64().ok_or(ScopeError::Unavailable)?;
            let index = RULES.iter().position(|r| r.0 == rule && r.1 == severity)
                .ok_or(ScopeError::Unavailable)?;
            let (_, _, label, severity, max) = RULES[index];
            if seen[index] || count == 0 || count > max {
                return Err(ScopeError::Unavailable);
            }
            seen[index] = true;
            total += count;
            projected.push(LintFinding { label, severity, count: count as usize });
        }
        if total != expected {
            return Err(ScopeError::Unavailable);
        }
        Ok(Self { finding_count: total as usize, findings: projected })
    }
}
impl SkillReport {
    fn project(name: &str, raw: &serde_json::Value) -> Result<Self, ScopeError> {
        let status = match raw["status"].as_str() {
            Some("needs_owner_review") => "Needs owner review",
            Some("text_candidate_unverified") => "Text candidate (unverified)",
            _ => return Err(ScopeError::Unavailable),
        };
        if raw["markdown"].as_str() != Some("local_private_skill_present") {
            return Err(ScopeError::Unavailable);
        }
        let declarations = raw["declared_requirement_fields"]
            .as_array()
            .ok_or(ScopeError::Unavailable)?
            .len();
        if declarations > 256 {
            return Err(ScopeError::Unavailable);
        }
        let counts = [
            ("reference_text_candidates", "Reference text candidates"),
            ("template_text_candidates", "Template text candidates"),
            (
                "executable_or_script_artifacts",
                "Script / executable artifacts",
            ),
            ("dependency_manifests", "Dependency manifests"),
            ("unsupported_assets", "Unsupported assets"),
            ("other_unsupported_files", "Other unsupported files"),
            ("unreviewed_entries", "Unreviewed entries"),
        ]
        .into_iter()
        .map(|(key, label)| {
            let count = raw["artifact_counts"][key]
                .as_u64()
                .ok_or(ScopeError::Unavailable)?;
            if count > 10_000 {
                return Err(ScopeError::Unavailable);
            }
            Ok((label, count as usize))
        })
        .collect::<Result<Vec<_>, ScopeError>>()?;
        Ok(Self {
            name: name.into(),
            status,
            declarations,
            counts,
            advisory_lint: AdvisoryLint::project(&raw["advisory_lint"])?,
        })
    }
}

#[derive(Clone)]
pub(crate) enum SkillView {
    Start { token: String },
    Choose { token: String, choices: Vec<String> },
    Report(SkillReport),
}
enum Phase {
    Start,
    Choose(SkillSelection),
}
struct Pending {
    scope: Scope,
    token: String,
    tabs: Vec<i64>,
    active: Option<i64>,
    expires: Instant,
    phase: Phase,
}
#[derive(Default)]
pub(crate) struct Flow {
    pending: Option<Pending>,
    generation: u64,
}
impl Flow {
    pub fn clear(&mut self) {
        self.pending = None;
        self.generation = self.generation.wrapping_add(1);
    }
    pub fn begin(
        &mut self,
        home: &Path,
        session: Option<&str>,
        tabs: Vec<i64>,
        active: Option<i64>,
    ) -> Result<SkillView, ScopeError> {
        self.clear();
        let scope = Scope::capture(home, session)?;
        let token = uuid::Uuid::new_v4().to_string();
        self.pending = Some(Pending {
            scope,
            token: token.clone(),
            tabs,
            active,
            expires: Instant::now() + TTL,
            phase: Phase::Start,
        });
        Ok(SkillView::Start { token })
    }
    fn take(
        &mut self,
        home: &Path,
        session: Option<&str>,
        token: &str,
    ) -> Result<Pending, ScopeError> {
        let p = self.pending.take().ok_or(ScopeError::Conflict)?;
        if p.token != token || p.expires <= Instant::now() {
            return Err(ScopeError::Conflict);
        }
        p.scope.current(home, session)?;
        Ok(p)
    }
    pub fn load(
        &mut self,
        home: &Path,
        session: Option<&str>,
        token: &str,
        loaded: &GatewayConfig,
    ) -> Result<(Vec<i64>, Option<i64>, SkillView), ScopeError> {
        let p = self.take(home, session, token)?;
        if !matches!(p.phase, Phase::Start) {
            return Err(ScopeError::Conflict);
        }
        let selection = SkillSelection::load_scoped(home, session, Some(loaded))?;
        p.scope.current(home, session)?;
        let token = uuid::Uuid::new_v4().to_string();
        let choices = selection.choices().to_vec();
        let tabs = p.tabs.clone();
        let active = p.active;
        self.pending = Some(Pending {
            scope: p.scope,
            tabs: p.tabs,
            active,
            token: token.clone(),
            expires: Instant::now() + TTL,
            phase: Phase::Choose(selection),
        });
        Ok((tabs, active, SkillView::Choose { token, choices }))
    }
    pub fn take_selection(
        &mut self,
        home: &Path,
        session: Option<&str>,
        token: &str,
    ) -> Result<(SkillSelection, Vec<i64>, Option<i64>, u64), ScopeError> {
        let p = self.take(home, session, token)?;
        let Phase::Choose(selection) = p.phase else {
            return Err(ScopeError::Conflict);
        };
        Ok((selection, p.tabs, p.active, self.generation))
    }
    pub fn current(&self, generation: u64) -> bool {
        self.generation == generation
    }
}
pub(crate) async fn review_web(
    selection: SkillSelection,
    home: &Path,
    session: Option<&str>,
    name: &str,
    loaded: &GatewayConfig,
) -> Result<SkillReport, ScopeError> {
    selection
        .review_scoped(home, session, name, Some(loaded))
        .await
}


#[cfg(test)]
mod lint_projection_tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> serde_json::Value {
        json!({
            "scope":"advisory_source_only",
            "finding_count":4,
            "description_budget_chars":60,
            "body_budget_chars":24_000,
            "findings":[
                {"rule":"name-format","severity":"error","count":1},
                {"rule":"missing-metadata","severity":"warning","count":3},
            ],
            "limitations":"No safety verdict, attached file review, execution, compatibility guarantee or automatic edits."
        })
    }
    #[test]
    fn advisory_lint_projection_refuses_unknown_or_unbounded_report() {
        let valid=fixture();
        let projected=AdvisoryLint::project(&valid).unwrap();
        assert_eq!(projected.finding_count,4);
        assert_eq!(projected.findings,vec![
            LintFinding{label:"Name format",severity:"Error",count:1},
            LintFinding{label:"Missing metadata fields",severity:"Warning",count:3},
        ]);
        for (path,value) in [
            ("/scope",json!("arbitrary")),
            ("/finding_count",json!(5)),
            ("/finding_count",json!(20)),
            ("/description_budget_chars",json!(61)),
            ("/body_budget_chars",json!(24_001)),
            ("/limitations",json!("PRIVATE_SENTINEL")),
            ("/findings/0/rule",json!("PRIVATE_SENTINEL")),
            ("/findings/0/severity",json!("warning")),
            ("/findings/0/count",json!(0)),
            ("/findings/1/count",json!(4)),
            ("/findings/0",json!({"rule":"name-format","severity":"error","count":1,"source":"PRIVATE_SENTINEL"})),
            ("/findings",json!(vec![json!({"rule":"name-format","severity":"error","count":1}); 10])),
            ("/findings/1",json!({"rule":"name-format","severity":"error","count":1})),
        ] {
            let mut invalid=valid.clone();
            *invalid.pointer_mut(path).unwrap()=value;
            assert!(AdvisoryLint::project(&invalid).is_err(),"{path}");
        }
        let mut invalid=valid.clone();
        invalid["raw_content"]=json!("PRIVATE_SENTINEL");
        assert!(AdvisoryLint::project(&invalid).is_err());
        let mut duplicate=valid.clone();
        duplicate["finding_count"]=json!(2);
        duplicate["findings"]=json!([
            {"rule":"name-format","severity":"error","count":1},
            {"rule":"name-format","severity":"error","count":1},
        ]);
        assert!(AdvisoryLint::project(&duplicate).is_err());
        let mut empty=valid;
        empty["finding_count"]=json!(0);
        empty["findings"]=json!([]);
        assert_eq!(AdvisoryLint::project(&empty).unwrap().finding_count,0);
    }
}

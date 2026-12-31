//! Read-only owner's planning board projection. No task mutation, worker
//! readiness probe, Git command, project content read, or background scan.
//! The owner chooses the registered project explicitly in a conversation.
//! The board remains planning metadata; nothing authorizes execution.
use nero_agent::session_scope::{snapshot_http_session, SessionDbIdentity};
use nero_config::project_registry::{ProjectStatus, ProjectStore, ProjectSummary};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const CHOICE_TTL: Duration = Duration::from_secs(120);
pub const SNAPSHOT_TTL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct TaskChoice {
    pub id: String,
    pub name: String,
}
#[derive(Clone)]
pub struct TaskRow {
    pub id: String,
    pub title: String,
    pub role: &'static str,
    pub state: &'static str,
    pub dependency_count: usize,
    pub candidate: Option<CandidateView>,
    pub candidate_evidence: Option<CandidateEvidenceView>,
}
/// Fixed owner-recorded metadata only; never a worker status or approval.
#[derive(Clone)]
pub struct CandidateView {
    pub label: &'static str,
    pub commit: String,
    pub source: Option<String>,
}
/// Fixed count-only owner evidence for one exact candidate revision.
#[derive(Clone)]
pub struct CandidateEvidenceView {
    pub developer_revision: u64,
    pub owner_recorded_complete: bool,
    pub tester: CandidateRoleView,
    pub reviewer: CandidateRoleView,
}
#[derive(Clone)]
pub struct CandidateRoleView {
    pub label: &'static str,
    pub completed_exact: usize,
    pub pending: usize,
    pub cancelled: usize,
    pub legacy: usize,
    pub different_candidate: usize,
    pub missing: bool,
}
impl CandidateEvidenceView {
    pub fn status(&self) -> &'static str {
        if self.owner_recorded_complete {
            "Required owner-recorded evidence present"
        } else {
            "Required owner-recorded evidence incomplete"
        }
    }
}
impl CandidateRoleView {
    /// Same fixed wording across native renderers; only numeric data enters.
    pub fn count_lines(&self) -> [String; 3] {
        [
            format!("Exact completed: {} · Pending: {}", self.completed_exact, self.pending),
            format!("Cancelled: {} · Legacy without handoff: {} · Different candidate: {}", self.cancelled, self.legacy, self.different_candidate),
            format!("Required evidence missing: {}", if self.missing { "Yes" } else { "No" }),
        ]
    }
}
#[derive(Clone)]
pub struct TaskSnapshot {
    pub project_id: String,
    pub project_name: String,
    pub rows: Vec<TaskRow>,
}
#[derive(Clone)]
struct Scope {
    home: PathBuf,
    session: String,
    db: SessionDbIdentity,
    revision: [u8; 32],
}
impl Scope {
    fn capture(home: &Path, session: &str) -> Result<Self, &'static str> {
        let snapshot = snapshot_http_session(home, session)
            .map_err(|_| "Selected conversation unavailable.")?;
        Ok(Self {
            home: home.to_path_buf(),
            session: session.into(),
            db: snapshot.identity,
            revision: snapshot.revision,
        })
    }
    fn validate(&self, home: &Path, session: &str) -> Result<(), &'static str> {
        if self.home != home || self.session != session {
            return Err("Selected conversation changed.");
        }
        let snapshot = snapshot_http_session(home, session)
            .map_err(|_| "Selected conversation unavailable.")?;
        if self.db != snapshot.identity || self.revision != snapshot.revision {
            return Err("Selected conversation changed.");
        }
        Ok(())
    }
}
/// An explicit project chooser; no raw paths in its projection. One-use choice
/// snapshot is bound to exact owner-local conversation and project registry.
pub struct TaskSelection {
    scope: Scope,
    projects: Vec<ProjectSummary>,
    expires: Instant,
}
impl TaskSelection {
    pub fn choose(home: &Path, session: &str) -> Result<Self, &'static str> {
        let scope = Scope::capture(home, session)?;
        let projects = ProjectStore::open(home)
            .and_then(|s| s.list())
            .map_err(|_| "Project registry unavailable.")?
            .into_iter()
            .filter(|p| p.status == ProjectStatus::Ready)
            .collect();
        scope.validate(home, session)?;
        Ok(Self {
            scope,
            projects,
            expires: Instant::now() + CHOICE_TTL,
        })
    }
    pub fn choices(&self) -> Vec<TaskChoice> {
        self.projects
            .iter()
            .map(|p| TaskChoice {
                id: p.id.clone(),
                name: p.name.clone(),
            })
            .collect()
    }
    pub fn expires(&self) -> Instant {
        self.expires
    }
    #[cfg(unix)]
    pub fn load(
        self,
        home: &Path,
        session: &str,
        project: &str,
    ) -> Result<TaskSnapshot, &'static str> {
        if self.expires <= Instant::now() {
            return Err("Project selection expired.");
        }
        self.scope.validate(home, session)?;
        let chosen = self
            .projects
            .iter()
            .find(|p| p.id == project)
            .ok_or("Project selection not accepted.")?;
        let store = ProjectStore::open(home).map_err(|_| "Project registry unavailable.")?;
        let current = store
            .status(project)
            .map_err(|_| "Project selection unavailable.")?;
        if &current != chosen {
            return Err("Project registration changed.");
        }
        let (tasks, evidence) = store
            .list_project_tasks_with_candidate_evidence(project)
            .map_err(|_| "Owner task board unavailable.")?;
        // Only owner-approved planning metadata and exact owner-recorded
        // candidate identities. No planned commit, worker path, description,
        // raw evidence digest, or runtime/execution flags.
        let rows = project_rows(project, &tasks, &evidence)?;
        if store
            .status(project)
            .map_err(|_| "Project selection unavailable.")?
            != current
        {
            return Err("Project registration changed.");
        }
        self.scope.validate(home, session)?;
        if self.expires <= Instant::now() {
            return Err("Project selection expired.");
        }
        Ok(TaskSnapshot {
            project_id: current.id,
            project_name: current.name,
            rows,
        })
    }
    #[cfg(not(unix))]
    pub fn load(
        self,
        _home: &Path,
        _session: &str,
        _project: &str,
    ) -> Result<TaskSnapshot, &'static str> {
        Err("Owner task board unavailable on this platform.")
    }
}

#[cfg(unix)]
fn project_rows(
    project: &str,
    tasks: &[nero_config::project_registry::TaskSummary],
    evidence: &[nero_config::project_registry::CandidateEvidenceReport],
) -> Result<Vec<TaskRow>, &'static str> {
    use nero_config::project_registry::{TaskRole, TaskState};
    let invalid = "Owner candidate metadata unavailable.";
    fn commit_id(value: &str) -> bool {
        matches!(value.len(), 40 | 64)
            && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    use nero_config::project_registry::CandidateRoleEvidence;
    let role_view = |role: &CandidateRoleEvidence, expected_role, label| {
        let counts = [role.completed_exact, role.pending, role.cancelled,
            role.legacy_without_handoff, role.different_candidate];
        if role.role != expected_role || counts.iter().any(|n| *n > tasks.len())
            || counts.iter().sum::<usize>() > tasks.len()
            || role.missing_required_evidence != (role.completed_exact == 0)
        {
            return Err(invalid);
        }
        Ok(CandidateRoleView {
            label, completed_exact: role.completed_exact, pending: role.pending,
            cancelled: role.cancelled, legacy: role.legacy_without_handoff,
            different_candidate: role.different_candidate,
            missing: role.missing_required_evidence,
        })
    };
    if evidence.len() != tasks.iter().filter(|t| t.candidate_commit.is_some()).count() {
        return Err(invalid);
    }
    tasks.iter().map(|task| {
        if task.plan.project_id != project {
            return Err(invalid);
        }
        let candidate = match (&task.candidate_commit, &task.candidate_handoff) {
            (None, None) => None, // Legacy planning/evidence never implies a candidate.
            (Some(commit), None) => {
                if task.plan.role != TaskRole::Developer
                    || task.state != TaskState::OwnerRecordedComplete
                    || !commit_id(commit) {
                    return Err(invalid);
                }
                Some(CandidateView {
                    label: "Owner-recorded developer candidate",
                    commit: commit.clone(),
                    source: None,
                })
            }
            (None, Some(handoff)) => {
                if !matches!(task.plan.role, TaskRole::Tester | TaskRole::Reviewer)
                    || task.state == TaskState::Proposed
                    || task.plan.commit != handoff.commit
                    || !commit_id(&handoff.commit)
                    || !task.plan.dependencies.contains(&handoff.developer_task_id)
                    || !tasks.iter().any(|developer| {
                        developer.plan.project_id == project
                            && developer.plan.id == handoff.developer_task_id
                            && developer.plan.role == TaskRole::Developer
                            && developer.state == TaskState::OwnerRecordedComplete
                            && developer.revision == handoff.developer_revision
                            && developer.candidate_commit.as_deref() == Some(handoff.commit.as_str())
                    })
                {
                    return Err(invalid);
                }
                Some(CandidateView {
                    label: if task.state == TaskState::Cancelled {
                        "Historical candidate input (cancelled)"
                    } else {
                        "Owner-reviewed candidate input"
                    },
                    commit: handoff.commit.clone(),
                    source: Some(format!(
                        "Developer task {} · revision {}",
                        handoff.developer_task_id, handoff.developer_revision
                    )),
                })
            }
            (Some(_), Some(_)) => return Err(invalid),
        };
        let candidate_evidence = if let Some(commit) = &task.candidate_commit {
            let mut matches = evidence.iter().filter(|report| report.developer_task_id == task.plan.id);
            let report = matches.next().ok_or(invalid)?;
            if matches.next().is_some() || report.project_id != project
                || report.developer_revision != task.revision
                || report.developer_state != TaskState::OwnerRecordedComplete
                || report.candidate_commit.as_deref() != Some(commit.as_str())
                || report.actual_test_execution_verified || report.runtime_isolation_verified
                || report.release_ready || report.merge_authorized || report.execution_authorized
                || report.owner_recorded_evidence_complete
                    != (!report.tester.missing_required_evidence && !report.reviewer.missing_required_evidence)
            {
                return Err(invalid);
            }
            Some(CandidateEvidenceView {
                developer_revision: report.developer_revision,
                owner_recorded_complete: report.owner_recorded_evidence_complete,
                tester: role_view(&report.tester, TaskRole::Tester, "Tester")?,
                reviewer: role_view(&report.reviewer, TaskRole::Reviewer, "Reviewer")?,
            })
        } else { None };
        Ok(TaskRow {
            id: task.plan.id.clone(),
            title: task.plan.title.clone(),
            role: match task.plan.role {
                TaskRole::Developer => "Developer",
                TaskRole::Tester => "Tester",
                TaskRole::Reviewer => "Reviewer",
            },
            state: match task.state {
                TaskState::Proposed => "Planned",
                TaskState::PlanReviewed => "Approved for planning",
                TaskState::OwnerRecordedComplete => "Owner-recorded evidence",
                TaskState::Cancelled => "Cancelled",
            },
            dependency_count: task.plan.dependencies.len(),
            candidate,
            candidate_evidence,
        })
    }).collect()
}

/// Web one-use in-memory flow; no paths, session/profile or project ID supplied
/// by a form. The host token is consumed even if forged or stale.
pub(crate) struct TaskWebChoice {
    pub token: String,
    pub choice: TaskChoice,
}
pub(crate) enum TaskView {
    Start { token: String },
    Choose { choices: Vec<TaskWebChoice> },
    Snapshot(TaskSnapshot),
}
enum Phase {
    Start {
        token: String,
    },
    Choose {
        selection: TaskSelection,
        ids: Vec<(String, String)>,
    },
}
struct Pending {
    scope: Scope,
    tabs: Vec<i64>,
    active: Option<i64>,
    expires: Instant,
    phase: Phase,
}
#[derive(Default)]
pub(crate) struct Flow {
    pending: Option<Pending>,
}
impl Flow {
    pub fn clear(&mut self) {
        self.pending = None;
    }
    pub fn begin(
        &mut self,
        home: &Path,
        session: &str,
        tabs: Vec<i64>,
        active: Option<i64>,
    ) -> Result<TaskView, &'static str> {
        let scope = Scope::capture(home, session)?;
        let token = uuid::Uuid::new_v4().to_string();
        self.pending = Some(Pending {
            scope,
            tabs,
            active,
            expires: Instant::now() + CHOICE_TTL,
            phase: Phase::Start {
                token: token.clone(),
            },
        });
        Ok(TaskView::Start { token })
    }
    fn take(&mut self, home: &Path, session: &str) -> Result<Pending, &'static str> {
        let p = self.pending.take().ok_or("No project selection pending.")?;
        if p.expires <= Instant::now() {
            return Err("Project selection expired.");
        }
        p.scope.validate(home, session)?;
        Ok(p)
    }
    pub fn choose(
        &mut self,
        home: &Path,
        session: &str,
        token: &str,
    ) -> Result<(Vec<i64>, Option<i64>, TaskView), &'static str> {
        let pending = self.take(home, session)?;
        let Phase::Start { token: expected } = pending.phase else {
            return Err("Project selection not accepted.");
        };
        if expected != token {
            return Err("Project selection not accepted.");
        }
        let selection = TaskSelection::choose(home, session)?;
        pending.scope.validate(home, session)?;
        let mut ids = Vec::new();
        let choices = selection
            .choices()
            .into_iter()
            .map(|choice| {
                let token = uuid::Uuid::new_v4().to_string();
                ids.push((token.clone(), choice.id.clone()));
                TaskWebChoice { token, choice }
            })
            .collect();
        let tabs = pending.tabs.clone();
        let active = pending.active;
        self.pending = Some(Pending {
            scope: pending.scope,
            tabs: pending.tabs,
            active,
            expires: Instant::now() + CHOICE_TTL,
            phase: Phase::Choose { selection, ids },
        });
        Ok((tabs, active, TaskView::Choose { choices }))
    }
    pub fn select(
        &mut self,
        home: &Path,
        session: &str,
        token: &str,
    ) -> Result<(Vec<i64>, Option<i64>, TaskView), &'static str> {
        let pending = self.take(home, session)?;
        let Phase::Choose { selection, ids } = pending.phase else {
            return Err("Project selection not accepted.");
        };
        let id = ids
            .into_iter()
            .find(|(candidate, _)| candidate == token)
            .ok_or("Project selection not accepted.")?
            .1;
        let data = selection.load(home, session, &id)?;
        pending.scope.validate(home, session)?;
        Ok((pending.tabs, pending.active, TaskView::Snapshot(data)))
    }
}

//! Owner-local durable planning board, not a worker executor. Every mutation
//! consumes a short-lived, non-serializable exact owner review and uses CAS.
//! No status grants shell, filesystem, network, provider, or merge permission.
use super::{
    overlaps, unix::open_regular, valid_id, valid_path, Identity, ProjectError, ProjectStore,
};
use rustix::fs::{self, OFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

mod workflow;
pub use workflow::{SoftwareDeliveryProjection, SoftwareDeliverySelection, WorkflowSlot, WorkflowSlotState};

const BOARD: &str = "project.tasks.json";
const LOCK: &str = "project.tasks.lock";
const MAX_BYTES: usize = 1024 * 1024;
const MAX_TASKS: usize = 256;
const MAX_DEPS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRole {
    Developer,
    Tester,
    Reviewer,
}
impl TaskRole {
    pub fn parse(value: &str) -> Result<Self, ProjectError> {
        match value {
            "developer" => Ok(Self::Developer),
            "tester" => Ok(Self::Tester),
            "reviewer" => Ok(Self::Reviewer),
            _ => Err(ProjectError::Invalid),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Proposed,
    PlanReviewed,
    OwnerRecordedComplete,
    Cancelled,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPlan {
    pub id: String,
    pub project_id: String,
    pub role: TaskRole,
    pub title: String,
    pub description: String,
    pub worker_directory: PathBuf,
    pub commit: String,
    pub dependencies: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskRecord {
    plan: TaskPlan,
    project_directory: PathBuf,
    project_identity: Identity,
    worker_identity: Identity,
    state: TaskState,
    revision: u64,
    evidence_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidate_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidate_handoff: Option<CandidateHandoff>,
}
/// Exact owner-recorded input from a completed developer task. This binds
/// commit identity, not code quality, ancestry, execution or approval to merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateHandoff {
    pub developer_task_id: String,
    pub developer_revision: u64,
    pub commit: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskSummary {
    pub plan: TaskPlan,
    pub state: TaskState,
    pub revision: u64,
    pub evidence_sha256: Option<String>,
    pub candidate_commit: Option<String>,
    pub candidate_handoff: Option<CandidateHandoff>,
    /// These are intentionally false: status is owner-declared planning only.
    pub runtime_isolation_verified: bool,
    pub execution_authorized: bool,
}
/// Owner-local evidence inventory, not an execution or release decision.
/// Counts exclude other projects and tasks not naming the selected developer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CandidateRoleEvidence {
    pub role: TaskRole,
    pub completed_exact: usize,
    pub pending: usize,
    pub cancelled: usize,
    pub legacy_without_handoff: usize,
    pub different_candidate: usize,
    pub missing_required_evidence: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CandidateEvidenceReport {
    pub project_id: String,
    pub developer_task_id: String,
    pub developer_revision: u64,
    pub developer_state: TaskState,
    pub candidate_commit: Option<String>,
    pub tester: CandidateRoleEvidence,
    pub reviewer: CandidateRoleEvidence,
    pub owner_recorded_evidence_complete: bool,
    pub actual_test_execution_verified: bool,
    pub runtime_isolation_verified: bool,
    pub release_ready: bool,
    pub merge_authorized: bool,
    pub execution_authorized: bool,
    pub meaning: &'static str,
}
impl TaskRecord {
    fn summary(&self) -> TaskSummary {
        TaskSummary {
            plan: self.plan.clone(),
            state: self.state,
            revision: self.revision,
            evidence_sha256: self.evidence_sha256.clone(),
            candidate_commit: self.candidate_commit.clone(),
            candidate_handoff: self.candidate_handoff.clone(),
            runtime_isolation_verified: false,
            execution_authorized: false,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Board {
    version: u32,
    profile: Identity,
    profile_path: PathBuf,
    revision: u64,
    tasks: Vec<TaskRecord>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskChange {
    ReviewPlan,
    ReviewCandidate { developer_task_id: String },
    RecordOwnerEvidence { sha256: String },
    RecordDeveloperCandidate { sha256: String, commit: String },
    Cancel,
}
/// Opaque, scoped mutation proposal. Host CLI displays exact result and asks
/// for confirmation. No model tool, HTTP route, or automatic execution.
pub struct TaskProposal {
    profile: Identity,
    profile_path: PathBuf,
    board_revision: u64,
    previous: Option<TaskRecord>,
    next: TaskRecord,
    reviewed_at: Instant,
}
impl TaskProposal {
    pub fn preview(&self) -> TaskSummary {
        self.next.summary()
    }
}

fn unavailable<T>(_: T) -> ProjectError {
    ProjectError::Unavailable
}
fn valid_hex(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn valid_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn valid_plan(plan: &TaskPlan) -> bool {
    valid_id(&plan.id)
        && valid_id(&plan.project_id)
        && valid_text(&plan.title, 256)
        && valid_text(&plan.description, 4096)
        && valid_path(&plan.worker_directory)
        && valid_hex(&plan.commit, &[40, 64])
        && plan.dependencies.len() <= MAX_DEPS
        && plan
            .dependencies
            .iter()
            .all(|d| valid_id(d) && d != &plan.id)
        && plan.dependencies.iter().collect::<BTreeSet<_>>().len() == plan.dependencies.len()
}
fn dependencies_complete(board: &Board, record: &TaskRecord) -> bool {
    record.plan.dependencies.iter().all(|id| {
        board.tasks.iter().any(|dep| {
            dep.plan.id == *id
                && dep.plan.project_id == record.plan.project_id
                && dep.project_identity == record.project_identity
                && dep.state == TaskState::OwnerRecordedComplete
        })
    })
}
fn scoped_dependency<'a>(board: &'a Board, record: &TaskRecord, id: &str) -> Option<&'a TaskRecord> {
    if !record.plan.dependencies.iter().any(|dep| dep == id) {
        return None;
    }
    board.tasks.iter().find(|dep| {
        dep.plan.id == id
            && dep.plan.project_id == record.plan.project_id
            && dep.project_identity == record.project_identity
            && dep.state == TaskState::OwnerRecordedComplete
    })
}
fn dependency_candidate(dep: &TaskRecord) -> Option<&str> {
    dep.candidate_commit.as_deref().or_else(|| dep.candidate_handoff.as_ref().map(|h| h.commit.as_str()))
}
fn has_candidate_dependencies(board: &Board, record: &TaskRecord) -> bool {
    record.plan.dependencies.iter().any(|id| {
        scoped_dependency(board, record, id).and_then(dependency_candidate).is_some()
    })
}
fn distinct_worker(a: &TaskRecord, b: &TaskRecord) -> bool {
    a.worker_identity != b.worker_identity
        && !overlaps(&a.plan.worker_directory, &b.plan.worker_directory)
}
/// Candidate independence is stricter than ordinary planning's active-worker
/// reservation. Historical completed (or cancelled after review) participants
/// keep their identity for this candidate. A new unrelated candidate may use
/// an idle worktree again; a path alias or recycled directory is not a second
/// independent participant for the same candidate.
fn candidate_workers_distinct(board: &Board, record: &TaskRecord, handoff: &CandidateHandoff) -> bool {
    board.tasks.iter().all(|other| {
        if other.plan.id == record.plan.id
            || other.plan.project_id != record.plan.project_id
            || other.project_identity != record.project_identity
        {
            return true;
        }
        let candidate_participant =
            (other.plan.role == TaskRole::Developer
                && other.candidate_commit.as_deref() == Some(handoff.commit.as_str())
                && record.plan.dependencies.iter().any(|id| id == &other.plan.id))
            || other.candidate_handoff.as_ref().is_some_and(|other_handoff| {
                other_handoff.commit == handoff.commit
            });
        !candidate_participant || distinct_worker(record, other)
    })
}
fn handoff_matches(board: &Board, record: &TaskRecord, handoff: &CandidateHandoff) -> bool {
    matches!(record.plan.role, TaskRole::Tester | TaskRole::Reviewer)
        && handoff.commit == record.plan.commit
        && scoped_dependency(board, record, &handoff.developer_task_id).is_some_and(|dep| {
            dep.plan.role == TaskRole::Developer
                && dep.revision == handoff.developer_revision
                && dep.candidate_commit.as_deref() == Some(handoff.commit.as_str())
                && distinct_worker(record, dep)
        })
        && candidate_workers_distinct(board, record, handoff)
        && record.plan.dependencies.iter().all(|id| {
            scoped_dependency(board, record, id).is_some_and(|dep| {
                dependency_candidate(dep).is_none_or(|commit| commit == handoff.commit)
            })
        })
}
fn needs_worker_check(record: &TaskRecord) -> bool {
    matches!(record.state, TaskState::Proposed | TaskState::PlanReviewed)
        || (record.state == TaskState::OwnerRecordedComplete
            && (record.candidate_commit.is_some() || record.candidate_handoff.is_some()))
}
fn terminal(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Cancelled | TaskState::OwnerRecordedComplete
    )
}
fn worker_conflict(a: &TaskRecord, b: &TaskRecord) -> bool {
    !terminal(a.state)
        && !terminal(b.state)
        && (overlaps(&a.plan.worker_directory, &b.plan.worker_directory)
            || a.worker_identity == b.worker_identity)
}
impl ProjectStore {
    fn read_board(&self, dir: &File) -> Result<Board, ProjectError> {
        let Some(file) = open_regular(dir, BOARD, OFlags::RDONLY, self.profile.owner)? else {
            return Ok(Board {
                version: 1,
                profile: self.profile,
                profile_path: self.home.clone(),
                revision: 0,
                tasks: Vec::new(),
            });
        };
        let mut bytes = Vec::new();
        file.take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(unavailable)?;
        if bytes.len() > MAX_BYTES {
            return Err(ProjectError::Unavailable);
        }
        let board: Board = serde_json::from_slice(&bytes).map_err(unavailable)?;
        if board.version != 1
            || board.profile != self.profile
            || board.profile_path != self.home
            || board.tasks.len() > MAX_TASKS
            || board.revision < board.tasks.len() as u64
        {
            return Err(ProjectError::Unavailable);
        }
        // Insertion order is topological; dependencies must reference an
        // earlier immutable record in same project. Reject tampered cycles.
        for (i, record) in board.tasks.iter().enumerate() {
            let prior = &board.tasks[..i];
            if !valid_plan(&record.plan)
                || !valid_path(&record.project_directory)
                || overlaps(&record.project_directory, &record.plan.worker_directory)
                || record.project_identity.owner != self.profile.owner
                || record.worker_identity.owner != self.profile.owner
                || record.revision == 0
                || record.revision > board.revision
                || (record.state == TaskState::OwnerRecordedComplete)
                    != record
                        .evidence_sha256
                        .as_ref()
                        .is_some_and(|sha| valid_hex(sha, &[64]))
                || (record.state != TaskState::OwnerRecordedComplete
                    && record.evidence_sha256.is_some())
                || prior
                    .iter()
                    .any(|p| p.plan.id == record.plan.id || worker_conflict(p, record))
                || record.plan.dependencies.iter().any(|dep| {
                    !prior.iter().any(|p| {
                        p.plan.id == *dep
                            && p.plan.project_id == record.plan.project_id
                            && p.project_identity == record.project_identity
                    })
                })
            {
                return Err(ProjectError::Unavailable);
            }
            if record.candidate_commit.as_ref().is_some_and(|commit| {
                record.plan.role != TaskRole::Developer
                    || record.state != TaskState::OwnerRecordedComplete
                    || !valid_hex(commit, &[40, 64])
            }) || record.candidate_handoff.as_ref().is_some_and(|handoff| {
                record.state == TaskState::Proposed || !handoff_matches(&board, record, handoff)
            }) {
                return Err(ProjectError::Unavailable);
            }
            if matches!(
                record.state,
                TaskState::PlanReviewed | TaskState::OwnerRecordedComplete
            ) && (!dependencies_complete(&board, record)
                || (matches!(record.plan.role, TaskRole::Tester | TaskRole::Reviewer)
                    && has_candidate_dependencies(&board, record)
                    && record.candidate_handoff.is_none()))
            {
                return Err(ProjectError::Unavailable);
            }
        }
        Ok(board)
    }
    fn validate_scope(&self, record: &TaskRecord, verify_worker: bool) -> Result<(), ProjectError> {
        if self.task_project_scope(&record.plan.project_id)?
            != (record.project_directory.clone(), record.project_identity)
        {
            return Err(ProjectError::Conflict);
        }
        if verify_worker {
            let (project, project_identity, worker_identity) =
                self.worker_project_scope(&record.plan.project_id, &record.plan.worker_directory)?;
            if (project, project_identity, worker_identity)
                != (
                    record.project_directory.clone(),
                    record.project_identity,
                    record.worker_identity,
                )
            {
                return Err(ProjectError::Conflict);
            }
            let report = self.verify_worker(
                &record.plan.project_id,
                &record.plan.worker_directory,
                record.candidate_commit.as_deref().unwrap_or(&record.plan.commit),
            )?;
            if !report.detached_clean_linked_worktree || !report.storage_ready {
                return Err(ProjectError::Conflict);
            }
        }
        Ok(())
    }
    fn proposal(
        &self,
        board: &Board,
        previous: Option<TaskRecord>,
        next: TaskRecord,
    ) -> TaskProposal {
        TaskProposal {
            profile: self.profile,
            profile_path: self.home.clone(),
            board_revision: board.revision,
            previous,
            next,
            reviewed_at: Instant::now(),
        }
    }
    pub fn review_task_proposal(&self, plan: TaskPlan) -> Result<TaskProposal, ProjectError> {
        if !valid_plan(&plan) {
            return Err(ProjectError::Invalid);
        }
        let (project_directory, project_identity, worker_identity) =
            self.worker_project_scope(&plan.project_id, &plan.worker_directory)?;
        let board = self.read_board(&self.directory()?)?;
        let next = TaskRecord {
            plan,
            project_directory,
            project_identity,
            worker_identity,
            state: TaskState::Proposed,
            revision: 1,
            evidence_sha256: None,
            candidate_commit: None,
            candidate_handoff: None,
        };
        if board.tasks.len() >= MAX_TASKS
            || board
                .tasks
                .iter()
                .any(|t| t.plan.id == next.plan.id || worker_conflict(t, &next))
            || next.plan.dependencies.iter().any(|dep| {
                !board.tasks.iter().any(|t| {
                    t.plan.id == *dep
                        && t.plan.project_id == next.plan.project_id
                        && t.project_identity == next.project_identity
                        && t.state != TaskState::Cancelled
                })
            })
        {
            return Err(ProjectError::Conflict);
        }
        self.validate_scope(&next, true)?;
        Ok(self.proposal(&board, None, next))
    }
    pub fn review_task_change(
        &self,
        project_id: &str,
        id: &str,
        expected_revision: u64,
        change: TaskChange,
    ) -> Result<TaskProposal, ProjectError> {
        if !valid_id(project_id) || !valid_id(id) {
            return Err(ProjectError::Invalid);
        }
        let board = self.read_board(&self.directory()?)?;
        let old = board
            .tasks
            .iter()
            .find(|t| t.plan.id == id && t.plan.project_id == project_id)
            .ok_or(ProjectError::NotFound)?;
        if old.revision != expected_revision || terminal(old.state) {
            return Err(ProjectError::Conflict);
        }
        let mut next = old.clone();
        next.revision = old.revision.checked_add(1).ok_or(ProjectError::Conflict)?;
        next.state = match change {
            TaskChange::ReviewPlan
                if old.state == TaskState::Proposed && dependencies_complete(&board, old)
                    && (old.plan.role == TaskRole::Developer || !has_candidate_dependencies(&board, old)) =>
            {
                TaskState::PlanReviewed
            }
            TaskChange::ReviewCandidate { developer_task_id }
                if old.state == TaskState::Proposed && dependencies_complete(&board, old) =>
            {
                let developer = scoped_dependency(&board, old, &developer_task_id)
                    .ok_or(ProjectError::Conflict)?;
                let handoff = CandidateHandoff {
                    developer_task_id,
                    developer_revision: developer.revision,
                    commit: developer.candidate_commit.clone().ok_or(ProjectError::Conflict)?,
                };
                if !handoff_matches(&board, old, &handoff) {
                    return Err(ProjectError::Conflict);
                }
                next.candidate_handoff = Some(handoff);
                TaskState::PlanReviewed
            }
            TaskChange::RecordDeveloperCandidate { sha256, commit }
                if old.state == TaskState::PlanReviewed
                    && old.plan.role == TaskRole::Developer
                    && valid_hex(&sha256, &[64]) && valid_hex(&commit, &[40, 64])
                    && dependencies_complete(&board, old) =>
            {
                next.evidence_sha256 = Some(sha256);
                next.candidate_commit = Some(commit);
                TaskState::OwnerRecordedComplete
            }
            TaskChange::RecordOwnerEvidence { sha256 }
                if old.state == TaskState::PlanReviewed
                    && valid_hex(&sha256, &[64])
                    && dependencies_complete(&board, old) =>
            {
                next.evidence_sha256 = Some(sha256);
                TaskState::OwnerRecordedComplete
            }
            TaskChange::Cancel => TaskState::Cancelled,
            _ => return Err(ProjectError::Conflict),
        };
        self.validate_scope(&next, needs_worker_check(&next))?;
        Ok(self.proposal(&board, Some(old.clone()), next))
    }
    /// Consume only after an explicit trusted owner approves the exact preview.
    pub fn apply_reviewed_task(&self, proposal: TaskProposal) -> Result<TaskSummary, ProjectError> {
        if proposal.profile != self.profile
            || proposal.profile_path != self.home
            || proposal.reviewed_at.elapsed() > Duration::from_secs(300)
        {
            return Err(ProjectError::Conflict);
        }
        let dir = self.directory()?;
        let lock = open_regular(
            &dir,
            LOCK,
            OFlags::RDWR | OFlags::CREATE,
            self.profile.owner,
        )?
        .ok_or(ProjectError::Unavailable)?;
        let _guard = crate::profile_lock::ProfileLock::acquire(lock).map_err(unavailable)?;
        if proposal.reviewed_at.elapsed() > Duration::from_secs(300) {
            return Err(ProjectError::Conflict);
        }
        let mut board = self.read_board(&dir)?;
        if board.revision != proposal.board_revision {
            return Err(ProjectError::Conflict);
        }
        let next = proposal.next;
        if next.candidate_handoff.as_ref().is_some_and(|handoff| {
            !handoff_matches(&board, &next, handoff)
        }) {
            return Err(ProjectError::Conflict);
        }
        self.validate_scope(&next, needs_worker_check(&next))?;
        match proposal.previous {
            None => {
                if board.tasks.len() >= MAX_TASKS
                    || board
                        .tasks
                        .iter()
                        .any(|t| t.plan.id == next.plan.id || worker_conflict(t, &next))
                {
                    return Err(ProjectError::Conflict);
                }
                board.tasks.push(next.clone());
            }
            Some(old) => {
                let slot = board
                    .tasks
                    .iter_mut()
                    .find(|t| **t == old)
                    .ok_or(ProjectError::Conflict)?;
                *slot = next.clone();
            }
        }
        board.revision = board
            .revision
            .checked_add(1)
            .ok_or(ProjectError::Conflict)?;
        let bytes = serde_json::to_vec_pretty(&board).map_err(unavailable)?;
        if bytes.len() > MAX_BYTES {
            return Err(ProjectError::Unavailable);
        }
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let temp = format!(
            ".project.tasks.{}.{}.tmp",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let mut file = open_regular(
            &dir,
            &temp,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            self.profile.owner,
        )?
        .ok_or(ProjectError::Unavailable)?;
        let result = (|| {
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(unavailable)?;
            self.directory()?;
            // Recheck the exact candidate at publication, not only when
            // producing the owner preview. External same-user Git activity
            // is not locked, so this remains evidence, not a runtime grant.
            self.validate_scope(&next, needs_worker_check(&next)
                && (next.candidate_commit.is_some() || next.candidate_handoff.is_some()))?;
            fs::renameat(&dir, &temp, &dir, BOARD).map_err(unavailable)?;
            dir.sync_all().map_err(unavailable)
        })();
        if result.is_err() {
            let _ = fs::unlinkat(&dir, &temp, fs::AtFlags::empty());
        }
        result?;
        Ok(next.summary())
    }
    /// Internal plan-only view, selected by exact reviewed task revision.
    /// Returns board revision and recorded filesystem identities for CAS.
    pub(super) fn container_task_scope(
        &self,
        project_id: &str,
        id: &str,
        expected_revision: u64,
    ) -> Result<(TaskSummary, u64, Identity, Identity), ProjectError> {
        if !valid_id(project_id) || !valid_id(id) {
            return Err(ProjectError::Invalid);
        }
        let board = self.read_board(&self.directory()?)?;
        let record = board
            .tasks
            .iter()
            .find(|t| t.plan.project_id == project_id && t.plan.id == id)
            .ok_or(ProjectError::NotFound)?;
        if record.revision != expected_revision
            || record.state != TaskState::PlanReviewed
            || !dependencies_complete(&board, record)
        {
            return Err(ProjectError::Conflict);
        }
        self.validate_scope(record, false)?;
        let (project, project_identity, worker_identity) =
            self.worker_project_scope(project_id, &record.plan.worker_directory)?;
        if (project, project_identity, worker_identity)
            != (
                record.project_directory.clone(),
                record.project_identity,
                record.worker_identity,
            )
        {
            return Err(ProjectError::Conflict);
        }
        Ok((
            record.summary(),
            board.revision,
            project_identity,
            worker_identity,
        ))
    }

    /// Read-only historical evidence for the exact selected developer
    /// revision. Never invokes Git, checks out source, writes the board,
    /// dispatches workers, approves a release or authorizes a merge.
    pub fn candidate_evidence_report(
        &self,
        project_id: &str,
        developer_task_id: &str,
        expected_revision: u64,
    ) -> Result<CandidateEvidenceReport, ProjectError> {
        if !valid_id(project_id) || !valid_id(developer_task_id) || expected_revision == 0 {
            return Err(ProjectError::Invalid);
        }
        let (project, identity) = self.task_project_scope(project_id)?;
        let board = self.read_board(&self.directory()?)?;
        let selected: Vec<_> = board.tasks.iter()
            .filter(|t| t.plan.project_id == project_id)
            .collect();
        if selected.iter().any(|r| r.project_directory != project || r.project_identity != identity) {
            return Err(ProjectError::Conflict);
        }
        Self::candidate_evidence_from_records(&board, &selected, project_id, developer_task_id, expected_revision)
    }

    // Private helper: only already-validated owner/project-scoped board
    // records can reach here. Not an API for arbitrary caller-supplied tasks.
    fn candidate_evidence_from_records(
        board: &Board,
        selected: &[&TaskRecord],
        project_id: &str,
        developer_task_id: &str,
        expected_revision: u64,
    ) -> Result<CandidateEvidenceReport, ProjectError> {
        let developer = selected.iter().copied()
            .find(|r| r.plan.id == developer_task_id && r.plan.role == TaskRole::Developer)
            .ok_or(ProjectError::NotFound)?;
        if developer.revision != expected_revision {
            return Err(ProjectError::Conflict);
        }
        let role_evidence = |role| {
            let mut evidence = CandidateRoleEvidence {
                role, completed_exact: 0, pending: 0, cancelled: 0,
                legacy_without_handoff: 0, different_candidate: 0,
                missing_required_evidence: true,
            };
            for task in selected.iter().copied().filter(|t| {
                t.plan.role == role && t.plan.dependencies.iter().any(|id| id == developer_task_id)
            }) {
                if task.state == TaskState::Cancelled {
                    evidence.cancelled += 1;
                    continue;
                }
                if let Some(handoff) = &task.candidate_handoff {
                    let exact = developer.candidate_commit.as_deref() == Some(handoff.commit.as_str())
                        && handoff.developer_task_id == developer_task_id
                        && handoff.developer_revision == expected_revision
                        && handoff_matches(board, task, handoff);
                    if !exact {
                        evidence.different_candidate += 1;
                    } else if task.state == TaskState::OwnerRecordedComplete {
                        evidence.completed_exact += 1;
                    } else {
                        evidence.pending += 1;
                    }
                } else if developer.candidate_commit.as_ref().is_some_and(|commit| commit != &task.plan.commit) {
                    evidence.different_candidate += 1;
                } else if task.state == TaskState::Proposed {
                    evidence.pending += 1;
                } else {
                    evidence.legacy_without_handoff += 1;
                }
            }
            evidence.missing_required_evidence = evidence.completed_exact == 0;
            evidence
        };
        let tester = role_evidence(TaskRole::Tester);
        let reviewer = role_evidence(TaskRole::Reviewer);
        let complete = developer.state == TaskState::OwnerRecordedComplete
            && developer.candidate_commit.is_some()
            && !tester.missing_required_evidence && !reviewer.missing_required_evidence;
        Ok(CandidateEvidenceReport {
            project_id: project_id.into(), developer_task_id: developer_task_id.into(),
            developer_revision: expected_revision, developer_state: developer.state,
            candidate_commit: developer.candidate_commit.clone(),
            tester, reviewer, owner_recorded_evidence_complete: complete,
            actual_test_execution_verified: false, runtime_isolation_verified: false,
            release_ready: false, merge_authorized: false, execution_authorized: false,
            meaning: "Owner-recorded evidence only, not actual test execution or release readiness.",
        })
    }

    /// Selected-project Activity snapshot with evidence inventories computed
    /// from the same validated board read. No extra per-candidate filesystem
    /// or Git reads, no evidence file inspection and no worker execution.
    pub fn list_project_tasks_with_candidate_evidence(
        &self,
        project_id: &str,
    ) -> Result<(Vec<TaskSummary>, Vec<CandidateEvidenceReport>), ProjectError> {
        let (project, identity) = self.task_project_scope(project_id)?;
        let board = self.read_board(&self.directory()?)?;
        let selected: Vec<_> = board.tasks.iter()
            .filter(|r| r.plan.project_id == project_id)
            .collect();
        if selected.iter().any(|r| r.project_directory != project || r.project_identity != identity) {
            return Err(ProjectError::Conflict);
        }
        let evidence = selected.iter().copied().filter(|r| {
            r.plan.role == TaskRole::Developer && r.state == TaskState::OwnerRecordedComplete
                && r.candidate_commit.is_some()
        }).map(|r| Self::candidate_evidence_from_records(
            &board, &selected, project_id, &r.plan.id, r.revision,
        )).collect::<Result<Vec<_>, _>>()?;
        Ok((selected.into_iter().map(TaskRecord::summary).collect(), evidence))
    }

    pub fn list_project_tasks(&self, project_id: &str) -> Result<Vec<TaskSummary>, ProjectError> {
        let (project, identity) = self.task_project_scope(project_id)?;
        let board = self.read_board(&self.directory()?)?;
        let records: Vec<_> = board
            .tasks
            .iter()
            .filter(|t| t.plan.project_id == project_id)
            .collect();
        if records
            .iter()
            .any(|r| r.project_directory != project || r.project_identity != identity)
        {
            return Err(ProjectError::Conflict);
        }
        Ok(records.into_iter().map(TaskRecord::summary).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs as stdfs,
        os::unix::fs::{symlink, PermissionsExt},
        path::Path,
        process::Command,
    };

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .current_dir(dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/nonexistent")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "isolated fixture Git failed");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
    struct Fixture {
        _temp: tempfile::TempDir,
        home: PathBuf,
        other_home: PathBuf,
        project: PathBuf,
        workers: [PathBuf; 3],
        commit: String,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let home = base.join("host/profiles/owner");
            let other_home = base.join("host/profiles/other");
            let project = base.join("project");
            let workers = [
                base.join("developer"),
                base.join("tester"),
                base.join("reviewer"),
            ];
            for p in [&home, &other_home, &project] {
                stdfs::create_dir_all(p).unwrap();
            }
            git(&project, &["init", "-q"]);
            stdfs::write(project.join("fixture.txt"), "fixture").unwrap();
            git(&project, &["add", "."]);
            git(&project, &["commit", "-qm", "fixture"]);
            let commit = git(&project, &["rev-parse", "HEAD"]);
            for worker in &workers {
                git(
                    &project,
                    &[
                        "worktree",
                        "add",
                        "--detach",
                        worker.to_str().unwrap(),
                        &commit,
                    ],
                );
            }
            let store = ProjectStore::open(&home).unwrap();
            store
                .register_reviewed(store.review("project", "Fixture", &project).unwrap())
                .unwrap();
            Self {
                _temp: temp,
                home,
                other_home,
                project,
                workers,
                commit,
            }
        }
        fn store(&self) -> ProjectStore {
            ProjectStore::open(&self.home).unwrap()
        }
        fn plan(&self, role: TaskRole, deps: &[&str]) -> TaskPlan {
            let (id, n) = match role {
                TaskRole::Developer => ("dev", 0),
                TaskRole::Tester => ("test", 1),
                TaskRole::Reviewer => ("review", 2),
            };
            TaskPlan {
                id: id.into(),
                project_id: "project".into(),
                role,
                title: "Fixture task".into(),
                description: "Bounded fixture task only".into(),
                worker_directory: self.workers[n].clone(),
                commit: self.commit.clone(),
                dependencies: deps.iter().map(|s| s.to_string()).collect(),
            }
        }
        fn create(&self, role: TaskRole, deps: &[&str]) -> TaskSummary {
            let store = self.store();
            store
                .apply_reviewed_task(store.review_task_proposal(self.plan(role, deps)).unwrap())
                .unwrap()
        }
        fn change(&self, id: &str, revision: u64, change: TaskChange) -> TaskSummary {
            let store = self.store();
            store
                .apply_reviewed_task(
                    store
                        .review_task_change("project", id, revision, change)
                        .unwrap(),
                )
                .unwrap()
        }
    }
    #[test]
    fn software_delivery_projection_exact_candidate_stays_held() {
        let f = Fixture::new();
        stdfs::set_permissions(&f.home, stdfs::Permissions::from_mode(0o700)).unwrap();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        f.create(TaskRole::Tester, &["dev"]);
        f.create(TaskRole::Reviewer, &["dev"]);
        let bytes = stdfs::read(f.home.join(BOARD)).unwrap();
        let selection = store.select_software_delivery("project", ("dev", 1), ("test", 1), ("review", 1)).unwrap();
        let result = store.project_software_delivery(selection).unwrap();
        assert_eq!(result.template, "software-delivery.v1");
        assert_eq!(result.slots.map(|slot| slot.state), [
            WorkflowSlotState::AwaitingPlanReview,
            WorkflowSlotState::WaitingForCandidate,
            WorkflowSlotState::WaitingForCandidate,
        ]);
        assert_eq!(stdfs::read(f.home.join(BOARD)).unwrap(), bytes);
        f.change("dev", 1, TaskChange::ReviewPlan);
        f.change("dev", 2, TaskChange::RecordDeveloperCandidate {
            sha256: "a".repeat(64), commit: f.commit.clone(),
        });
        let select = |test_rev, review_rev| store.select_software_delivery(
            "project", ("dev", 3), ("test", test_rev), ("review", review_rev)).unwrap();
        let ready = store.project_software_delivery(select(1, 1)).unwrap();
        assert_eq!(ready.slots.map(|slot| slot.state), [
            WorkflowSlotState::OwnerRecordedCandidate,
            WorkflowSlotState::ReadyForCandidateReview,
            WorkflowSlotState::ReadyForCandidateReview,
        ]);
        for id in ["test", "review"] {
            f.change(id, 1, TaskChange::ReviewCandidate { developer_task_id: "dev".into() });
            f.change(id, 2, TaskChange::RecordOwnerEvidence { sha256: "b".repeat(64) });
        }
        let bytes = stdfs::read(f.home.join(BOARD)).unwrap();
        let finished = store.project_software_delivery(select(3, 3)).unwrap();
        assert!(finished.owner_recorded_exact_evidence);
        assert_eq!(finished.slots.map(|slot| slot.state), [
            WorkflowSlotState::OwnerRecordedCandidate,
            WorkflowSlotState::OwnerRecordedExactEvidence,
            WorkflowSlotState::OwnerRecordedExactEvidence,
        ]);
        assert!(!finished.actual_execution_verified && !finished.runtime_isolation_verified
            && !finished.acceptance_available && !finished.execution_authorized && !finished.merge_authorized);
        assert_eq!(stdfs::read(f.home.join(BOARD)).unwrap(), bytes);
    }

    #[test]
    fn software_delivery_projection_refuses_stale_and_foreign_selection() {
        let f = Fixture::new();
        stdfs::set_permissions(&f.home, stdfs::Permissions::from_mode(0o700)).unwrap();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        f.create(TaskRole::Tester, &["dev"]);
        f.create(TaskRole::Reviewer, &["dev"]);
        let select = || store.select_software_delivery("project", ("dev", 1), ("test", 1), ("review", 1));
        assert!(store.select_software_delivery("project", ("test", 1), ("dev", 1), ("review", 1)).is_err());
        assert!(store.select_software_delivery("project", ("dev", 1), ("test", 1), ("test", 1)).is_err());
        assert!(store.select_software_delivery("foreign", ("dev", 1), ("test", 1), ("review", 1)).is_err());
        assert!(store.select_software_delivery("project", ("dev", 1), ("test", 1), ("missing", 1)).is_err());
        let foreign = ProjectStore::open(&f.other_home).unwrap();
        assert!(foreign.project_software_delivery(select().unwrap()).is_err());
        let mut expired = select().unwrap();
        expired.expire_for_test();
        assert!(store.project_software_delivery(expired).is_err());
        stdfs::set_permissions(&f.home, stdfs::Permissions::from_mode(0o755)).unwrap();
        assert!(select().is_err());
        stdfs::set_permissions(&f.home, stdfs::Permissions::from_mode(0o700)).unwrap();
        // Exact bytes copied to a distinct board inode are not a current selection.
        let selected = select().unwrap();
        let path = f.home.join(BOARD);
        let replacement = f.home.join("replacement.json");
        stdfs::write(&replacement, stdfs::read(&path).unwrap()).unwrap();
        stdfs::set_permissions(&replacement, stdfs::Permissions::from_mode(0o600)).unwrap();
        stdfs::rename(replacement, path).unwrap();
        assert!(store.project_software_delivery(selected).is_err());
        // Ordinary cooperative board mutation invalidates the selection.
        let selected = select().unwrap();
        f.change("dev", 1, TaskChange::Cancel);
        assert!(store.project_software_delivery(selected).is_err());
        let cancelled = store.select_software_delivery("project", ("dev", 2), ("test", 1), ("review", 1)).unwrap();
        let result = store.project_software_delivery(cancelled).unwrap();
        assert_eq!(result.slots[0].state, WorkflowSlotState::Cancelled);
        assert_eq!(result.slots[1].state, WorkflowSlotState::BlockedByCancelledDependency);
        assert_eq!(result.slots[2].state, WorkflowSlotState::BlockedByCancelledDependency);
        assert!(!result.acceptance_available);
        // Changed physical worker identity fails closed, even before any read.
        let selected = store.select_software_delivery("project", ("dev", 2), ("test", 1), ("review", 1)).unwrap();
        stdfs::rename(&f.workers[2], f.workers[2].with_extension("old")).unwrap();
        stdfs::create_dir(&f.workers[2]).unwrap();
        assert!(store.project_software_delivery(selected).is_err());
    }

    #[test]
    fn software_delivery_projection_refuses_recycled_completed_worker() {
        let f = Fixture::new();
        stdfs::set_permissions(&f.home, stdfs::Permissions::from_mode(0o700)).unwrap();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        f.change("dev", 1, TaskChange::ReviewPlan);
        f.change("dev", 2, TaskChange::RecordDeveloperCandidate {
            sha256: "a".repeat(64), commit: f.commit.clone(),
        });
        // Board's ordinary proposed-task reservation permits reuse of a
        // completed worker; the selected workflow requires independence.
        let mut plan = f.plan(TaskRole::Tester, &["dev"]);
        plan.worker_directory = f.workers[0].clone();
        store.apply_reviewed_task(store.review_task_proposal(plan).unwrap()).unwrap();
        f.create(TaskRole::Reviewer, &["dev"]);
        assert!(store.select_software_delivery("project", ("dev", 3), ("test", 1), ("review", 1)).is_err());
    }

    #[test]
    fn software_delivery_projection_refuses_unselected_historical_participant_reuse() {
        let f = Fixture::new();
        stdfs::set_permissions(&f.home, stdfs::Permissions::from_mode(0o700)).unwrap();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        f.change("dev", 1, TaskChange::ReviewPlan);
        f.change("dev", 2, TaskChange::RecordDeveloperCandidate {
            sha256: "a".repeat(64), commit: f.commit.clone(),
        });
        let mut earlier = f.plan(TaskRole::Tester, &["dev"]);
        earlier.id = "earlier-test".into();
        store.apply_reviewed_task(store.review_task_proposal(earlier).unwrap()).unwrap();
        f.change("earlier-test", 1, TaskChange::ReviewCandidate { developer_task_id: "dev".into() });
        f.change("earlier-test", 2, TaskChange::RecordOwnerEvidence { sha256: "b".repeat(64) });
        // The board permits a new proposal on a completed worker. The actual
        // candidate review rejects that historical participant being reused.
        f.create(TaskRole::Tester, &["dev"]);
        f.create(TaskRole::Reviewer, &["dev"]);
        assert!(store.review_task_change("project", "test", 1,
            TaskChange::ReviewCandidate { developer_task_id: "dev".into() }).is_err());
        let bytes = stdfs::read(f.home.join(BOARD)).unwrap();
        let result = store.project_software_delivery(store.select_software_delivery(
            "project", ("dev", 3), ("test", 1), ("review", 1)).unwrap()).unwrap();
        assert_eq!(result.slots[1].state, WorkflowSlotState::IneligibleCandidate);
        assert_eq!(result.slots[2].state, WorkflowSlotState::ReadyForCandidateReview);
        assert!(!result.owner_recorded_exact_evidence && !result.acceptance_available);
        assert_eq!(stdfs::read(f.home.join(BOARD)).unwrap(), bytes);
    }

    #[test]
    fn software_delivery_projection_refuses_non_template_edges_and_stale_candidate() {
        let f = Fixture::new();
        stdfs::set_permissions(&f.home, stdfs::Permissions::from_mode(0o700)).unwrap();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        f.create(TaskRole::Tester, &[]);
        f.create(TaskRole::Reviewer, &["dev"]);
        assert!(store.select_software_delivery("project", ("dev", 1), ("test", 1), ("review", 1)).is_err());

        let f = Fixture::new();
        stdfs::set_permissions(&f.home, stdfs::Permissions::from_mode(0o700)).unwrap();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        f.create(TaskRole::Tester, &["dev"]);
        f.create(TaskRole::Reviewer, &["dev"]);
        f.change("dev", 1, TaskChange::ReviewPlan);
        stdfs::write(f.workers[0].join("fixture.txt"), "candidate").unwrap();
        git(&f.workers[0], &["add", "fixture.txt"]);
        git(&f.workers[0], &["commit", "-qm", "different candidate"]);
        let candidate = git(&f.workers[0], &["rev-parse", "HEAD"]);
        assert_ne!(candidate, f.commit);
        f.change("dev", 2, TaskChange::RecordDeveloperCandidate { sha256: "a".repeat(64), commit: candidate });
        let result = store.project_software_delivery(store.select_software_delivery(
            "project", ("dev", 3), ("test", 1), ("review", 1)).unwrap()).unwrap();
        assert_eq!(result.slots[1].state, WorkflowSlotState::StaleCandidate);
        assert_eq!(result.slots[2].state, WorkflowSlotState::StaleCandidate);
        assert!(!result.owner_recorded_exact_evidence && !result.acceptance_available);
    }

    #[test]
    fn task_board_owner_evidence_and_dependencies_never_run_workers() {
        let f = Fixture::new();
        let store = f.store();
        let preview = store
            .review_task_proposal(f.plan(TaskRole::Developer, &[]))
            .unwrap();
        assert_eq!(preview.preview().state, TaskState::Proposed);
        assert!(!f.home.join(BOARD).exists());
        assert!(store.list_project_tasks("project").unwrap().is_empty());
        let initial = store.apply_reviewed_task(preview).unwrap();
        assert!(!initial.execution_authorized);
        f.create(TaskRole::Tester, &["dev"]);
        f.create(TaskRole::Reviewer, &["dev"]);
        assert!(store
            .review_task_change("project", "test", 1, TaskChange::ReviewPlan)
            .is_err());
        assert!(store
            .review_task_change(
                "project",
                "dev",
                1,
                TaskChange::RecordOwnerEvidence {
                    sha256: "a".repeat(64)
                }
            )
            .is_err());
        assert_eq!(
            f.change("dev", 1, TaskChange::ReviewPlan).state,
            TaskState::PlanReviewed
        );
        let completed = f.change(
            "dev",
            2,
            TaskChange::RecordOwnerEvidence {
                sha256: "a".repeat(64),
            },
        );
        assert_eq!(completed.state, TaskState::OwnerRecordedComplete);
        assert_eq!(
            completed.evidence_sha256.as_deref(),
            Some("a".repeat(64).as_str())
        );
        for id in ["test", "review"] {
            let approved = f.change(id, 1, TaskChange::ReviewPlan);
            assert_eq!(approved.state, TaskState::PlanReviewed);
            assert!(!approved.runtime_isolation_verified && !approved.execution_authorized);
        }
        let reloaded = f.store().list_project_tasks("project").unwrap();
        assert_eq!(reloaded.len(), 3);
        assert_eq!(reloaded[0], completed);
        assert_eq!(
            stdfs::metadata(f.home.join(BOARD))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    #[test]
    fn exact_candidate_handoff_verifies_distinct_workers_and_refuses_stale_input() {
        let f = Fixture::new();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        f.change("dev", 1, TaskChange::ReviewPlan);
        // Old tester plan intentionally points to the developer's original
        // input rather than the result commit.
        let mut stale_plan = f.plan(TaskRole::Tester, &["dev"]);
        stale_plan.id = "stale-test".into();
        store.apply_reviewed_task(store.review_task_proposal(stale_plan).unwrap()).unwrap();

        stdfs::write(f.workers[0].join("fixture.txt"), "candidate").unwrap();
        git(&f.workers[0], &["add", "fixture.txt"]);
        git(&f.workers[0], &["commit", "-qm", "candidate"]);
        let candidate = git(&f.workers[0], &["rev-parse", "HEAD"]);
        assert_ne!(candidate, f.commit);
        let change = || TaskChange::RecordDeveloperCandidate {
            sha256: "a".repeat(64), commit: candidate.clone()
        };
        assert!(store.review_task_change("project", "dev", 1, change()).is_err());
        assert!(store.review_task_change("project", "dev", 2, TaskChange::RecordDeveloperCandidate {
            sha256: "a".repeat(64), commit: f.commit.clone()
        }).is_err());
        let candidate_review = store.review_task_change("project", "dev", 2, change()).unwrap();
        stdfs::write(f.workers[0].join("dirty"), "fixture").unwrap();
        assert!(store.apply_reviewed_task(candidate_review).is_err());
        stdfs::remove_file(f.workers[0].join("dirty")).unwrap();
        let completed = f.change("dev", 2, change());
        assert_eq!(completed.plan.commit, f.commit);
        assert_eq!(completed.candidate_commit.as_deref(), Some(candidate.as_str()));
        assert!(!completed.execution_authorized && !completed.runtime_isolation_verified);
        assert!(store.review_task_change("project", "dev", 3, change()).is_err());

        let handoff = || TaskChange::ReviewCandidate { developer_task_id: "dev".into() };
        assert!(store.review_task_change("project", "stale-test", 1, handoff()).is_err());
        assert!(store.review_task_change("project", "stale-test", 1, TaskChange::ReviewPlan).is_err());
        f.change("stale-test", 1, TaskChange::Cancel);
        // The developer's exact candidate is checked out independently in
        // each specialist's clean detached worktree; no worker has run.
        for worker in &f.workers[1..] {
            git(worker, &["checkout", "--detach", &candidate]);
        }
        for role in [TaskRole::Tester, TaskRole::Reviewer] {
            let mut plan = f.plan(role, &["dev"]);
            plan.commit = candidate.clone();
            store.apply_reviewed_task(store.review_task_proposal(plan).unwrap()).unwrap();
        }
        assert!(store.review_task_change("project", "test", 1, TaskChange::ReviewPlan).is_err());
        assert!(store.review_task_change("project", "test", 1, TaskChange::ReviewCandidate {
            developer_task_id: "review".into()
        }).is_err());
        assert!(store.review_task_change("other", "test", 1, handoff()).is_err());
        let stale = store.review_task_change("project", "review", 1, handoff()).unwrap();
        let test = f.change("test", 1, handoff());
        assert_eq!(test.candidate_handoff.as_ref().unwrap().commit, candidate);
        assert_eq!(test.candidate_handoff.as_ref().unwrap().developer_revision, 3);
        assert!(store.apply_reviewed_task(stale).is_err());

        let review = store.review_task_change("project", "review", 1, handoff()).unwrap();
        git(&f.workers[2], &["checkout", "--detach", &f.commit]);
        assert!(store.apply_reviewed_task(review).is_err());
        git(&f.workers[2], &["checkout", "--detach", &candidate]);
        let reviewer = f.change("review", 1, handoff());
        assert_eq!(reviewer.plan.commit, candidate);
        assert_ne!(reviewer.plan.worker_directory, test.plan.worker_directory);
        assert!(!reviewer.execution_authorized && !reviewer.runtime_isolation_verified);

        let finish = || TaskChange::RecordOwnerEvidence { sha256: "b".repeat(64) };
        let pending = store.review_task_change("project", "test", 2, finish()).unwrap();
        stdfs::write(f.workers[1].join("dirty"), "fixture").unwrap();
        assert!(store.apply_reviewed_task(pending).is_err());
        stdfs::remove_file(f.workers[1].join("dirty")).unwrap();
        let finished = f.change("test", 2, finish());
        assert_eq!(finished.state, TaskState::OwnerRecordedComplete);
        assert_eq!(finished.candidate_handoff, test.candidate_handoff);
        let rows = f.store().list_project_tasks("project").unwrap();
        assert!(rows.contains(&completed) && rows.contains(&finished));
    }

    #[test]
    fn candidate_handoff_refuses_reused_completed_developer_or_specialist_workspace() {
        let f = Fixture::new();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        f.change("dev", 1, TaskChange::ReviewPlan);
        f.change("dev", 2, TaskChange::RecordDeveloperCandidate {
            sha256: "a".repeat(64), commit: f.commit.clone()
        });
        let handoff = || TaskChange::ReviewCandidate { developer_task_id: "dev".into() };

        // Ordinary planning may reuse an idle directory; exact candidate
        // independence must not present the developer's own tree as a tester.
        let mut reused = f.plan(TaskRole::Tester, &["dev"]);
        reused.id = "reused-dev".into();
        reused.worker_directory = f.workers[0].clone();
        store.apply_reviewed_task(store.review_task_proposal(reused).unwrap()).unwrap();
        assert!(store.review_task_change("project", "reused-dev", 1, handoff()).is_err());
        assert!(store.review_task_change("project", "reused-dev", 1, TaskChange::ReviewPlan).is_err());
        f.change("reused-dev", 1, TaskChange::Cancel);

        f.create(TaskRole::Tester, &["dev"]);
        f.change("test", 1, handoff());
        f.change("test", 2, TaskChange::RecordOwnerEvidence { sha256: "b".repeat(64) });

        // A completed tester's tree is idle too, but cannot be a purported
        // independently reviewed instance of that same candidate.
        let mut reused = f.plan(TaskRole::Reviewer, &["dev", "test"]);
        reused.id = "reused-test".into();
        reused.worker_directory = f.workers[1].clone();
        store.apply_reviewed_task(store.review_task_proposal(reused).unwrap()).unwrap();
        assert!(store.review_task_change("project", "reused-test", 1, handoff()).is_err());
        f.change("reused-test", 1, TaskChange::Cancel);

        f.create(TaskRole::Reviewer, &["dev", "test"]);
        // Independently exercise recorded identity alias and overlapping
        // paths even when a real Git worktree cannot be nested.
        let board = store.read_board(&store.directory().unwrap()).unwrap();
        let developer = board.tasks.iter().find(|t| t.plan.id == "dev").unwrap();
        let tester = board.tasks.iter().find(|t| t.plan.id == "test").unwrap();
        let reviewer = board.tasks.iter().find(|t| t.plan.id == "review").unwrap();
        let binding = CandidateHandoff {
            developer_task_id: "dev".into(), developer_revision: developer.revision,
            commit: f.commit.clone()
        };
        assert!(handoff_matches(&board, reviewer, &binding));
        for previous in [developer, tester] {
            let mut alias = reviewer.clone();
            alias.worker_identity = previous.worker_identity;
            assert!(!handoff_matches(&board, &alias, &binding));
            let mut nested = reviewer.clone();
            nested.plan.worker_directory = previous.plan.worker_directory.join("nested");
            assert!(!handoff_matches(&board, &nested, &binding));
        }
        let reviewed = f.change("review", 1, handoff());
        assert_eq!(reviewed.candidate_handoff.as_ref().unwrap(), &binding);
        assert!(!reviewed.runtime_isolation_verified && !reviewed.execution_authorized);
        assert_eq!(f.store().list_project_tasks("project").unwrap().len(), 5);
    }

    #[test]
    fn candidate_report_counts_only_exact_completed_roles_and_never_authorizes_release() {
        let f = Fixture::new();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        let report = store.candidate_evidence_report("project", "dev", 1).unwrap();
        assert!(report.candidate_commit.is_none());
        assert!(report.tester.missing_required_evidence && report.reviewer.missing_required_evidence);
        assert!(!report.owner_recorded_evidence_complete);
        f.change("dev", 1, TaskChange::ReviewPlan);
        f.create(TaskRole::Tester, &["dev"]);
        stdfs::write(f.workers[0].join("fixture.txt"), "candidate").unwrap();
        git(&f.workers[0], &["add", "fixture.txt"]);
        git(&f.workers[0], &["commit", "-qm", "candidate"]);
        let candidate = git(&f.workers[0], &["rev-parse", "HEAD"]);
        f.change("dev", 2, TaskChange::RecordDeveloperCandidate {
            sha256: "a".repeat(64), commit: candidate.clone()
        });
        assert!(store.candidate_evidence_report("project", "dev", 2).is_err());
        let report = store.candidate_evidence_report("project", "dev", 3).unwrap();
        assert_eq!(report.tester.different_candidate, 1);
        assert_eq!(report.tester.completed_exact, 0);
        assert!(report.reviewer.missing_required_evidence);
        assert!(!report.owner_recorded_evidence_complete);
        f.change("test", 1, TaskChange::Cancel);

        for (role, id, worker) in [(TaskRole::Tester, "candidate-test", &f.workers[1]),
                                   (TaskRole::Reviewer, "candidate-review", &f.workers[2])] {
            git(worker, &["checkout", "--detach", &candidate]);
            let mut plan = f.plan(role, &["dev"]);
            plan.id = id.into();
            plan.commit = candidate.clone();
            store.apply_reviewed_task(store.review_task_proposal(plan).unwrap()).unwrap();
            f.change(id, 1, TaskChange::ReviewCandidate { developer_task_id: "dev".into() });
        }
        let pending = store.candidate_evidence_report("project", "dev", 3).unwrap();
        assert_eq!(pending.tester.pending, 1);
        assert_eq!(pending.tester.cancelled, 1);
        assert_eq!(pending.reviewer.pending, 1);
        f.change("candidate-test", 2, TaskChange::RecordOwnerEvidence { sha256: "b".repeat(64) });
        let partial = store.candidate_evidence_report("project", "dev", 3).unwrap();
        assert_eq!(partial.tester.completed_exact, 1);
        assert!(!partial.tester.missing_required_evidence);
        assert!(partial.reviewer.missing_required_evidence && !partial.owner_recorded_evidence_complete);
        f.change("candidate-review", 2, TaskChange::RecordOwnerEvidence { sha256: "c".repeat(64) });
        // Historical report needs no worker filesystem or Git. Remove the
        // fixture's worktree path from its original location.
        stdfs::rename(&f.workers[2], f.workers[2].with_extension("moved")).unwrap();
        let before = stdfs::read(f.home.join(BOARD)).unwrap();
        let complete = store.candidate_evidence_report("project", "dev", 3).unwrap();
        assert_eq!(complete.candidate_commit.as_deref(), Some(candidate.as_str()));
        assert_eq!(complete.tester.completed_exact, 1);
        assert_eq!(complete.reviewer.completed_exact, 1);
        assert!(complete.owner_recorded_evidence_complete);
        assert!(!complete.actual_test_execution_verified && !complete.runtime_isolation_verified);
        assert!(!complete.release_ready && !complete.merge_authorized && !complete.execution_authorized);
        let (rows, reports) = store.list_project_tasks_with_candidate_evidence("project").unwrap();
        assert_eq!(rows, store.list_project_tasks("project").unwrap());
        assert_eq!(reports, vec![complete.clone()]);
        assert_eq!(stdfs::read(f.home.join(BOARD)).unwrap(), before);
        let json = serde_json::to_string(&complete).unwrap();
        assert!(!json.contains(f.project.to_str().unwrap()));
        assert!(!json.contains("b".repeat(64).as_str()) && !json.contains("c".repeat(64).as_str()));
        assert!(store.candidate_evidence_report("other", "dev", 3).is_err());
        let other = ProjectStore::open(&f.other_home).unwrap();
        assert!(other.candidate_evidence_report("project", "dev", 3).is_err());
        assert!(!f.other_home.join(BOARD).exists());
    }

    #[test]
    fn legacy_completed_roles_are_not_candidate_evidence() {
        let f = Fixture::new();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        f.change("dev", 1, TaskChange::ReviewPlan);
        f.change("dev", 2, TaskChange::RecordOwnerEvidence { sha256: "a".repeat(64) });
        for (role, id) in [(TaskRole::Tester, "test"), (TaskRole::Reviewer, "review")] {
            f.create(role, &["dev"]);
            f.change(id, 1, TaskChange::ReviewPlan);
            f.change(id, 2, TaskChange::RecordOwnerEvidence { sha256: "b".repeat(64) });
        }
        let report = store.candidate_evidence_report("project", "dev", 3).unwrap();
        assert!(report.candidate_commit.is_none());
        assert_eq!(report.tester.legacy_without_handoff, 1);
        assert_eq!(report.reviewer.legacy_without_handoff, 1);
        assert!(report.tester.missing_required_evidence && report.reviewer.missing_required_evidence);
        assert!(!report.owner_recorded_evidence_complete);
        let (rows, reports) = store.list_project_tasks_with_candidate_evidence("project").unwrap();
        assert_eq!(rows.len(), 3);
        assert!(reports.is_empty()); // never present legacy evidence as a candidate inventory
    }

    #[test]
    fn legacy_owner_evidence_does_not_satisfy_explicit_candidate_handoff() {
        let f = Fixture::new();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        f.change("dev", 1, TaskChange::ReviewPlan);
        let completed = f.change("dev", 2, TaskChange::RecordOwnerEvidence { sha256: "a".repeat(64) });
        assert!(completed.candidate_commit.is_none());
        f.create(TaskRole::Tester, &["dev"]);
        assert!(store.review_task_change("project", "test", 1, TaskChange::ReviewCandidate {
            developer_task_id: "dev".into()
        }).is_err());
        let ordinary = f.change("test", 1, TaskChange::ReviewPlan);
        assert!(ordinary.candidate_handoff.is_none());
        assert!(!ordinary.execution_authorized && !ordinary.runtime_isolation_verified);
    }

    #[test]
    fn task_board_stale_cas_cancel_restart_and_expiry() {
        let f = Fixture::new();
        let store = f.store();
        let first = store
            .review_task_proposal(f.plan(TaskRole::Developer, &[]))
            .unwrap();
        let second = store
            .review_task_proposal(f.plan(TaskRole::Tester, &[]))
            .unwrap();
        store.apply_reviewed_task(first).unwrap();
        assert_eq!(
            store.apply_reviewed_task(second).unwrap_err(),
            ProjectError::Conflict
        );
        let approved = store
            .review_task_change("project", "dev", 1, TaskChange::ReviewPlan)
            .unwrap();
        let cancel = store
            .review_task_change("project", "dev", 1, TaskChange::Cancel)
            .unwrap();
        let cancelled = store.apply_reviewed_task(cancel).unwrap();
        assert_eq!(cancelled.state, TaskState::Cancelled);
        assert_eq!(
            store.apply_reviewed_task(approved).unwrap_err(),
            ProjectError::Conflict
        );
        assert!(store
            .review_task_change("project", "dev", 2, TaskChange::ReviewPlan)
            .is_err());
        let mut late = store
            .review_task_proposal(f.plan(TaskRole::Tester, &[]))
            .unwrap();
        late.reviewed_at = Instant::now() - Duration::from_secs(301);
        assert_eq!(
            store.apply_reviewed_task(late).unwrap_err(),
            ProjectError::Conflict
        );
        let pending = store
            .review_task_proposal(f.plan(TaskRole::Tester, &[]))
            .unwrap();
        let other = ProjectStore::open(&f.other_home).unwrap();
        assert_eq!(
            other.apply_reviewed_task(pending).unwrap_err(),
            ProjectError::Conflict
        );
        let actual = f.create(TaskRole::Tester, &[]);
        assert_eq!(actual.state, TaskState::Proposed);
        // Losing a worker directory must not prevent an owner cancellation.
        stdfs::rename(&f.workers[1], f.workers[1].with_extension("moved")).unwrap();
        assert!(store
            .review_task_change("project", "test", 1, TaskChange::ReviewPlan)
            .is_err());
        let cancelled = f.change("test", 1, TaskChange::Cancel);
        assert_eq!(cancelled.state, TaskState::Cancelled);
        assert_eq!(
            f.store().list_project_tasks("project").unwrap()[1],
            cancelled
        );
    }
    #[test]
    fn task_board_refuses_conflicting_worker_bad_dependencies_and_commit() {
        let f = Fixture::new();
        let store = f.store();
        f.create(TaskRole::Developer, &[]);
        let mut duplicate = f.plan(TaskRole::Developer, &[]);
        duplicate.id = "other".into();
        assert!(store.review_task_proposal(duplicate).is_err());
        assert!(store
            .review_task_proposal(f.plan(TaskRole::Reviewer, &["missing"]))
            .is_err());
        assert!(store
            .review_task_proposal(f.plan(TaskRole::Reviewer, &["review"]))
            .is_err());
        let mut plan = f.plan(TaskRole::Tester, &["dev"]);
        plan.commit = "0".repeat(40);
        assert!(store.review_task_proposal(plan).is_err());
        let mut plan = f.plan(TaskRole::Tester, &["dev"]);
        plan.project_id = "foreign".into();
        assert!(store.review_task_proposal(plan).is_err());
        let mut plan = f.plan(TaskRole::Tester, &[]);
        plan.description = "a".repeat(4097);
        assert!(store.review_task_proposal(plan).is_err());
        stdfs::write(f.workers[1].join("dirty"), "fixture").unwrap();
        assert!(store
            .review_task_proposal(f.plan(TaskRole::Tester, &["dev"]))
            .is_err());
    }
    #[test]
    fn task_board_waits_for_short_lock_contention_and_applies_exact_review() {
        use rustix::fs::{FlockOperation, Mode};
        let f = Fixture::new();
        let store = f.store();
        let review = store
            .review_task_proposal(f.plan(TaskRole::Developer, &[]))
            .unwrap();
        let lock = fs::open(
            f.home.join(LOCK),
            OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
        )
        .unwrap();
        fs::flock(&lock, FlockOperation::LockExclusive).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            fs::flock(&lock, FlockOperation::Unlock).unwrap();
        });
        let recorded = store.apply_reviewed_task(review).unwrap();
        release.join().unwrap();
        assert_eq!(recorded.state, TaskState::Proposed);
        let tasks = store.list_project_tasks("project").unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].plan.id, recorded.plan.id);
    }
    #[test]
    fn task_board_rejects_symlink_corruption_lock_and_project_replacement() {
        let f = Fixture::new();
        let store = f.store();
        let review = store
            .review_task_proposal(f.plan(TaskRole::Developer, &[]))
            .unwrap();
        let sentinel = f.project.join("sentinel");
        stdfs::write(&sentinel, "unchanged").unwrap();
        symlink(&sentinel, f.home.join(LOCK)).unwrap();
        assert!(store.apply_reviewed_task(review).is_err());
        assert_eq!(stdfs::read_to_string(&sentinel).unwrap(), "unchanged");
        stdfs::remove_file(f.home.join(LOCK)).unwrap();
        f.create(TaskRole::Developer, &[]);
        let board = f.home.join(BOARD);
        stdfs::write(&board, "corrupt").unwrap();
        assert!(store.list_project_tasks("project").is_err());
        assert_eq!(stdfs::read_to_string(&board).unwrap(), "corrupt");
        stdfs::remove_file(&board).unwrap();
        symlink(&sentinel, &board).unwrap();
        assert!(store.list_project_tasks("project").is_err());
        stdfs::remove_file(&board).unwrap();
        f.create(TaskRole::Developer, &[]);
        let old = f.project.with_extension("old");
        stdfs::rename(&f.project, old).unwrap();
        stdfs::create_dir(&f.project).unwrap();
        assert!(store.list_project_tasks("project").is_err());
    }
}

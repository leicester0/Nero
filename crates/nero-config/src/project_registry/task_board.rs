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
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskSummary {
    pub plan: TaskPlan,
    pub state: TaskState,
    pub revision: u64,
    pub evidence_sha256: Option<String>,
    /// These are intentionally false: status is owner-declared planning only.
    pub runtime_isolation_verified: bool,
    pub execution_authorized: bool,
}
impl TaskRecord {
    fn summary(&self) -> TaskSummary {
        TaskSummary {
            plan: self.plan.clone(),
            state: self.state,
            revision: self.revision,
            evidence_sha256: self.evidence_sha256.clone(),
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
    RecordOwnerEvidence { sha256: String },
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
            if matches!(
                record.state,
                TaskState::PlanReviewed | TaskState::OwnerRecordedComplete
            ) && !dependencies_complete(&board, record)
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
                &record.plan.commit,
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
                if old.state == TaskState::Proposed && dependencies_complete(&board, old) =>
            {
                TaskState::PlanReviewed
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
        self.validate_scope(&next, next.state == TaskState::PlanReviewed)?;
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
        self.validate_scope(
            &next,
            matches!(next.state, TaskState::Proposed | TaskState::PlanReviewed),
        )?;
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
            self.validate_scope(&next, false)?;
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

//! Held read-only software-delivery planning projection. There is no runner,
//! persistence writer, approval grant, provider, or public HTTP/CLI surface.
use super::*;
use std::os::unix::fs::MetadataExt;

const TEMPLATE: &str = "software-delivery.v1";
const TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowSlotState {
    AwaitingPlanReview,
    WaitingForCandidate,
    BlockedByCancelledDependency,
    ReadyForCandidateReview,
    PlannedExecutionHeld,
    OwnerRecordedCandidate,
    OwnerRecordedExactEvidence,
    StaleCandidate,
    IneligibleCandidate,
    MissingCandidate,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkflowSlot {
    pub task_id: String,
    pub revision: u64,
    pub role: TaskRole,
    pub state: WorkflowSlotState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SoftwareDeliveryProjection {
    pub template: &'static str,
    pub project_id: String,
    pub board_revision: u64,
    /// Fixed topological order, not execution order or a running queue.
    pub slots: [WorkflowSlot; 3],
    pub candidate_commit: Option<String>,
    pub owner_recorded_exact_evidence: bool,
    pub actual_execution_verified: bool,
    pub runtime_isolation_verified: bool,
    pub acceptance_available: bool,
    pub execution_authorized: bool,
    pub merge_authorized: bool,
}

#[derive(PartialEq, Eq)]
struct BoardStamp {
    device: u64,
    inode: u64,
    mode: u32,
    links: u64,
    length: u64,
    changed: (i64, i64),
    modified: (i64, i64),
}

/// Non-serializable and consuming selection of the *exact* three records.
/// This is solely a short-lived read-only projection scope, not an owner
/// approval or a worker capability. Callers must use a trusted explicit
/// owner selection; no route/model dispatch is exposed here.
pub struct SoftwareDeliverySelection {
    profile: Identity,
    profile_path: PathBuf,
    project: String,
    project_fingerprint: [u8; 32],
    board_revision: u64,
    stamp: BoardStamp,
    records: [TaskRecord; 3],
    issued: Instant,
}

#[cfg(test)]
impl SoftwareDeliverySelection {
    pub(super) fn expire_for_test(&mut self) {
        self.issued = Instant::now() - TTL - Duration::from_secs(1);
    }
}

impl ProjectStore {
    fn workflow_board_stamp(&self) -> Result<BoardStamp, ProjectError> {
        let dir = self.directory()?;
        let root = dir.metadata().map_err(unavailable)?;
        if root.mode() & 0o7077 != 0 || root.mode() & 0o700 != 0o700 {
            return Err(ProjectError::Unavailable);
        }
        let file = open_regular(&dir, BOARD, OFlags::RDONLY, self.profile.owner)?
            .ok_or(ProjectError::NotFound)?;
        let m = file.metadata().map_err(unavailable)?;
        if m.mode() & 0o7777 != 0o600 || m.nlink() != 1 {
            return Err(ProjectError::Unavailable);
        }
        Ok(BoardStamp {
            device: m.dev(),
            inode: m.ino(),
            mode: m.mode(),
            links: m.nlink(),
            length: m.len(),
            changed: (m.ctime(), m.ctime_nsec()),
            modified: (m.mtime(), m.mtime_nsec()),
        })
    }

    fn workflow_records(
        &self,
        project: &str,
        selected: [(&str, u64); 3],
    ) -> Result<(Board, BoardStamp, [TaskRecord; 3], [u8; 32]), ProjectError> {
        if !valid_id(project)
            || selected.iter().any(|(id, rev)| !valid_id(id) || *rev == 0)
            || selected.iter().map(|(id, _)| id).collect::<BTreeSet<_>>().len() != 3
        {
            return Err(ProjectError::Invalid);
        }
        let fingerprint = self.selected_project_metadata_fingerprint(project)?;
        let stamp = self.workflow_board_stamp()?;
        let board = self.read_board(&self.directory()?)?;
        let find = |(id, revision): (&str, u64), role| {
            board.tasks.iter().find(|r| {
                r.plan.id == id && r.plan.project_id == project
                    && r.revision == revision && r.plan.role == role
            }).cloned().ok_or(ProjectError::Conflict)
        };
        let records = [
            find(selected[0], TaskRole::Developer)?,
            find(selected[1], TaskRole::Tester)?,
            find(selected[2], TaskRole::Reviewer)?,
        ];
        let [dev, tester, reviewer] = &records;
        if !dev.plan.dependencies.is_empty()
            || tester.plan.dependencies.len() != 1 || tester.plan.dependencies[0] != dev.plan.id
            || reviewer.plan.dependencies.len() != 1 || reviewer.plan.dependencies[0] != dev.plan.id
            || !distinct_worker(dev, tester)
            || !distinct_worker(dev, reviewer)
            || !distinct_worker(tester, reviewer)
        {
            return Err(ProjectError::Conflict);
        }
        // Metadata-only physical scope checks. In particular do not call
        // verify_worker: this projection must never run Git or inspect source.
        for record in &records {
            if self.worker_project_scope(project, &record.plan.worker_directory)?
                != (record.project_directory.clone(), record.project_identity, record.worker_identity)
            {
                return Err(ProjectError::Conflict);
            }
        }
        if self.workflow_board_stamp()? != stamp
            || self.selected_project_metadata_fingerprint(project)? != fingerprint
        {
            return Err(ProjectError::Conflict);
        }
        Ok((board, stamp, records, fingerprint))
    }

    pub fn select_software_delivery(
        &self,
        project: &str,
        developer: (&str, u64),
        tester: (&str, u64),
        reviewer: (&str, u64),
    ) -> Result<SoftwareDeliverySelection, ProjectError> {
        let (board, stamp, records, project_fingerprint) =
            self.workflow_records(project, [developer, tester, reviewer])?;
        Ok(SoftwareDeliverySelection {
            profile: self.profile,
            profile_path: self.home.clone(),
            project: project.into(),
            project_fingerprint,
            board_revision: board.revision,
            stamp,
            records,
            issued: Instant::now(),
        })
    }

    /// Consume the scope and re-read the exact current board and registration.
    /// Cooperative CAS/identity only, not hostile same-UID containment.
    pub fn project_software_delivery(
        &self,
        selection: SoftwareDeliverySelection,
    ) -> Result<SoftwareDeliveryProjection, ProjectError> {
        if selection.profile != self.profile || selection.profile_path != self.home
            || selection.issued.elapsed() > TTL
        {
            return Err(ProjectError::Conflict);
        }
        let selected = selection.records.each_ref().map(|r| (r.plan.id.as_str(), r.revision));
        let (board, stamp, records, fingerprint) =
            self.workflow_records(&selection.project, selected)?;
        if board.revision != selection.board_revision || stamp != selection.stamp
            || fingerprint != selection.project_fingerprint || records != selection.records
            || selection.issued.elapsed() > TTL
        {
            return Err(ProjectError::Conflict);
        }
        let [dev, tester, reviewer] = &records;
        let candidate = dev.candidate_commit.as_deref();
        let developer_state = match dev.state {
            TaskState::Proposed => WorkflowSlotState::AwaitingPlanReview,
            TaskState::PlanReviewed => WorkflowSlotState::PlannedExecutionHeld,
            TaskState::OwnerRecordedComplete if candidate.is_some() => WorkflowSlotState::OwnerRecordedCandidate,
            TaskState::OwnerRecordedComplete => WorkflowSlotState::MissingCandidate,
            TaskState::Cancelled => WorkflowSlotState::Cancelled,
        };
        let specialist = |r: &TaskRecord| {
            if r.state == TaskState::Cancelled { return WorkflowSlotState::Cancelled; }
            if dev.state == TaskState::Cancelled {
                return WorkflowSlotState::BlockedByCancelledDependency;
            }
            let Some(commit) = candidate else {
                return if dev.state == TaskState::OwnerRecordedComplete {
                    WorkflowSlotState::MissingCandidate
                } else {
                    WorkflowSlotState::WaitingForCandidate
                };
            };
            if r.plan.commit != commit { return WorkflowSlotState::StaleCandidate; }
            if r.state == TaskState::Proposed {
                let proposed_handoff = CandidateHandoff {
                    developer_task_id: dev.plan.id.clone(),
                    developer_revision: dev.revision,
                    commit: commit.into(),
                };
                // Readiness must match the genuine board's candidate review
                // gate, including independent historical participants which
                // are outside this selected triple. Never promise approval.
                return if handoff_matches(&board, r, &proposed_handoff) {
                    WorkflowSlotState::ReadyForCandidateReview
                } else {
                    WorkflowSlotState::IneligibleCandidate
                };
            }
            if !r.candidate_handoff.as_ref().is_some_and(|h|
                h.developer_task_id == dev.plan.id
                    && h.developer_revision == dev.revision
                    && handoff_matches(&board, r, h))
            {
                return WorkflowSlotState::StaleCandidate;
            }
            if r.state == TaskState::OwnerRecordedComplete {
                WorkflowSlotState::OwnerRecordedExactEvidence
            } else {
                WorkflowSlotState::PlannedExecutionHeld
            }
        };
        let test_state = specialist(tester);
        let review_state = specialist(reviewer);
        let slot = |r: &TaskRecord, state| WorkflowSlot {
            task_id: r.plan.id.clone(), revision: r.revision, role: r.plan.role, state,
        };
        // Exact owner-recorded evidence still never proves actual successful
        // testing, isolation, owner acceptance or permission to merge.
        Ok(SoftwareDeliveryProjection {
            template: TEMPLATE,
            project_id: selection.project,
            board_revision: board.revision,
            slots: [slot(dev, developer_state), slot(tester, test_state), slot(reviewer, review_state)],
            candidate_commit: dev.candidate_commit.clone(),
            owner_recorded_exact_evidence: developer_state == WorkflowSlotState::OwnerRecordedCandidate
                && test_state == WorkflowSlotState::OwnerRecordedExactEvidence
                && review_state == WorkflowSlotState::OwnerRecordedExactEvidence,
            actual_execution_verified: false,
            runtime_isolation_verified: false,
            acceptance_available: false,
            execution_authorized: false,
            merge_authorized: false,
        })
    }
}

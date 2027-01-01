//! Owner-local source staging only. No engine, mount, executable, network,
//! or runtime authorization. Never export merely because a plan was reviewed.
//! A second one-use trusted review approves this exact manifest and screening.
//! Failures leave owner-private quarantine without a completed typed receipt;
//! no recursive deletion, overwrite, or automatic restart/reuse.
use super::{export_path_allowed, ContainerExecutionPlan, ManifestEntry, engine_preflight::PreflightSubject};
use crate::project_registry::{
    unix::{directory_identity, open_dir, open_regular},
    Identity, ProjectError, ProjectStore, TaskSummary,
};
use rustix::fs::{self, AtFlags, Mode, OFlags};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

const ROOT: &str = "source-staging";
const MAX_FILES: usize = 4096;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SCAN_TIME: Duration = Duration::from_secs(30);
const POLICY: &str = "bounded UTF-8 source and high-confidence credential pattern screening v1; not exhaustive or secret-free certification";
#[cfg(test)]
thread_local! {
    // Synthetic-only seam after the first staged verification, before final CAS.
    static AFTER_FIRST_STAGE_CHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = std::cell::RefCell::new(None);
}

pub(super) struct SourceBinding {
    pub(super) profile: Identity,
    pub(super) profile_path: PathBuf,
    pub(super) task: TaskSummary,
    pub(super) board_revision: u64,
    pub(super) project_identity: Identity,
    pub(super) worker_identity: Identity,
    pub(super) confirmed_at: Instant,
}

impl std::fmt::Debug for SourceBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SourceBinding(<private>)")
    }
}

#[derive(Debug, Serialize)]
pub struct SourceExportPreview {
    plan_id: String,
    project_id: String,
    task_id: String,
    task_revision: u64,
    commit: String,
    manifest_sha256: String,
    file_count: usize,
    bytes: u64,
    screening_policy: &'static str,
    screening_passed: bool,
    export_created: bool,
    execution_authorized: bool,
}
pub struct SourceExportReview {
    plan: ContainerExecutionPlan,
    preview: SourceExportPreview,
    reviewed_at: Instant,
}
impl SourceExportReview {
    pub fn preview(&self) -> &SourceExportPreview {
        &self.preview
    }
}

/// Serialize-only receipt. Never construct from marker JSON, restart or model.
#[derive(Debug, Serialize)]
pub struct SourceStageReceipt {
    plan_id: String,
    project_id: String,
    task_id: String,
    task_revision: u64,
    commit: String,
    manifest_sha256: String,
    file_count: usize,
    bytes: u64,
    /// Relative to selected owner profile; never a host bind-mounted volume.
    staged_source: PathBuf,
    screening_policy: &'static str,
    screening_passed: bool,
    export_created: bool,
    runtime_isolation_verified: bool,
    execution_authorized: bool,
    #[serde(skip)]
    preflight_subject: PreflightSubject,
    #[serde(skip)]
    proposal_binding: WorkerProposalBinding,
}
struct WorkerProposalBinding{
    source:SourceBinding,
    entries:Vec<ManifestEntry>,
}
impl std::fmt::Debug for WorkerProposalBinding{
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str("WorkerProposalBinding(<private>)")}
}
impl SourceStageReceipt {
    pub(super) fn preflight_subject(&self) -> &PreflightSubject { &self.preflight_subject }

    /// Historical manifest metadata for a held developer operation proposal.
    /// Neither this snapshot nor a matching task is a current source/engine
    /// attestation. No file body, pathname outside the manifest, or grant.
    pub fn proposal_subject(&self, store:&ProjectStore)->Result<WorkerProposalSubject,ProjectError>{
        let binding=&self.proposal_binding.source;
        if binding.profile!=store.profile||binding.profile_path!=store.home
            ||binding.task.plan.role!=crate::project_registry::TaskRole::Developer
            ||store.container_task_scope(&self.project_id,&self.task_id,self.task_revision)?
                !=(binding.task.clone(),binding.board_revision,binding.project_identity,binding.worker_identity){
            return Err(ProjectError::Conflict);
        }
        Ok(WorkerProposalSubject{
            plan_id:self.plan_id.clone(),project_id:self.project_id.clone(),task_id:self.task_id.clone(),
            task_revision:self.task_revision,commit:self.commit.clone(),manifest_sha256:self.manifest_sha256.clone(),
            entries:self.proposal_binding.entries.clone(),
        })
    }
}
/// Immutable historical staged-source/task identity; not an execution grant.
#[derive(Clone,PartialEq,Eq)]
pub struct WorkerProposalSubject{
    pub plan_id:String,pub project_id:String,pub task_id:String,pub task_revision:u64,
    pub commit:String,pub manifest_sha256:String,
    entries:Vec<ManifestEntry>,
}
impl WorkerProposalSubject{
    /// Only a file in the exact previously screened export manifest.
    pub fn old_file_hash(&self,path:&Path)->Option<&str>{
        if !valid_text_path(path){return None;}
        self.entries.iter().find(|e|e.path==path).map(|e|e.sha256.as_str())
    }
}
fn unavailable<T>(_: T) -> ProjectError {
    ProjectError::Unavailable
}
fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}
fn owner_dir(dir: &File, owner: u32, private: bool) -> Result<(), ProjectError> {
    let m = dir.metadata().map_err(unavailable)?;
    if !m.is_dir()
        || m.uid() != owner
        || m.mode() & 0o022 != 0
        || (private && m.mode() & 0o7777 != 0o700)
    {
        return Err(ProjectError::Invalid);
    }
    Ok(())
}
fn open_child_dir(
    parent: &File,
    name: &std::ffi::OsStr,
    owner: u32,
    private: bool,
) -> Result<File, ProjectError> {
    let child =
        File::from(fs::openat(parent, name, dir_flags(), Mode::empty()).map_err(unavailable)?);
    owner_dir(&child, owner, private)?;
    Ok(child)
}
fn private_dir(
    parent: &File,
    name: &std::ffi::OsStr,
    owner: u32,
    allow_existing: bool,
) -> Result<File, ProjectError> {
    match fs::mkdirat(parent, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
        Ok(()) => (),
        Err(rustix::io::Errno::EXIST) if allow_existing => (),
        Err(_) => return Err(ProjectError::Conflict),
    }
    let dir = open_child_dir(parent, name, owner, true)?;
    // Do not allow an existing mount crossing to another filesystem.
    if directory_identity(parent)?.device != directory_identity(&dir)?.device {
        return Err(ProjectError::Conflict);
    }
    parent.sync_all().map_err(unavailable)?;
    Ok(dir)
}
pub(in crate::project_registry) fn valid_text_path(path: &Path) -> bool {
    if !export_path_allowed(path) {
        return false;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "license"
            | "readme"
            | "makefile"
            | "dockerfile"
            | "cmakelists.txt"
            | ".gitignore"
            | ".gitattributes"
            | ".editorconfig"
            | "gemfile"
            | "rakefile"
    ) {
        return true;
    }
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        extension.as_str(),
        "rs" | "toml"
            | "lock"
            | "md"
            | "txt"
            | "json"
            | "jsonl"
            | "yaml"
            | "yml"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "mjs"
            | "cjs"
            | "css"
            | "scss"
            | "html"
            | "xml"
            | "svg"
            | "py"
            | "go"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "java"
            | "kt"
            | "kts"
            | "swift"
            | "rb"
            | "php"
            | "lua"
            | "sql"
            | "sh"
            | "bash"
            | "zsh"
            | "ini"
            | "cfg"
            | "conf"
            | "mod"
            | "sum"
    )
}
// Reuse the same high-confidence secret predicate as curated memory. Source
// export also refuses embedded URI credentials; values are never returned.
pub(in crate::project_registry) fn screen_text(bytes: &[u8]) -> Result<(), ProjectError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ProjectError::Invalid)?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(ProjectError::Invalid);
    }
    let embedded_credentials = [
        "https://",
        "http://",
        "postgres://",
        "postgresql://",
        "mongodb://",
        "redis://",
    ]
    .iter()
    .any(|prefix| {
        text.match_indices(*prefix).any(|(i, _)| {
            let authority = text[i + prefix.len()..]
                .split(|c: char| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '<' | '>'))
                .next()
                .unwrap_or("");
            authority
                .split_once('@')
                .and_then(|(userinfo, _)| userinfo.split_once(':'))
                .is_some_and(|(user, password)| !user.is_empty() && !password.is_empty())
        })
    });
    if crate::curated_memory::contains_clear_credential(text) || embedded_credentials {
        return Err(ProjectError::Invalid);
    }
    Ok(())
}

fn read_entry(worker: &File, entry: &ManifestEntry, owner: u32) -> Result<Vec<u8>, ProjectError> {
    if !valid_text_path(&entry.path) || entry.bytes > MAX_FILE_BYTES {
        return Err(ProjectError::Invalid);
    }
    let mut dir = worker.try_clone().map_err(unavailable)?;
    let parent = entry.path.parent().ok_or(ProjectError::Invalid)?;
    for part in parent.components() {
        let Component::Normal(name) = part else {
            return Err(ProjectError::Invalid);
        };
        dir = open_child_dir(&dir, name, owner, false)?;
    }
    let mut file = File::from(
        fs::openat(
            &dir,
            entry.path.file_name().ok_or(ProjectError::Invalid)?,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(unavailable)?,
    );
    let meta = file.metadata().map_err(unavailable)?;
    if !meta.is_file()
        || meta.uid() != owner
        || meta.nlink() != 1
        || meta.mode() & 0o022 != 0
        || (meta.mode() & 0o100 != 0) != entry.executable
        || meta.len() != entry.bytes
    {
        return Err(ProjectError::Conflict);
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(entry.bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(unavailable)?;
    if bytes.len() as u64 != entry.bytes || format!("{:x}", Sha256::digest(&bytes)) != entry.sha256
    {
        return Err(ProjectError::Conflict);
    }
    screen_text(&bytes)?;
    Ok(bytes)
}
fn validate_manifest(plan: &ContainerExecutionPlan) -> Result<(), ProjectError> {
    let entries = &plan.export_manifest.entries;
    if entries.is_empty()
        || entries.len() > MAX_FILES
        || plan.export_manifest.bytes > MAX_TOTAL_BYTES
        || entries
            .iter()
            .any(|entry| !valid_text_path(&entry.path) || entry.bytes > MAX_FILE_BYTES)
    {
        return Err(ProjectError::Invalid);
    }
    Ok(())
}

fn check_staged_tree(
    root: &File,
    entries: &[ManifestEntry],
    owner: u32,
    start: Instant,
) -> Result<(), ProjectError> {
    use std::os::unix::ffi::OsStrExt;
    let expected: BTreeSet<PathBuf> = entries.iter().map(|e| e.path.clone()).collect();
    let dirs: BTreeSet<PathBuf> = expected
        .iter()
        .flat_map(|p| p.ancestors().skip(1))
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .collect();
    let mut seen = BTreeSet::new();
    let mut pending = vec![PathBuf::new()];
    let mut count = 0usize;
    while let Some(relative) = pending.pop() {
        let mut fd = root.try_clone().map_err(unavailable)?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(ProjectError::Invalid);
            };
            fd = open_child_dir(&fd, name, owner, true)?;
        }
        let listing = rustix::fs::Dir::read_from(&fd).map_err(unavailable)?;
        for item in listing {
            let item = item.map_err(unavailable)?;
            let name = item.file_name().to_bytes();
            if name == b"." || name == b".." {
                continue;
            }
            count += 1;
            if count > MAX_FILES * 2 || start.elapsed() > MAX_SCAN_TIME {
                return Err(ProjectError::Unavailable);
            }
            let path = relative.join(std::ffi::OsStr::from_bytes(name));
            if dirs.contains(&path) {
                pending.push(path);
            } else if expected.contains(&path) {
                if !seen.insert(path) {
                    return Err(ProjectError::Conflict);
                }
            } else {
                return Err(ProjectError::Conflict);
            }
        }
    }
    if seen != expected {
        return Err(ProjectError::Conflict);
    }
    for entry in entries {
        if start.elapsed() > MAX_SCAN_TIME {
            return Err(ProjectError::Unavailable);
        }
        read_entry(root, entry, owner)?;
    }
    Ok(())
}

impl ProjectStore {
    fn checked_export_scope(&self, plan: &ContainerExecutionPlan) -> Result<File, ProjectError> {
        let binding = plan.export_binding.as_ref().ok_or(ProjectError::Conflict)?;
        if !plan.owner_reviewed_plan
            || plan.execution_authorized
            || plan.runtime_isolation_verified
            || binding.profile != self.profile
            || binding.profile_path != self.home
            || binding.confirmed_at.elapsed() > Duration::from_secs(300)
        {
            return Err(ProjectError::Conflict);
        }
        let expected = (
            binding.task.clone(),
            binding.board_revision,
            binding.project_identity,
            binding.worker_identity,
        );
        if self.container_task_scope(&plan.project_id, &plan.task_id, plan.task_revision)?
            != expected
            || self.checked_manifest(&binding.task)? != plan.export_manifest
            || self.container_task_scope(&plan.project_id, &plan.task_id, plan.task_revision)?
                != expected
        {
            return Err(ProjectError::Conflict);
        }
        let worker = open_dir(&binding.task.plan.worker_directory)?;
        if directory_identity(&worker)? != binding.worker_identity {
            return Err(ProjectError::Conflict);
        }
        Ok(worker)
    }

    fn screen_manifest(
        &self,
        plan: &ContainerExecutionPlan,
        worker: &File,
    ) -> Result<(), ProjectError> {
        let started = Instant::now();
        validate_manifest(plan)?;
        for entry in &plan.export_manifest.entries {
            if started.elapsed() > MAX_SCAN_TIME {
                return Err(ProjectError::Unavailable);
            }
            read_entry(worker, entry, self.profile.owner)?;
        }
        Ok(())
    }

    /// Read-only second review; no stage directory created. Opaque consumed
    /// confirmed plan contains the exact source binding, not a JSON grant.
    pub fn review_source_export(
        &self,
        plan: ContainerExecutionPlan,
    ) -> Result<SourceExportReview, ProjectError> {
        validate_manifest(&plan)?;
        let worker = self.checked_export_scope(&plan)?;
        self.screen_manifest(&plan, &worker)?;
        self.checked_export_scope(&plan)?;
        let preview = SourceExportPreview {
            plan_id: plan.plan_id.clone(),
            project_id: plan.project_id.clone(),
            task_id: plan.task_id.clone(),
            task_revision: plan.task_revision,
            commit: plan.commit.clone(),
            manifest_sha256: plan.export_manifest.manifest_sha256.clone(),
            file_count: plan.export_manifest.entries.len(),
            bytes: plan.export_manifest.bytes,
            screening_policy: POLICY,
            screening_passed: true,
            export_created: false,
            execution_authorized: false,
        };
        Ok(SourceExportReview {
            plan,
            preview,
            reviewed_at: Instant::now(),
        })
    }

    /// Explicit owner confirmation stages only exact screened text source in
    /// a newly created private directory. Never delete/reuse a failed stage.
    /// A completion marker is published exclusively after all writes and CAS.
    pub fn confirm_source_export(
        &self,
        review: SourceExportReview,
    ) -> Result<SourceStageReceipt, ProjectError> {
        if review.reviewed_at.elapsed() > Duration::from_secs(300) {
            return Err(ProjectError::Conflict);
        }
        let plan = review.plan;
        let worker = self.checked_export_scope(&plan)?;
        self.screen_manifest(&plan, &worker)?;
        self.checked_export_scope(&plan)?;
        let uuid = uuid::Uuid::parse_str(&plan.plan_id).map_err(|_| ProjectError::Invalid)?;
        if uuid.to_string() != plan.plan_id {
            return Err(ProjectError::Invalid);
        }
        let start = Instant::now();
        let profile = self.directory()?;
        let root = private_dir(&profile, ROOT.as_ref(), self.profile.owner, true)?;
        // Atomic mkdir of the exact plan ID: never overwrite/reuse any old
        // staged or incomplete tree, even after crash/restart.
        let stage = private_dir(&root, plan.plan_id.as_ref(), self.profile.owner, false)?;
        let source = private_dir(&stage, "source".as_ref(), self.profile.owner, false)?;
        let mut created_dirs = BTreeSet::new();
        for entry in &plan.export_manifest.entries {
            if start.elapsed() > MAX_SCAN_TIME
                || review.reviewed_at.elapsed() > Duration::from_secs(300)
            {
                return Err(ProjectError::Unavailable);
            }
            // Exact source hash + content screen again immediately before copy.
            let bytes = read_entry(&worker, entry, self.profile.owner)?;
            let mut dir = source.try_clone().map_err(unavailable)?;
            let mut relative = PathBuf::new();
            for part in entry
                .path
                .parent()
                .ok_or(ProjectError::Invalid)?
                .components()
            {
                let Component::Normal(name) = part else {
                    return Err(ProjectError::Invalid);
                };
                relative.push(name);
                dir = if created_dirs.insert(relative.clone()) {
                    private_dir(&dir, name, self.profile.owner, false)?
                } else {
                    open_child_dir(&dir, name, self.profile.owner, true)?
                };
            }
            let mode = Mode::RUSR
                | Mode::WUSR
                | if entry.executable {
                    Mode::XUSR
                } else {
                    Mode::empty()
                };
            let mut file = File::from(
                fs::openat(
                    &dir,
                    entry.path.file_name().ok_or(ProjectError::Invalid)?,
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    mode,
                )
                .map_err(unavailable)?,
            );
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(unavailable)?;
            let meta = file.metadata().map_err(unavailable)?;
            if meta.uid() != self.profile.owner
                || !meta.is_file()
                || meta.nlink() != 1
                || meta.mode() & 0o7777 != if entry.executable { 0o700 } else { 0o600 }
                || meta.len() != entry.bytes
            {
                return Err(ProjectError::Conflict);
            }
            dir.sync_all().map_err(unavailable)?;
        }
        source.sync_all().map_err(unavailable)?;
        // Re-read every staged file from the owned source descriptor and
        // reject unexpected entries (including symlinks) before publication.
        check_staged_tree(
            &source,
            &plan.export_manifest.entries,
            self.profile.owner,
            start,
        )?;
        #[cfg(test)]
        AFTER_FIRST_STAGE_CHECK.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        // Linearize final task/board CAS and receipt publish with the same
        // bounded lock used by task-review/cancel. Copy itself is unlocked so
        // a cancellation during staging prevents completion on this CAS.
        let final_profile = self.directory()?;
        let board_lock = open_regular(
            &final_profile,
            "project.tasks.lock",
            OFlags::RDWR,
            self.profile.owner,
        )?
        .ok_or(ProjectError::Unavailable)?;
        let _board_guard =
            crate::profile_lock::ProfileLock::acquire(board_lock).map_err(unavailable)?;
        self.checked_export_scope(&plan)?;
        let current_profile = self.directory()?;
        let current_root =
            open_child_dir(&current_profile, ROOT.as_ref(), self.profile.owner, true)?;
        let current_stage = open_child_dir(
            &current_root,
            plan.plan_id.as_ref(),
            self.profile.owner,
            true,
        )?;
        let current_source =
            open_child_dir(&current_stage, "source".as_ref(), self.profile.owner, true)?;
        if directory_identity(&current_root)? != directory_identity(&root)?
            || directory_identity(&current_stage)? != directory_identity(&stage)?
            || directory_identity(&current_source)? != directory_identity(&source)?
        {
            return Err(ProjectError::Conflict);
        }
        // Recheck the exact staged tree while holding the final board CAS
        // lock, immediately before publishing the receipt. Carry the original
        // deadline forward; this is not proof against a hostile same-owner
        // concurrent mutation and grants no execution capability.
        check_staged_tree(
            &current_source,
            &plan.export_manifest.entries,
            self.profile.owner,
            start,
        )?;
        if start.elapsed() > MAX_SCAN_TIME
            || review.reviewed_at.elapsed() > Duration::from_secs(300)
            || directory_identity(&self.directory()?)? != self.profile
        {
            return Err(ProjectError::Conflict);
        }
        let preflight_subject = PreflightSubject::from_plan(&plan);
        let proposal_entries=plan.export_manifest.entries.clone();
        let proposal_binding=plan.export_binding.ok_or(ProjectError::Conflict)?;
        let receipt = SourceStageReceipt {
            plan_id: plan.plan_id.clone(),
            project_id: plan.project_id,
            task_id: plan.task_id,
            task_revision: plan.task_revision,
            commit: plan.commit,
            manifest_sha256: plan.export_manifest.manifest_sha256,
            file_count: plan.export_manifest.entries.len(),
            bytes: plan.export_manifest.bytes,
            staged_source: PathBuf::from(ROOT).join(&plan.plan_id).join("source"),
            screening_policy: POLICY,
            screening_passed: true,
            export_created: true,
            runtime_isolation_verified: false,
            execution_authorized: false,
            preflight_subject,
            proposal_binding:WorkerProposalBinding{source:proposal_binding,entries:proposal_entries},
        };
        let body = serde_json::to_vec_pretty(&receipt).map_err(unavailable)?;
        let mut pending = File::from(
            fs::openat(
                &stage,
                "receipt.pending",
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(unavailable)?,
        );
        pending
            .write_all(&body)
            .and_then(|_| pending.sync_all())
            .map_err(unavailable)?;
        // Link creates the complete receipt atomically WITHOUT overwriting.
        // If interrupted before pending unlink, it is not a single-link receipt;
        // restart still cannot reconstruct the private typed authorization.
        fs::linkat(
            &stage,
            "receipt.pending",
            &stage,
            "complete.json",
            AtFlags::empty(),
        )
        .map_err(unavailable)?;
        fs::unlinkat(&stage, "receipt.pending", AtFlags::empty()).map_err(unavailable)?;
        stage.sync_all().map_err(unavailable)?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_registry::{TaskChange, TaskPlan, TaskRole};
    use std::{
        fs as stdfs,
        os::unix::fs::{symlink, MetadataExt},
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
        assert!(output.status.success(), "isolated Git fixture failed");
        String::from_utf8(output.stdout).unwrap().trim().into()
    }
    struct Fixture {
        _temp: tempfile::TempDir,
        profile: PathBuf,
        project: PathBuf,
        worker: PathBuf,
        path: PathBuf,
        content: Vec<u8>,
    }
    impl Fixture {
        fn new(path: &str, bytes: &[u8]) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let profile = base.join("profile");
            let project = base.join("project");
            let worker = base.join("worker");
            stdfs::create_dir(&profile).unwrap();
            stdfs::create_dir(&project).unwrap();
            git(&project, &["init", "-q"]);
            let relative = PathBuf::from(path);
            let file = project.join(&relative);
            stdfs::create_dir_all(file.parent().unwrap()).unwrap();
            stdfs::write(&file, bytes).unwrap();
            git(&project, &["add", "."]);
            git(&project, &["commit", "-qm", "fixture"]);
            let commit = git(&project, &["rev-parse", "HEAD"]);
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
            let store = ProjectStore::open(&profile).unwrap();
            store
                .register_reviewed(store.review("project", "Fixture", &project).unwrap())
                .unwrap();
            let plan = TaskPlan {
                id: "dev".into(),
                project_id: "project".into(),
                role: TaskRole::Developer,
                title: "Fixture".into(),
                description: "Synthetic source only".into(),
                worker_directory: worker.clone(),
                commit,
                dependencies: vec![],
            };
            store
                .apply_reviewed_task(store.review_task_proposal(plan).unwrap())
                .unwrap();
            store
                .apply_reviewed_task(
                    store
                        .review_task_change("project", "dev", 1, TaskChange::ReviewPlan)
                        .unwrap(),
                )
                .unwrap();
            Self {
                _temp: temp,
                profile,
                project,
                worker,
                path: relative,
                content: bytes.to_vec(),
            }
        }
        fn store(&self) -> ProjectStore {
            ProjectStore::open(&self.profile).unwrap()
        }
        fn plan(&self) -> ContainerExecutionPlan {
            let store = self.store();
            let image = format!(
                "registry.example.invalid/nero/worker@sha256:{}",
                "a".repeat(64)
            );
            store
                .confirm_container_plan(
                    store
                        .review_container_plan("project", "dev", 2, &image)
                        .unwrap(),
                )
                .unwrap()
        }
        fn review(&self) -> SourceExportReview {
            self.store().review_source_export(self.plan()).unwrap()
        }
    }
    #[test]
    fn source_stage_exact_copy_private_no_git_no_runtime_and_atomic_receipt() {
        let f = Fixture::new("src/main.rs", b"fn main() {}\n");
        let review = f.review();
        assert!(review.preview().screening_passed);
        assert!(!review.preview().export_created);
        assert!(!f.profile.join(ROOT).exists());
        let receipt = f.store().confirm_source_export(review).unwrap();
        assert!(receipt.export_created);
        assert!(!receipt.execution_authorized && !receipt.runtime_isolation_verified);
        let source = f.profile.join(&receipt.staged_source);
        let stage = source.parent().unwrap();
        assert_eq!(stdfs::read(source.join(&f.path)).unwrap(), f.content);
        assert_eq!(stdfs::read(f.worker.join(&f.path)).unwrap(), f.content);
        assert_eq!(stdfs::read(f.project.join(&f.path)).unwrap(), f.content);
        assert!(!source.join(".git").exists());
        for path in [&source, stage, &f.profile.join(ROOT)] {
            assert_eq!(stdfs::metadata(path).unwrap().mode() & 0o7777, 0o700);
        }
        let meta = stdfs::metadata(source.join(&f.path)).unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o600);
        assert_eq!(meta.nlink(), 1);
        let marker = stage.join("complete.json");
        assert_eq!(stdfs::metadata(&marker).unwrap().nlink(), 1);
        let value: serde_json::Value =
            serde_json::from_slice(&stdfs::read(marker).unwrap()).unwrap();
        assert_eq!(value["export_created"], true);
        assert_eq!(value["execution_authorized"], false);
        assert!(!stage.join("receipt.pending").exists());
    }
    #[test]
    fn source_screen_refuses_binary_unknown_and_high_confidence_secrets_before_staging() {
        let token = format!("let token = \"ghp_{}\";\n", "A".repeat(36));
        let f = Fixture::new("src/fixture.rs", token.as_bytes());
        assert!(f.store().review_source_export(f.plan()).is_err());
        assert!(!f.profile.join(ROOT).exists());
        let binary = Fixture::new("fixture.txt", b"fixture\x00\xff");
        assert!(binary.store().review_source_export(binary.plan()).is_err());
        assert!(!binary.profile.join(ROOT).exists());
        let unknown = Fixture::new("fixture.dat", b"benign unknown type");
        assert!(unknown
            .store()
            .review_source_export(unknown.plan())
            .is_err());
        assert!(!unknown.profile.join(ROOT).exists());
        assert!(screen_text(b"hello world\n").is_ok());
        assert!(screen_text(format!("-----BEGIN {}-----", "PRIVATE KEY").as_bytes()).is_err());
        assert!(screen_text(format!("AKIA{}", "A".repeat(16)).as_bytes()).is_err());
        assert!(screen_text(b"https://fixture:fixture-secret@example.invalid").is_err());
        assert!(screen_text(
            format!(
                "eyJ{}.{}.{}",
                "A".repeat(12),
                "B".repeat(20),
                "C".repeat(20)
            )
            .as_bytes()
        )
        .is_err());
    }
    #[test]
    fn source_stage_screen_rejects_explicit_literals_and_new_token_forms_not_references() {
        let cases = [
            format!("password = \"{}\"", "synthetic-fixture-literal"),
            format!("OPENAI_API_KEY={}", "opaque-fixture-value"),
            format!("{}{}", "sk_live_", "A".repeat(24)),
            format!("{}{}", "AIza", "B".repeat(35)),
        ];
        for text in cases {
            assert!(screen_text(text.as_bytes()).is_err());
        }
        for text in [
            "let password = read_password();",
            "const API_KEY = process.env.OPENAI_API_KEY;",
            "let api_key = std::env::var(\"OPENAI_API_KEY\");",
            "const api_key = DEFAULT_API_KEY;",
            "password: <placeholder>",
            "api key: example",
            "# Rotate API keys quarterly",
            "password: rotate quarterly",
        ] {
            assert!(
                screen_text(text.as_bytes()).is_ok(),
                "safe code or note rejected: {text}"
            );
        }
        // Exercise actual owner-local reviewed staging against tracked text
        // with an opaque high-confidence assignment. No staging is created.
        let f = Fixture::new("fixture.txt", b"password = \"synthetic-fixture-literal\"");
        assert!(f.store().review_source_export(f.plan()).is_err());
        assert!(!f.profile.join(ROOT).exists());
    }
    #[test]
    fn source_stage_final_recheck_refuses_mutation_after_first_verification() {
        let f = Fixture::new("fixture.txt", b"fixture");
        let review = f.review();
        let stage = f.profile.join(ROOT).join(&review.preview.plan_id);
        let path = stage.join("source/fixture.txt");
        AFTER_FIRST_STAGE_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                assert_eq!(stdfs::read(&path).unwrap(), b"fixture");
                stdfs::write(&path, b"changed").unwrap();
            }))
        });
        assert!(f.store().confirm_source_export(review).is_err());
        assert!(!stage.join("complete.json").exists());
        assert!(!stage.join("receipt.pending").exists());
        assert_eq!(
            stdfs::read(stage.join("source/fixture.txt")).unwrap(),
            b"changed"
        );
    }
    #[test]
    fn source_stage_refuses_stale_task_and_changed_source_before_any_write() {
        let f = Fixture::new("fixture.txt", b"fixture");
        let review = f.review();
        stdfs::write(f.worker.join(&f.path), b"changed").unwrap();
        assert!(f.store().confirm_source_export(review).is_err());
        assert!(!f.profile.join(ROOT).exists());
        stdfs::write(f.worker.join(&f.path), &f.content).unwrap();
        let review = f.review();
        let store = f.store();
        store
            .apply_reviewed_task(
                store
                    .review_task_change("project", "dev", 2, TaskChange::Cancel)
                    .unwrap(),
            )
            .unwrap();
        assert!(store.confirm_source_export(review).is_err());
        assert!(!f.profile.join(ROOT).exists());
    }
    #[test]
    fn source_stage_rejects_symlink_root_and_existing_plan_preserves_sentinel() {
        let f = Fixture::new("fixture.txt", b"fixture");
        let review = f.review();
        let outside = f.project.join("outside");
        stdfs::create_dir(&outside).unwrap();
        let sentinel = outside.join("sentinel");
        stdfs::write(&sentinel, b"unchanged").unwrap();
        symlink(&outside, f.profile.join(ROOT)).unwrap();
        assert!(f.store().confirm_source_export(review).is_err());
        assert_eq!(stdfs::read(&sentinel).unwrap(), b"unchanged");
        stdfs::remove_file(f.profile.join(ROOT)).unwrap();
        let review = f.review();
        let stage = f.profile.join(ROOT).join(&review.preview.plan_id);
        stdfs::create_dir_all(&stage).unwrap();
        use std::os::unix::fs::PermissionsExt;
        stdfs::set_permissions(f.profile.join(ROOT), stdfs::Permissions::from_mode(0o700)).unwrap();
        stdfs::set_permissions(&stage, stdfs::Permissions::from_mode(0o700)).unwrap();
        stdfs::write(stage.join("sentinel"), b"unchanged").unwrap();
        assert!(f.store().confirm_source_export(review).is_err());
        assert_eq!(stdfs::read(stage.join("sentinel")).unwrap(), b"unchanged");
        assert!(!stage.join("complete.json").exists());
    }
    #[test]
    fn source_stage_wrong_profile_and_expired_review_refused() {
        let f = Fixture::new("fixture.txt", b"fixture");
        let review = f.review();
        let other = f.profile.with_extension("other");
        stdfs::create_dir(&other).unwrap();
        assert!(ProjectStore::open(&other)
            .unwrap()
            .confirm_source_export(review)
            .is_err());
        assert!(!other.join(ROOT).exists());
        let mut review = f.review();
        review.reviewed_at = Instant::now() - Duration::from_secs(301);
        assert!(f.store().confirm_source_export(review).is_err());
        assert!(!f.profile.join(ROOT).exists());
    }
    #[test]
    fn source_stage_final_lock_contention_leaves_private_incomplete_quarantine() {
        let f = Fixture::new("fixture.txt", b"fixture");
        let review = f.review();
        let stage = f.profile.join(ROOT).join(&review.preview.plan_id);
        let store = f.store();
        let profile = store.directory().unwrap();
        let lock = open_regular(
            &profile,
            "project.tasks.lock",
            OFlags::RDWR,
            store.profile.owner,
        )
        .unwrap()
        .unwrap();
        let guard = crate::profile_lock::ProfileLock::acquire(lock).unwrap();
        assert!(store.confirm_source_export(review).is_err());
        drop(guard);
        // Earlier writes were private and may remain only as quarantine.
        assert!(stage.exists());
        assert_eq!(stdfs::metadata(&stage).unwrap().mode() & 0o7777, 0o700);
        assert!(!stage.join("complete.json").exists());
        assert!(!stage.join("receipt.pending").exists());
        assert_eq!(
            stdfs::read(stage.join("source").join("fixture.txt")).unwrap(),
            b"fixture"
        );
    }
}

//! Typed, owner-reviewed container _plan_. It is NOT an execution grant,
//! Docker command, archive, validated image, or attestation of isolation.
//! There are deliberately no engine calls or host paths in the public plan.
//! A future executor must independently attest the engine, image, secure
//! export and actual runtime controls before starting any workload.
use super::{Identity, ProjectError, ProjectStore, TaskRole, TaskSummary};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

mod source_export;
pub(super) use source_export::{valid_text_path, screen_text};
mod engine_preflight;
pub use engine_preflight::{EngineSelection, KnownEnginePlatform, LocalEngineTransport, EnginePreflightEvidence, EnginePreflightError};
use source_export::SourceBinding;
pub use source_export::{SourceExportPreview, SourceExportReview, SourceStageReceipt, WorkerProposalSubject};

const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct ManifestEntry {
    pub(super) path: PathBuf,
    pub(super) bytes: u64,
    pub(super) executable: bool,
    pub(super) sha256: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ExportManifest {
    version: u32,
    digest_algorithm: &'static str,
    manifest_sha256: String,
    entries: Vec<ManifestEntry>,
    bytes: u64,
    export_created: bool,
    secret_scan_completed: bool,
}
impl ExportManifest {
    fn new(entries: Vec<ManifestEntry>) -> Result<Self, ProjectError> {
        if entries.is_empty()
            || entries
                .iter()
                .any(|entry| !export_path_allowed(&entry.path))
        {
            return Err(ProjectError::Invalid);
        }
        let mut names = BTreeMap::new();
        // Reject file and directory case aliases before a future export to a
        // different filesystem. Repeated exact ancestor paths are expected.
        for entry in &entries {
            for path in entry.path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
                let key = path.to_string_lossy().to_ascii_lowercase();
                if let Some(previous) = names.insert(key, path.to_path_buf()) {
                    if previous.as_path() != path {
                        return Err(ProjectError::Invalid);
                    }
                }
            }
        }
        let bytes = entries.iter().try_fold(0u64, |sum, e| {
            sum.checked_add(e.bytes).ok_or(ProjectError::Invalid)
        })?;
        let canonical = serde_json::to_vec(&entries).map_err(|_| ProjectError::Unavailable)?;
        if canonical.len() > MAX_MANIFEST_BYTES {
            return Err(ProjectError::Invalid);
        }
        // Entries sorted by normalized relative paths by the worktree verifier;
        // version identifies the exact serde_json encoding of this field order.
        let manifest_sha256 = format!("{:x}", Sha256::digest(&canonical));
        Ok(Self {
            version: 1,
            digest_algorithm: "sha256-entry-json-v1",
            manifest_sha256,
            entries,
            bytes,
            export_created: false,
            secret_scan_completed: false,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
struct RuntimeRequirements {
    image_pull_policy: &'static str,
    network: &'static str,
    pid_namespace: &'static str,
    ipc_namespace: &'static str,
    uts_namespace: &'static str,
    security_profile: &'static str,
    uid: u32,
    gid: u32,
    read_only_root: bool,
    privileged: bool,
    drop_all_capabilities: bool,
    no_new_privileges: bool,
    host_bind_mounts: [&'static str; 0],
    host_environment: [&'static str; 0],
    device_passthrough: [&'static str; 0],
    source_transfer: &'static str,
    scratch: &'static str,
    scratch_identity: String,
    scratch_created: bool,
    cpu_millis: u32,
    memory_bytes: u64,
    pids_limit: u32,
    tmpfs_bytes: u64,
    tmpfs_options: &'static str,
    scratch_bytes_limit: u64,
    output_bytes_limit: u64,
    timeout_seconds: u32,
    cleanup: &'static str,
    entrypoint: &'static str,
    failure_policy: &'static str,
}
impl RuntimeRequirements {
    fn new(plan_id: &str) -> Self {
        Self {
            image_pull_policy: "never", network: "none",
            pid_namespace: "private", ipc_namespace: "private", uts_namespace: "private",
            security_profile: "require verified restrictive seccomp and platform confinement; never unconfined",
            uid: 65532, gid: 65532, read_only_root: true, privileged: false,
            drop_all_capabilities: true, no_new_privileges: true,
            host_bind_mounts: [], host_environment: [], device_passthrough: [],
            source_transfer: "fresh verified manifest copy only; original repository and .git never mounted",
            scratch: "fresh engine-owned per-plan volume only; no host path",
            scratch_identity: format!("nero-worker-{plan_id}"),
            scratch_created: false, cpu_millis: 2000, memory_bytes: 1024 * 1024 * 1024,
            pids_limit: 64, tmpfs_bytes: 128 * 1024 * 1024, tmpfs_options: "nosuid,nodev,noexec,mode=0700", scratch_bytes_limit: 2 * 1024 * 1024 * 1024,
            output_bytes_limit: 1024 * 1024, timeout_seconds: 300,
            cleanup: "remove only engine-attested owned container and fresh volume on termination, cancellation or timeout; never delete host paths",
            entrypoint: "unresolved; separately attest trusted worker entrypoint; never run image default entrypoint",
            failure_policy: "refuse if any runtime control or disk quota cannot be independently enforced",
        }
    }
}

/// Serialize only; no Deserialize, public constructor, mutable arguments, shell
/// command, or executor integration. The plan cannot grant runtime permission.
#[derive(Debug, Serialize)]
pub struct ContainerExecutionPlan {
    version: u32,
    plan_id: String,
    project_id: String,
    task_id: String,
    task_revision: u64,
    role: TaskRole,
    commit: String,
    image: String,
    export_manifest: ExportManifest,
    requirements: RuntimeRequirements,
    owner_reviewed_plan: bool,
    engine_attested: bool,
    image_verified: bool,
    runtime_isolation_verified: bool,
    execution_authorized: bool,
    #[serde(skip)]
    export_binding: Option<SourceBinding>,
}
impl ContainerExecutionPlan {
    pub fn plan_id(&self) -> &str {
        &self.plan_id
    }
    pub fn task_id(&self) -> &str {
        &self.task_id
    }
}

/// Exact, one-use owner review proposal, not serializable and not a grant.
pub struct ContainerPlanReview {
    profile: Identity,
    profile_path: PathBuf,
    task: TaskSummary,
    board_revision: u64,
    project_identity: Identity,
    worker_identity: Identity,
    reviewed_at: Instant,
    preview: ContainerExecutionPlan,
}
impl ContainerPlanReview {
    pub fn preview(&self) -> &ContainerExecutionPlan {
        &self.preview
    }
}

fn valid_image(image: &str) -> bool {
    if image.len() > 512 {
        return false;
    }
    let Some((name, digest)) = image.split_once("@sha256:") else {
        return false;
    };
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return false;
    }
    let mut components = name.split('/');
    let Some(registry) = components.next() else {
        return false;
    };
    // Explicit registry identity, no implicit hub, URL, tag, port, userinfo
    // or path/argument injection. Future engine uses local image only.
    if !registry.contains('.')
        || registry.contains("..")
        || registry.starts_with('.')
        || registry.ends_with('.')
    {
        return false;
    }
    let parts: Vec<_> = name.split('/').collect();
    parts.len() >= 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                && part
                    .as_bytes()
                    .last()
                    .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                && !part.contains("..")
                && part.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
                })
        })
}

/// Deny risky paths before any manifest bytes are read. Filename screening
/// cannot establish absence of embedded credentials; future export must scan
/// content and receive separate owner review before any copy or launch.
pub(super) fn export_path_allowed(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    if raw.is_empty()
        || raw.len() > 512
        || raw
            .chars()
            .any(|c| !c.is_ascii() || c.is_control() || matches!(c, '\\' | ':'))
        || path.as_os_str() != path.components().collect::<PathBuf>().as_os_str()
    {
        return false;
    }
    path.components().all(|component| {
        let Component::Normal(name) = component else {
            return false;
        };
        let Some(name) = name.to_str() else {
            return false;
        };
        let name = name.to_ascii_lowercase();
        if name.trim() != name || name.ends_with('.') || name.len() > 128 {
            return false;
        }
        !matches!(
            name.as_str(),
            ".git"
                | ".ssh"
                | ".aws"
                | ".kube"
                | ".docker"
                | ".gnupg"
                | ".config"
                | ".netrc"
                | ".npmrc"
                | ".pypirc"
                | ".git-credentials"
                | "credentials"
                | "credentials.json"
                | "secrets"
                | "secrets.json"
                | "token.json"
                | "tokens.json"
                | "service-account.json"
                | "id_rsa"
                | "id_ed25519"
                | "id_ecdsa"
                | "id_dsa"
                | "docker.sock"
                | ".ds_store"
        ) && !name.starts_with(".env")
            && ![".pem", ".key", ".p12", ".pfx", ".sock", ".sqlite", ".db"]
                .iter()
                .any(|suffix| name.ends_with(*suffix))
    })
}

impl ProjectStore {
    fn checked_manifest(&self, task: &TaskSummary) -> Result<ExportManifest, ProjectError> {
        let (ready, entries) = self.verify_worker_manifest(
            &task.plan.project_id,
            &task.plan.worker_directory,
            &task.plan.commit,
        )?;
        if !ready.detached_clean_linked_worktree || !ready.storage_ready {
            return Err(ProjectError::Conflict);
        }
        ExportManifest::new(entries)
    }

    /// Owner selects one already reviewed project task and pinned image. Does
    /// not resolve/pull images, create scratch volumes, export, or run anything.
    pub fn review_container_plan(
        &self,
        project_id: &str,
        task_id: &str,
        revision: u64,
        image: &str,
    ) -> Result<ContainerPlanReview, ProjectError> {
        if !valid_image(image) {
            return Err(ProjectError::Invalid);
        }
        let scope = self.container_task_scope(project_id, task_id, revision)?;
        let (task, board_revision, project_identity, worker_identity) = scope;
        let export_manifest = self.checked_manifest(&task)?;
        if self.container_task_scope(project_id, task_id, revision)?
            != (
                task.clone(),
                board_revision,
                project_identity,
                worker_identity,
            )
        {
            return Err(ProjectError::Conflict);
        }
        let plan_id = uuid::Uuid::new_v4().to_string();
        let preview = ContainerExecutionPlan {
            version: 1,
            plan_id: plan_id.clone(),
            project_id: project_id.into(),
            task_id: task_id.into(),
            task_revision: revision,
            role: task.plan.role,
            commit: task.plan.commit.clone(),
            image: image.into(),
            export_manifest,
            requirements: RuntimeRequirements::new(&plan_id),
            owner_reviewed_plan: false,
            engine_attested: false,
            image_verified: false,
            runtime_isolation_verified: false,
            execution_authorized: false,
            export_binding: None,
        };
        Ok(ContainerPlanReview {
            profile: self.profile,
            profile_path: self.home.clone(),
            task,
            board_revision,
            project_identity,
            worker_identity,
            reviewed_at: Instant::now(),
            preview,
        })
    }

    /// Consume only after trusted owner reviews exact preview. Revalidate
    /// task/board revision, profile, worker identity, commit and full manifest.
    /// Returns a plan for later inspection, not an execution grant.
    pub fn confirm_container_plan(
        &self,
        proposal: ContainerPlanReview,
    ) -> Result<ContainerExecutionPlan, ProjectError> {
        if proposal.profile != self.profile
            || proposal.profile_path != self.home
            || proposal.reviewed_at.elapsed() > Duration::from_secs(300)
        {
            return Err(ProjectError::Conflict);
        }
        let project = &proposal.preview.project_id;
        let task = &proposal.preview.task_id;
        let revision = proposal.preview.task_revision;
        let expected = (
            proposal.task,
            proposal.board_revision,
            proposal.project_identity,
            proposal.worker_identity,
        );
        if self.container_task_scope(project, task, revision)? != expected
            || self.checked_manifest(&expected.0)? != proposal.preview.export_manifest
            || self.container_task_scope(project, task, revision)? != expected
            || proposal.reviewed_at.elapsed() > Duration::from_secs(300)
        {
            return Err(ProjectError::Conflict);
        }
        let mut plan = proposal.preview;
        plan.owner_reviewed_plan = true;
        plan.export_binding = Some(SourceBinding {
            profile: self.profile,
            profile_path: self.home.clone(),
            task: expected.0,
            board_revision: expected.1,
            project_identity: expected.2,
            worker_identity: expected.3,
            confirmed_at: Instant::now(),
        });
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_registry::{TaskChange, TaskPlan};
    use std::{fs, process::Command};
    fn image() -> String {
        format!(
            "registry.example.invalid/nero/worker@sha256:{}",
            "a".repeat(64)
        )
    }
    fn git(dir: &Path, args: &[&str]) -> String {
        let result = Command::new("/usr/bin/git")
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
        assert!(result.status.success(), "isolated Git fixture failed");
        String::from_utf8(result.stdout).unwrap().trim().into()
    }
    struct Fixture {
        _temp: tempfile::TempDir,
        profile: PathBuf,
        project: PathBuf,
        worker: PathBuf,
        commit: String,
    }
    impl Fixture {
        fn create(path: &str) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let profile = root.join("host/profiles/owner");
            let project = root.join("project");
            let worker = root.join("worker");
            fs::create_dir_all(&profile).unwrap();
            fs::create_dir(&project).unwrap();
            git(&project, &["init", "-q"]);
            let file = project.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, b"fixture source").unwrap();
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
                id: "developer".into(),
                project_id: "project".into(),
                role: TaskRole::Developer,
                title: "Fixture".into(),
                description: "Read-only planning".into(),
                worker_directory: worker.clone(),
                commit: commit.clone(),
                dependencies: vec![],
            };
            store
                .apply_reviewed_task(store.review_task_proposal(plan).unwrap())
                .unwrap();
            Self {
                _temp: temp,
                profile,
                project,
                worker,
                commit,
            }
        }
        fn store(&self) -> ProjectStore {
            ProjectStore::open(&self.profile).unwrap()
        }
        fn approve_task(&self) {
            let store = self.store();
            store
                .apply_reviewed_task(
                    store
                        .review_task_change("project", "developer", 1, TaskChange::ReviewPlan)
                        .unwrap(),
                )
                .unwrap();
        }
        fn review_plan(&self) -> ContainerPlanReview {
            self.store()
                .review_container_plan("project", "developer", 2, &image())
                .unwrap()
        }
    }
    #[test]
    fn typed_plan_has_fixed_isolation_requirements_no_host_paths_or_execution_grant() {
        let f = Fixture::create("src/example.rs");
        let store = f.store();
        assert!(store
            .review_container_plan("project", "developer", 1, &image())
            .is_err());
        f.approve_task();
        let before = fs::read(f.profile.join("project.tasks.json")).unwrap();
        let first = f.review_plan();
        let second = f.review_plan();
        assert_ne!(first.preview().plan_id(), second.preview().plan_id());
        assert_ne!(
            first.preview.requirements.scratch_identity,
            second.preview.requirements.scratch_identity
        );
        assert!(!first.preview.owner_reviewed_plan);
        assert!(!first.preview.execution_authorized);
        let plan = store.confirm_container_plan(first).unwrap();
        let value = serde_json::to_value(&plan).unwrap();
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(value["owner_reviewed_plan"], true);
        assert_eq!(value["execution_authorized"], false);
        assert_eq!(value["runtime_isolation_verified"], false);
        assert_eq!(value["engine_attested"], false);
        assert_eq!(value["image_verified"], false);
        assert_eq!(value["requirements"]["image_pull_policy"], "never");
        assert_eq!(value["requirements"]["network"], "none");
        assert_eq!(value["requirements"]["read_only_root"], true);
        assert_eq!(value["requirements"]["uid"], 65532);
        assert_eq!(value["requirements"]["gid"], 65532);
        assert_eq!(value["requirements"]["privileged"], false);
        assert_eq!(value["requirements"]["drop_all_capabilities"], true);
        assert_eq!(value["requirements"]["no_new_privileges"], true);
        assert_eq!(
            value["requirements"]["host_bind_mounts"],
            serde_json::json!([])
        );
        assert_eq!(
            value["requirements"]["host_environment"],
            serde_json::json!([])
        );
        assert_eq!(
            value["requirements"]["device_passthrough"],
            serde_json::json!([])
        );
        assert_eq!(value["requirements"]["cpu_millis"], 2000);
        assert_eq!(value["requirements"]["pids_limit"], 64);
        assert_eq!(value["requirements"]["timeout_seconds"], 300);
        assert_eq!(value["requirements"]["scratch_created"], false);
        assert_eq!(value["export_manifest"]["export_created"], false);
        assert_eq!(value["export_manifest"]["secret_scan_completed"], false);
        assert_eq!(
            value["export_manifest"]["entries"][0]["path"],
            "src/example.rs"
        );
        assert_eq!(
            value["export_manifest"]["entries"][0]["sha256"],
            format!("{:x}", Sha256::digest(b"fixture source"))
        );
        assert_eq!(value["commit"], f.commit);
        assert!(!json.contains(f.project.to_str().unwrap()));
        assert!(!json.contains(f.worker.to_str().unwrap()));
        assert!(!json.contains(f.profile.to_str().unwrap()));
        assert!(!json.contains("fixture source"));
        assert!(value.get("argv").is_none() && value.get("command").is_none());
        assert_eq!(
            fs::read(f.profile.join("project.tasks.json")).unwrap(),
            before
        );
        // Nothing was instantiated; a second independent plan remains only a plan.
        assert!(!f.worker.join(&plan.requirements.scratch_identity).exists());
        assert!(store.confirm_container_plan(second).is_ok());
    }
    #[test]
    fn reject_unpinned_image_private_paths_and_case_aliases() {
        for invalid in [
            "ubuntu:latest",
            "/tmp/worker",
            "registry.example.invalid/image:tag",
            "https://registry.example.invalid/image@sha256:abc",
            "registry.example.invalid/user@secret",
            "registry.example.invalid/../image",
            "--privileged",
            "docker.sock",
        ] {
            assert!(!valid_image(invalid));
        }
        assert!(valid_image(&image()));
        for path in [
            "/etc/passwd",
            "../src.rs",
            ".git/config",
            ".ssh/id_rsa",
            ".aws/credentials",
            ".kube/config",
            ".env",
            "src/.env.local",
            "creds/service-account.json",
            "key.pem",
            "docker.sock",
            "C:\\private",
            "src//file.rs",
            "src/../file.rs",
            "src/trailing.",
        ] {
            assert!(!export_path_allowed(Path::new(path)), "{path}");
        }
        assert!(export_path_allowed(Path::new("src/lib.rs")));
        assert!(export_path_allowed(Path::new(".github/workflows/ci.yml")));
        let entry = |path: &str| ManifestEntry {
            path: path.into(),
            bytes: 1,
            executable: false,
            sha256: "a".repeat(64),
        };
        assert!(ExportManifest::new(vec![entry("Source/a.rs"), entry("source/b.rs")]).is_err());
        let f = Fixture::create(".env");
        f.approve_task();
        assert!(f
            .store()
            .review_container_plan("project", "developer", 2, &image())
            .is_err());
    }
    #[test]
    fn confirmation_refuses_stale_board_dirty_workspace_wrong_profile_and_expiry() {
        let f = Fixture::create("fixture.txt");
        f.approve_task();
        let first = f.review_plan();
        fs::write(f.worker.join("unexpected"), "untracked").unwrap();
        assert!(f.store().confirm_container_plan(first).is_err());
        fs::remove_file(f.worker.join("unexpected")).unwrap();
        let review = f.review_plan();
        let other = f.profile.with_extension("other");
        fs::create_dir(&other).unwrap();
        assert!(ProjectStore::open(&other)
            .unwrap()
            .confirm_container_plan(review)
            .is_err());
        let mut expired = f.review_plan();
        expired.reviewed_at = Instant::now() - Duration::from_secs(301);
        assert!(f.store().confirm_container_plan(expired).is_err());
        let stale = f.review_plan();
        let store = f.store();
        store
            .apply_reviewed_task(
                store
                    .review_task_change("project", "developer", 2, TaskChange::Cancel)
                    .unwrap(),
            )
            .unwrap();
        assert!(store.confirm_container_plan(stale).is_err());
        assert!(store
            .review_container_plan("project", "developer", 2, &image())
            .is_err());
    }
}

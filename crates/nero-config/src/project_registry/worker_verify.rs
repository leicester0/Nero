//! Owner-local, read-only worktree readiness. This deliberately does not
//! authorize execution: linked Git worktrees share metadata and are NOT OS
//! sandboxes. No subprocess ever receives a user-selected executable.
use super::{
    container_plan::{export_path_allowed, ManifestEntry},
    unix::{directory_identity, open_dir},
    ProjectError, ProjectStore,
};
use serde::Serialize;
use sha1::Digest;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const MIN_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_OUTPUT: usize = 4 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct WorkerReadiness {
    pub project_id: String,
    pub directory: PathBuf,
    pub commit: String,
    pub detached_clean_linked_worktree: bool,
    pub available_bytes: u64,
    pub required_bytes: u64,
    pub storage_ready: bool,
    pub runtime: &'static str,
    pub runtime_isolation_verified: bool,
    pub execution_authorized: bool,
}

fn unavailable<T>(_: T) -> ProjectError {
    ProjectError::Unavailable
}
fn safe_file(path: &Path, cap: usize) -> Result<Vec<u8>, ProjectError> {
    let parent = path.parent().ok_or(ProjectError::Invalid)?;
    let parent = open_dir(parent)?;
    let mut f = File::from(
        rustix::fs::openat(
            &parent,
            path.file_name().ok_or(ProjectError::Invalid)?,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::NONBLOCK
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(unavailable)?,
    );
    let m = f.metadata().map_err(unavailable)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o022 != 0
        || m.len() > cap as u64
    {
        return Err(ProjectError::Invalid);
    }
    let mut value = Vec::new();
    (&mut f)
        .take(cap as u64 + 1)
        .read_to_end(&mut value)
        .map_err(unavailable)?;
    if value.len() > cap {
        return Err(ProjectError::Invalid);
    }
    Ok(value)
}
fn line(bytes: &[u8]) -> Result<&str, ProjectError> {
    let s = std::str::from_utf8(bytes)
        .map_err(unavailable)?
        .trim_end_matches('\n');
    if s.is_empty() || s.chars().any(char::is_control) {
        return Err(ProjectError::Invalid);
    }
    Ok(s)
}
fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, ProjectError> {
    // Fixed conventional OS-provided executable; never inspect model PATH.
    let git = "/usr/bin/git";
    if !Path::new(git).is_file() {
        return Err(ProjectError::Unavailable);
    }
    let mut child = Command::new(git)
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/nonexistent")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "core.ignoreStat=false",
            "-c",
            "core.filemode=true",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(unavailable)?;
    let output = child.stdout.take().ok_or(ProjectError::Unavailable)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = output
            .take(MAX_OUTPUT as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = rx
        .recv_timeout(Duration::from_secs(5).saturating_sub(start.elapsed()))
        .map_err(unavailable)?
        .map_err(unavailable)?;
    if status.is_none_or(|s| !s.success()) || bytes.len() > MAX_OUTPUT {
        return Err(ProjectError::Unavailable);
    }
    Ok(bytes)
}
fn storage_ready(available: u64) -> bool {
    available >= MIN_BYTES
}
fn exact_dir(path: &Path) -> Result<File, ProjectError> {
    let f = open_dir(path)?;
    let m = f.metadata().map_err(unavailable)?;
    if m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o022 != 0 {
        return Err(ProjectError::Invalid);
    }
    Ok(f)
}

const MAX_FILES: usize = 16_384;
const MAX_READ_BYTES: usize = 256 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
type Entries = BTreeMap<PathBuf, (bool, String)>;

fn valid_oid(oid: &str, len: usize) -> bool {
    oid.len() == len
        && oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn entries(raw: &[u8], index: bool, len: usize) -> Result<Entries, ProjectError> {
    let mut entries = BTreeMap::new();
    for item in raw.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let record = std::str::from_utf8(item).map_err(unavailable)?;
        let (meta, path) = record.split_once('\t').ok_or(ProjectError::Invalid)?;
        let parts: Vec<_> = meta.split(' ').collect();
        let (mode, oid) = match parts.as_slice() {
            ["H", mode, oid, "0"] if index => (*mode, *oid),
            [mode, "blob", oid] if !index => (*mode, *oid),
            _ => return Err(ProjectError::Invalid),
        };
        let executable = match mode {
            "100644" => false,
            "100755" => true,
            _ => return Err(ProjectError::Invalid),
        };
        let path = PathBuf::from(path);
        if path.as_os_str().len() > 4096 || path.as_os_str().is_empty() || !valid_oid(oid, len)
            || path.to_str().is_none_or(|p| p.chars().any(char::is_control))
            || path.components().any(|c| !matches!(c, std::path::Component::Normal(n) if !n.to_string_lossy().eq_ignore_ascii_case(".git")))
            || path.as_os_str() != path.components().collect::<PathBuf>().as_os_str()
            || entries.len() >= MAX_FILES
            || entries.insert(path, (executable, oid.into())).is_some() {
            return Err(ProjectError::Invalid);
        }
    }
    Ok(entries)
}
fn verify_files(
    root: &Path,
    tree: &Entries,
    oid_len: usize,
    collect_manifest: bool,
) -> Result<Vec<ManifestEntry>, ProjectError> {
    let mut manifest = Vec::new();
    if collect_manifest && tree.keys().any(|path| !export_path_allowed(path)) {
        return Err(ProjectError::Invalid);
    }
    let start = Instant::now();
    let mut allowed_dirs = BTreeSet::new();
    for path in tree.keys() {
        for parent in path.ancestors().skip(1) {
            if !parent.as_os_str().is_empty() {
                allowed_dirs.insert(parent.to_path_buf());
            }
        }
    }
    let mut pending = vec![PathBuf::new()];
    let mut seen = BTreeSet::new();
    let (mut total, mut count) = (0usize, 0usize);
    while let Some(dir) = pending.pop() {
        let actual_dir = if dir.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(&dir)
        };
        exact_dir(&actual_dir)?;
        for entry in std::fs::read_dir(actual_dir).map_err(unavailable)? {
            count += 1;
            if count > MAX_FILES * 2 || start.elapsed() > Duration::from_secs(15) {
                return Err(ProjectError::Unavailable);
            }
            let entry = entry.map_err(unavailable)?;
            let relative = dir.join(entry.file_name());
            if relative == Path::new(".git") {
                continue;
            }
            let kind = entry.file_type().map_err(unavailable)?;
            if kind.is_dir() && allowed_dirs.contains(&relative) {
                pending.push(relative);
                continue;
            }
            let (executable, oid) = tree.get(&relative).ok_or(ProjectError::Conflict)?;
            if !kind.is_file() || !seen.insert(relative.clone()) {
                return Err(ProjectError::Conflict);
            }
            let file = root.join(&relative);
            let bytes = safe_file(
                &file,
                MAX_FILE_BYTES.min(MAX_READ_BYTES.saturating_sub(total)),
            )?;
            total = total
                .checked_add(bytes.len())
                .ok_or(ProjectError::Unavailable)?;
            let meta = std::fs::symlink_metadata(&file).map_err(unavailable)?;
            if !meta.is_file() || (meta.mode() & 0o100 != 0) != *executable {
                return Err(ProjectError::Conflict);
            }
            let prefix = format!("blob {}\0", bytes.len());
            let actual = if oid_len == 40 {
                let mut hasher = sha1::Sha1::new();
                hasher.update(prefix.as_bytes());
                hasher.update(&bytes);
                format!("{:x}", hasher.finalize())
            } else {
                let mut hasher = sha2::Sha256::new();
                hasher.update(prefix.as_bytes());
                hasher.update(&bytes);
                format!("{:x}", hasher.finalize())
            };
            if &actual != oid {
                return Err(ProjectError::Conflict);
            }
            if collect_manifest {
                manifest.push(ManifestEntry {
                    path: relative,
                    bytes: bytes.len() as u64,
                    executable: *executable,
                    sha256: format!("{:x}", sha2::Sha256::digest(&bytes)),
                });
            }
        }
    }
    if seen.len() != tree.len() {
        return Err(ProjectError::Conflict);
    }
    manifest.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(manifest)
}

impl ProjectStore {
    /// The explicit project, directory, and full expected commit are a scoped
    /// proposal, not a reusable grant. Never invokes a shell or starts a worker.
    pub fn verify_worker(
        &self,
        id: &str,
        worker: &Path,
        commit: &str,
    ) -> Result<WorkerReadiness, ProjectError> {
        self.verify_worker_inner(id, worker, commit, false)
            .map(|(ready, _)| ready)
    }

    pub(super) fn verify_worker_manifest(
        &self,
        id: &str,
        worker: &Path,
        commit: &str,
    ) -> Result<(WorkerReadiness, Vec<ManifestEntry>), ProjectError> {
        self.verify_worker_inner(id, worker, commit, true)
    }

    fn verify_worker_inner(
        &self,
        id: &str,
        worker: &Path,
        commit: &str,
        collect_manifest: bool,
    ) -> Result<(WorkerReadiness, Vec<ManifestEntry>), ProjectError> {
        if !matches!(commit.len(), 40 | 64)
            || !commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(ProjectError::Invalid);
        }
        let (project, project_identity, worker_identity) = self.worker_project_scope(id, worker)?;
        let worker_fd = exact_dir(worker)?;
        // Only a linked worktree of this exact registered main repository.
        // Never follow a .git symlink or arbitrary Git administrative pointer.
        let common = project.join(".git");
        let common_fd = exact_dir(&common)?;
        exact_dir(&common.join("objects"))?;
        exact_dir(&common.join("refs"))?;
        let gitfile = safe_file(&worker.join(".git"), 4096)?;
        let pointer = PathBuf::from(
            line(&gitfile)?
                .strip_prefix("gitdir: ")
                .ok_or(ProjectError::Invalid)?,
        );
        let admin_root = common.join("worktrees");
        if pointer.parent() != Some(admin_root.as_path()) || pointer.file_name().is_none() {
            return Err(ProjectError::Invalid);
        }
        exact_dir(&pointer)?;
        if line(&safe_file(&pointer.join("commondir"), 4096)?)? != "../.."
            || Path::new(line(&safe_file(&pointer.join("gitdir"), 4096)?)?) != worker.join(".git")
            || line(&safe_file(&pointer.join("HEAD"), 256)?)? != commit
        {
            return Err(ProjectError::Conflict);
        }
        // No per-worktree overrides, nested config includes, external filters,
        // or partial-clone fetching. Reject unfamiliar dangerous extensions.
        safe_file(&common.join("config"), 256 * 1024)?;
        for file in [
            pointer.join("config.worktree"),
            common.join("config.worktree"),
            common.join("objects/info/alternates"),
            common.join("objects/info/http-alternates"),
        ] {
            match std::fs::symlink_metadata(file) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(ProjectError::Invalid),
            }
        }
        // Config parsing itself must not interpret includes. It is a fixed
        // read-only query, then suspicious settings are refused before status.
        let config_path = common.join("config");
        let config_path = config_path.to_str().ok_or(ProjectError::Invalid)?;
        let config = git(
            Path::new("/"),
            &[
                "config",
                "--file",
                config_path,
                "--no-includes",
                "--null",
                "--list",
            ],
        )?;
        for entry in config.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let key = std::str::from_utf8(entry.split(|b| *b == b'\n').next().unwrap_or_default())
                .map_err(unavailable)?
                .to_ascii_lowercase();
            if key.starts_with("include.")
                || key.starts_with("includeif.")
                || key.starts_with("filter.")
                || (key.starts_with("extensions.") && key != "extensions.objectformat")
                || key == "core.worktree"
                || key == "core.alternaterefscommand"
                || key == "core.sparsecheckout"
                || key == "core.sparsecheckoutcone"
                || key == "index.sparse"
                || key.ends_with(".promisor")
                || key.ends_with(".partialclonefilter")
            {
                return Err(ProjectError::Invalid);
            }
        }
        let top = git(worker, &["rev-parse", "--show-toplevel"])?;
        let resolved_common = git(
            worker,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let head = git(worker, &["rev-parse", "--verify", "HEAD"])?;
        if Path::new(line(&top)?) != worker
            || Path::new(line(&resolved_common)?) != common
            || line(&head)? != commit
        {
            return Err(ProjectError::Conflict);
        }
        // Do not run git status/diff: Git clean filters and other repository
        // config can execute external code. Compare exact index entries to
        // immutable tree metadata, then hash raw local bytes in Rust.
        let index = entries(
            &git(worker, &["ls-files", "-v", "--stage", "-z"])?,
            true,
            commit.len(),
        )?;
        let tree = entries(
            &git(worker, &["ls-tree", "-r", "--full-tree", "-z", commit])?,
            false,
            commit.len(),
        )?;
        if index != tree {
            return Err(ProjectError::Conflict);
        }
        let manifest = verify_files(worker, &tree, commit.len(), collect_manifest)?;
        // Validate identity and detached HEAD after the read-only queries.
        if self.worker_project_scope(id, worker)?
            != (project.clone(), project_identity, worker_identity)
            || directory_identity(&worker_fd)? != worker_identity
            || line(&safe_file(&pointer.join("HEAD"), 256)?)? != commit
        {
            return Err(ProjectError::Conflict);
        }
        let stat = rustix::fs::fstatvfs(&worker_fd).map_err(unavailable)?;
        let common_stat = rustix::fs::fstatvfs(&common_fd).map_err(unavailable)?;
        let available_bytes = stat
            .f_bavail
            .saturating_mul(stat.f_frsize)
            .min(common_stat.f_bavail.saturating_mul(common_stat.f_frsize));
        Ok((
            WorkerReadiness {
                project_id: id.into(),
                directory: worker.into(),
                commit: commit.into(),
                detached_clean_linked_worktree: true,
                available_bytes,
                required_bytes: MIN_BYTES,
                storage_ready: storage_ready(available_bytes),
                runtime: "local worktree only; no container or remote runtime attested",
                runtime_isolation_verified: false,
                execution_authorized: false,
            },
            manifest,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    struct Fixture {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        project: PathBuf,
        worker: PathBuf,
        commit: String,
    }
    fn run(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("/usr/bin/git")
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
        assert!(out.status.success(), "fixture git failed: {:?}", args);
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let home = root.join("host/profiles/owner");
            let project = root.join("project");
            let worker = root.join("worker");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir(&project).unwrap();
            run(&project, &["init", "-q"]);
            fs::write(project.join("a.txt"), "fixture").unwrap();
            fs::write(project.join(".gitignore"), "*.ignored\n").unwrap();
            run(&project, &["add", "."]);
            run(&project, &["commit", "-qm", "fixture"]);
            let commit = run(&project, &["rev-parse", "HEAD"]);
            run(
                &project,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    worker.to_str().unwrap(),
                    &commit,
                ],
            );
            let store = ProjectStore::open(&home).unwrap();
            store
                .register_reviewed(store.review("project", "Fixture", &project).unwrap())
                .unwrap();
            Self {
                _tmp: tmp,
                home,
                project,
                worker,
                commit,
            }
        }
        fn verify(&self) -> Result<WorkerReadiness, ProjectError> {
            ProjectStore::open(&self.home)?.verify_worker("project", &self.worker, &self.commit)
        }
    }
    #[test]
    fn verified_detached_linked_worktree_never_authorizes_runtime() {
        let f = Fixture::new();
        let index = f.project.join(".git/worktrees/worker/index");
        let before = fs::read(&index).unwrap();
        let report = f.verify().unwrap();
        assert!(report.detached_clean_linked_worktree);
        assert_eq!(report.storage_ready, report.available_bytes >= MIN_BYTES);
        assert!(!report.runtime_isolation_verified && !report.execution_authorized);
        assert_eq!(fs::read(index).unwrap(), before);
        assert!(!storage_ready(MIN_BYTES - 1));
        assert!(storage_ready(MIN_BYTES));
    }
    #[test]
    fn refuse_dirty_untracked_ignored_wrong_commit_or_alias() {
        let f = Fixture::new();
        fs::write(f.worker.join("a.txt"), "modified").unwrap();
        assert!(f.verify().is_err());
        fs::write(f.worker.join("a.txt"), "fixture").unwrap();
        for name in ["untracked", "hidden.ignored"] {
            fs::write(f.worker.join(name), "fixture").unwrap();
            assert!(f.verify().is_err());
            fs::remove_file(f.worker.join(name)).unwrap();
        }
        let store = ProjectStore::open(&f.home).unwrap();
        assert!(store
            .verify_worker("project", &f.worker, &"0".repeat(40))
            .is_err());
        assert!(store.verify_worker("project", &f.worker, "HEAD").is_err());
        assert!(store
            .verify_worker("project", &f.project, &f.commit)
            .is_err());
        let alias = f.worker.with_extension("alias");
        symlink(&f.worker, &alias).unwrap();
        assert!(store.verify_worker("project", &alias, &f.commit).is_err());
        assert!(f.verify().is_ok());
    }
    #[test]
    fn refuse_foreign_or_replaced_registry_and_unsafe_git_config() {
        let f = Fixture::new();
        // No attacker config command actually executes.
        run(&f.project, &["config", "filter.bad.clean", "exit 77"]);
        assert!(f.verify().is_err());
        run(&f.project, &["config", "--unset", "filter.bad.clean"]);
        run(&f.worker, &["update-index", "--assume-unchanged", "a.txt"]);
        assert!(f.verify().is_err());
        run(
            &f.worker,
            &["update-index", "--no-assume-unchanged", "a.txt"],
        );
        assert!(f.verify().is_ok());
        let store = ProjectStore::open(&f.home).unwrap();
        assert!(store
            .verify_worker("missing", &f.worker, &f.commit)
            .is_err());
        let older = f.project.with_extension("old");
        fs::rename(&f.project, &older).unwrap();
        fs::create_dir(&f.project).unwrap();
        assert!(f.verify().is_err());
    }
}

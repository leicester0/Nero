//! Explicit owner-reviewed project folder registry. Registration records a
//! directory identity, not a filesystem capability or worker authorization.
//! Only the selected profile is accessible. Inventory is metadata-only; an
//! independent explicit one-use text review may read one bounded regular file.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[cfg(unix)]
mod worker_verify;
#[cfg(unix)]
pub use worker_verify::WorkerReadiness;
#[cfg(unix)]
mod container_plan;
#[cfg(unix)]
pub use container_plan::{ContainerExecutionPlan, ContainerPlanReview, SourceExportReview, SourceExportPreview, SourceStageReceipt, WorkerProposalSubject, EngineSelection, KnownEnginePlatform, LocalEngineTransport, EnginePreflightEvidence, EnginePreflightError};
#[cfg(unix)]
mod task_board;
#[cfg(unix)]
pub use task_board::{SoftwareDeliveryProjection, SoftwareDeliverySelection, WorkflowSlot, WorkflowSlotState, CandidateEvidenceReport, CandidateRoleEvidence, CandidateHandoff, TaskChange, TaskPlan, TaskProposal, TaskRole, TaskState, TaskSummary};

mod context;
pub use context::{ProjectContextSnapshot, MAX_PROJECT_CONTEXT_BYTES};

/// Reuse the existing bounded reviewed-text artifact credential screen for
/// other local owner-reviewed context. Not a general secret classifier.
#[cfg(unix)]
pub(crate) fn screen_reviewed_text(bytes:&[u8])->Result<(),ProjectError>{
    container_plan::screen_text(bytes)
}
/// High-confidence credential/control screen for literal owner-reviewed
/// conversation replay. Not a general secret detector; review is mandatory.
pub fn safe_reviewed_conversation_text(text:&str)->bool{
    #[cfg(unix)]
    {screen_reviewed_text(text.as_bytes()).is_ok()
        &&crate::curated_memory::safe_prompt_entry(text)
        &&!text.chars().any(|c|matches!(c,'\u{00ad}'|'\u{061c}'|'\u{2028}'|'\u{2029}'))}
    #[cfg(not(unix))]
    {let _=text;false}
}
const FILE: &str = "projects.registry.json";
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_PROJECTS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectError {
    Invalid,
    Unavailable,
    Conflict,
    NotFound,
}
impl std::fmt::Display for ProjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "Invalid project request",
            Self::Unavailable => "Project registry unavailable",
            Self::Conflict => "Project identity or registration conflict",
            Self::NotFound => "Project not found",
        })
    }
}
impl std::error::Error for ProjectError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    device: u64,
    inode: u64,
    owner: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
    name: String,
    path: PathBuf,
    identity: Identity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    version: u32,
    profile: Identity,
    profile_path: PathBuf,
    projects: Vec<Record>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ProjectStatus {
    Ready,
    MissingOrChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub status: ProjectStatus,
}

/// A short-lived opaque proposal exposed only to trusted host-side callers.
/// It is not serializable and cannot be reconstructed by a worker or model.
pub struct RegistrationReview {
    profile: Identity,
    profile_path: PathBuf,
    reviewed_at: std::time::Instant,
    record: Record,
}
impl RegistrationReview {
    pub fn id(&self) -> &str {
        &self.record.id
    }
    pub fn name(&self) -> &str {
        &self.record.name
    }
    pub fn path(&self) -> &Path {
        &self.record.path
    }
}

/// Owner-visible metadata only; never a file path, contents, handle or capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum ProjectEntryKind {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectEntry {
    pub name: String,
    pub kind: ProjectEntryKind,
}

// The proposal and result intentionally cannot be serialized or cloned.
pub struct ProjectInventoryReview {
    profile: Identity,
    profile_path: PathBuf,
    project: Record,
    reviewed_at: std::time::Instant,
}
impl ProjectInventoryReview {
    pub fn project_id(&self) -> &str {
        &self.project.id
    }
    pub fn path(&self) -> &Path {
        &self.project.path
    }
}
#[derive(Debug, PartialEq, Eq)]
struct EntryIdentity {
    device: u64,
    inode: u64,
    owner: u32,
    mode: u32,
    links: u64,
}
#[derive(Debug, PartialEq, Eq)]
struct DirectoryStamp {
    identity: Identity,
    modified: (i64, i64),
    changed: (i64, i64),
}
pub struct ProjectInventory {
    profile: Identity,
    profile_path: PathBuf,
    project: Record,
    captured_at: std::time::Instant,
    stamp: DirectoryStamp,
    entries: Vec<ProjectEntry>,
    identities: Vec<EntryIdentity>,
}

/// Separate, opaque one-use owner proposal to read one immediate text file.
pub struct ProjectTextReview {
    inventory: ProjectInventory,
    name: String,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    reviewed_at: std::time::Instant,
}
impl ProjectTextReview {
    pub fn project_id(&self) -> &str { &self.inventory.project.id }
    pub fn folder(&self) -> &Path { &self.inventory.project.path }
    pub fn name(&self) -> &str { &self.name }
    pub fn bytes(&self) -> u64 { self.length }
}
/// In-memory one-shot local read result. Never serialize or log; rendering
/// requires the caller's exact selected session and ongoing metadata check.
pub struct ReviewedProjectText {
    review: ProjectTextReview,
    text: String,
}
impl ReviewedProjectText {
    pub fn name(&self)->&str{self.review.name()}
    pub fn text(&self)->&str{&self.text}
}
pub const MAX_PROJECT_TEXT_BYTES: u64 = 32 * 1024;
#[cfg(unix)]
pub use unix::selected_files::{ProjectFileSelectionReview,ProjectFileSelection,SelectedProjectFileReview,ReviewedSelectedProjectText,SelectedProjectFileMetadata,MAX_SELECTED_PROJECT_FILE_BYTES,MAX_SELECTED_PROJECT_FILES_BYTES};
#[cfg(not(unix))]
mod selected_files_unsupported;
#[cfg(not(unix))]
pub use selected_files_unsupported::{ProjectFileSelectionReview,ProjectFileSelection,SelectedProjectFileReview,ReviewedSelectedProjectText,SelectedProjectFileMetadata,MAX_SELECTED_PROJECT_FILE_BYTES,MAX_SELECTED_PROJECT_FILES_BYTES};

/// Metadata names are intentionally conservative: hidden, control, bidi/format
/// and separator-containing names cannot enter a UI or model context.
fn safe_inventory_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && name.trim() == name
        && !name.chars().any(|c| {
            c.is_control()
                || c == '/'
                || c == '\\'
                || matches!(c, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
}

/// Bind a registry instance to the explicitly selected profile. No profile
/// override can be supplied by subsequent reads or registration operations.
pub struct ProjectStore {
    home: PathBuf,
    profile: Identity,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
}
fn valid_path(path: &Path) -> bool {
    path.is_absolute()
        && path.parent().is_some()
        && path
            .to_str()
            .is_some_and(|s| !s.chars().any(char::is_control))
        && path.components().all(|c| {
            matches!(
                c,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
        && path.as_os_str() == path.components().collect::<PathBuf>().as_os_str()
}
fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

#[cfg(unix)]
mod unix {
    use super::*;
    use rustix::fd::OwnedFd;
    use rustix::fs::{self, Mode, OFlags};
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn io<T>(value: rustix::io::Result<T>) -> Result<T, ProjectError> {
        value.map_err(|_| ProjectError::Unavailable)
    }
    fn identity(meta: &std::fs::Metadata) -> Identity {
        Identity {
            device: meta.dev(),
            inode: meta.ino(),
            owner: meta.uid(),
        }
    }
    // Walk every component via openat; never traverse a symlink.
    pub(super) fn open_dir(path: &Path) -> Result<File, ProjectError> {
        if !valid_path(path) {
            return Err(ProjectError::Invalid);
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut dir: OwnedFd = io(fs::open("/", flags, Mode::empty()))?;
        for comp in path.components() {
            if let Component::Normal(name) = comp {
                dir = io(fs::openat(&dir, name, flags, Mode::empty()))?;
            }
        }
        Ok(File::from(dir))
    }
    pub(super) fn directory_identity(dir: &File) -> Result<Identity, ProjectError> {
        dir.metadata()
            .map(|m| identity(&m))
            .map_err(|_| ProjectError::Unavailable)
    }
    pub(super) fn open_regular(
        dir: &File,
        filename: &str,
        flags: OFlags,
        owner: u32,
    ) -> Result<Option<File>, ProjectError> {
        let fd = match fs::openat(
            dir,
            filename,
            flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(_) => return Err(ProjectError::Unavailable),
        };
        let file = File::from(fd);
        let meta = file.metadata().map_err(|_| ProjectError::Unavailable)?;
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() != owner || meta.mode() & 0o077 != 0 {
            return Err(ProjectError::Unavailable);
        }
        Ok(Some(file))
    }
    fn host_root(home: &Path) -> &Path {
        home.parent()
            .filter(|p| p.file_name().is_some_and(|n| n == "profiles"))
            .and_then(Path::parent)
            .unwrap_or(home)
    }
    impl ProjectStore {
        pub fn open(home: &Path) -> Result<Self, ProjectError> {
            let dir = open_dir(home)?;
            let meta = dir.metadata().map_err(|_| ProjectError::Unavailable)?;
            // Profile directory must not permit group/other modification.
            if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
                return Err(ProjectError::Unavailable);
            }
            Ok(Self {
                home: home.to_path_buf(),
                profile: identity(&meta),
            })
        }
        pub(super) fn directory(&self) -> Result<File, ProjectError> {
            let dir = open_dir(&self.home)?;
            let meta = dir.metadata().map_err(|_| ProjectError::Unavailable)?;
            if identity(&meta) != self.profile || meta.mode() & 0o022 != 0 {
                return Err(ProjectError::Conflict);
            }
            Ok(dir)
        }
        fn validate_project(&self, path: &Path) -> Result<Identity, ProjectError> {
            // Protect both selected profile and sibling profiles in host layout.
            if overlaps(path, host_root(&self.home)) {
                return Err(ProjectError::Invalid);
            }
            let dir = open_dir(path)?;
            let meta = dir.metadata().map_err(|_| ProjectError::Unavailable)?;
            if meta.uid() != self.profile.owner || meta.mode() & 0o022 != 0 {
                return Err(ProjectError::Invalid);
            }
            Ok(identity(&meta))
        }
        fn read(&self, dir: &File) -> Result<Registry, ProjectError> {
            let Some(file) = open_regular(dir, FILE, OFlags::RDONLY, self.profile.owner)? else {
                return Ok(Registry {
                    version: 1,
                    profile: self.profile,
                    profile_path: self.home.clone(),
                    projects: Vec::new(),
                });
            };
            let mut bytes = Vec::new();
            file.take(MAX_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| ProjectError::Unavailable)?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err(ProjectError::Unavailable);
            }
            let data: Registry =
                serde_json::from_slice(&bytes).map_err(|_| ProjectError::Unavailable)?;
            if data.version != 1
                || data.profile != self.profile
                || data.profile_path != self.home
                || data.projects.len() > MAX_PROJECTS
            {
                return Err(ProjectError::Unavailable);
            }
            for (i, p) in data.projects.iter().enumerate() {
                if !valid_id(&p.id)
                    || !valid_name(&p.name)
                    || !valid_path(&p.path)
                    || overlaps(&p.path, host_root(&self.home))
                    || p.identity.owner != self.profile.owner
                    || data.projects[..i].iter().any(|q| conflict(p, q))
                {
                    return Err(ProjectError::Unavailable);
                }
            }
            Ok(data)
        }
        pub fn review(
            &self,
            id: &str,
            name: &str,
            path: &Path,
        ) -> Result<RegistrationReview, ProjectError> {
            self.directory()?;
            if !valid_id(id) || !valid_name(name) {
                return Err(ProjectError::Invalid);
            }
            let identity = self.validate_project(path)?;
            let path = path.components().collect::<PathBuf>();
            let record = Record {
                id: id.to_owned(),
                name: name.to_owned(),
                path,
                identity,
            };
            if self
                .read(&self.directory()?)?
                .projects
                .iter()
                .any(|p| conflict(p, &record))
            {
                return Err(ProjectError::Conflict);
            }
            Ok(RegistrationReview {
                profile: self.profile,
                profile_path: self.home.clone(),
                reviewed_at: std::time::Instant::now(),
                record,
            })
        }
        /// Consume the proposal only AFTER a trusted human approval. This
        /// method belongs to the owner boundary, never the model tool registry.
        pub fn register_reviewed(
            &self,
            proposal: RegistrationReview,
        ) -> Result<ProjectSummary, ProjectError> {
            if proposal.profile != self.profile
                || proposal.profile_path != self.home
                || proposal.reviewed_at.elapsed() > std::time::Duration::from_secs(300)
            {
                return Err(ProjectError::Conflict);
            }
            let dir = self.directory()?;
            let lock = open_regular(
                &dir,
                "projects.registry.lock",
                OFlags::RDWR | OFlags::CREATE,
                self.profile.owner,
            )?
            .ok_or(ProjectError::Unavailable)?;
            let _guard = crate::profile_lock::ProfileLock::acquire(lock).map_err(|_| ProjectError::Unavailable)?;
            if proposal.reviewed_at.elapsed() > std::time::Duration::from_secs(300) { return Err(ProjectError::Conflict); }
            let record = proposal.record;
            if self.validate_project(&record.path)? != record.identity
                || directory_identity(&self.directory()?)? != self.profile
            {
                return Err(ProjectError::Conflict);
            }
            let mut data = self.read(&dir)?;
            if data.projects.len() >= MAX_PROJECTS
                || data.projects.iter().any(|p| conflict(p, &record))
            {
                return Err(ProjectError::Conflict);
            }
            let summary = self.summary(&record);
            if summary.status != ProjectStatus::Ready {
                return Err(ProjectError::Conflict);
            }
            data.projects.push(record.clone());
            data.projects.sort_by(|a, b| a.id.cmp(&b.id));
            let bytes = serde_json::to_vec_pretty(&data).map_err(|_| ProjectError::Unavailable)?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err(ProjectError::Unavailable);
            }
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let temp = format!(
                ".projects.registry.{}.{}.tmp",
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
                    .map_err(|_| ProjectError::Unavailable)?;
                self.directory()?;
                if self.validate_project(&record.path)? != record.identity {
                    return Err(ProjectError::Conflict);
                }
                io(fs::renameat(&dir, &temp, &dir, FILE))?;
                dir.sync_all().map_err(|_| ProjectError::Unavailable)
            })();
            if result.is_err() {
                let _ = fs::unlinkat(&dir, &temp, fs::AtFlags::empty());
            }
            result?;
            Ok(summary)
        }
        pub(super) fn task_project_scope(&self, id: &str) -> Result<(PathBuf, Identity), ProjectError> {
            if !valid_id(id) { return Err(ProjectError::Invalid); }
            let data = self.read(&self.directory()?)?;
            let record = data.projects.iter().find(|p| p.id == id).ok_or(ProjectError::NotFound)?;
            if self.validate_project(&record.path)? != record.identity { return Err(ProjectError::Conflict); }
            Ok((record.path.clone(), record.identity))
        }
        /// Private metadata proof of one exact registered project. Reads
        /// only the bounded owner registry; never enumerates the project,
        /// opens instruction/content files, or grants a worker capability.
        /// Store the digest only in trusted private metadata and compare afresh
        /// after restart. It is not an authorization token or public value.
        pub fn selected_project_metadata_fingerprint(&self,id:&str)->Result<[u8;32],ProjectError>{
            use sha2::{Digest,Sha256};
            if !valid_id(id){return Err(ProjectError::Invalid);}
            let stat=|meta:&std::fs::Metadata|{
                (meta.dev(),meta.ino(),meta.uid(),meta.mode(),meta.nlink(),meta.len(),
                    (meta.mtime(),meta.mtime_nsec()),(meta.ctime(),meta.ctime_nsec()))
            };
            let private_profile=||->Result<File,ProjectError>{
                let dir=self.directory()?;
                let meta=dir.metadata().map_err(|_|ProjectError::Unavailable)?;
                // Persistent selected metadata is strictly owner-private,
                // even if the broader registry permits read-only group access.
                if meta.uid()!=rustix::process::geteuid().as_raw()
                    ||meta.mode()&0o7077!=0||meta.mode()&0o700!=0o700{
                    return Err(ProjectError::Unavailable);
                }
                Ok(dir)
            };
            let sample=||->Result<_,ProjectError>{
                let dir=private_profile()?;
                let mut file=open_regular(&dir,FILE,OFlags::RDONLY,self.profile.owner)?.ok_or(ProjectError::NotFound)?;
                let before=stat(&file.metadata().map_err(|_|ProjectError::Unavailable)?);
                let mut raw=Vec::new();
                (&mut file).take(MAX_BYTES+1).read_to_end(&mut raw).map_err(|_|ProjectError::Unavailable)?;
                if raw.len() as u64>MAX_BYTES{return Err(ProjectError::Unavailable);}
                let parsed:Registry=serde_json::from_slice(&raw).map_err(|_|ProjectError::Unavailable)?;
                // Reuse strict existing private registry validation rather
                // than accepting a caller-supplied or unvalidated record.
                if self.read(&dir)?!=parsed{return Err(ProjectError::Conflict);}
                let record=parsed.projects.iter().find(|p|p.id==id).ok_or(ProjectError::NotFound)?;
                if !super::safe_reviewed_conversation_text(id)||self.validate_project(&record.path)?!=record.identity{
                    return Err(ProjectError::Conflict);
                }
                if stat(&file.metadata().map_err(|_|ProjectError::Unavailable)?)!=before{
                    return Err(ProjectError::Conflict);
                }
                let latest=open_regular(&private_profile()?,FILE,OFlags::RDONLY,self.profile.owner)?.ok_or(ProjectError::Conflict)?;
                if stat(&latest.metadata().map_err(|_|ProjectError::Unavailable)?)!=before
                    ||self.validate_project(&record.path)?!=record.identity{return Err(ProjectError::Conflict);}
                // Root mtime/ctime are not a project identity: ordinary file
                // edits must not revoke a remembered project selection.
                let encoded=serde_json::to_vec(&(&self.home,self.profile,id,record,before,Sha256::digest(raw).as_slice()))
                    .map_err(|_|ProjectError::Unavailable)?;
                let mut hash=Sha256::new();
                hash.update(b"nero-selected-project-metadata-v1\0");
                hash.update(encoded);
                Ok(<[u8;32]>::from(hash.finalize()))
            };
            let proof=sample()?;
            if sample()?!=proof{return Err(ProjectError::Conflict);}
            Ok(proof)
        }
        pub(super) fn worker_project_scope(
            &self, id: &str, worker: &Path,
        ) -> Result<(PathBuf, Identity, Identity), ProjectError> {
            if !valid_id(id) || !valid_path(worker) || overlaps(worker, host_root(&self.home)) {
                return Err(ProjectError::Invalid);
            }
            let data = self.read(&self.directory()?)?;
            let record = data.projects.iter().find(|p| p.id == id).ok_or(ProjectError::NotFound)?;
            if self.validate_project(&record.path)? != record.identity {
                return Err(ProjectError::Conflict);
            }
            let worker_identity = self.validate_project(worker)?;
            if data.projects.iter().any(|p| overlaps(&p.path, worker) || p.identity == worker_identity) {
                return Err(ProjectError::Conflict);
            }
            Ok((record.path.clone(), record.identity, worker_identity))
        }

        fn summary(&self, record: &Record) -> ProjectSummary {
            let status = if self.validate_project(&record.path).ok() == Some(record.identity) {
                ProjectStatus::Ready
            } else {
                ProjectStatus::MissingOrChanged
            };
            ProjectSummary {
                id: record.id.clone(),
                name: record.name.clone(),
                path: record.path.clone(),
                status,
            }
        }
        pub fn list(&self) -> Result<Vec<ProjectSummary>, ProjectError> {
            Ok(self
                .read(&self.directory()?)?
                .projects
                .iter()
                .map(|p| self.summary(p))
                .collect())
        }
        pub fn status(&self, id: &str) -> Result<ProjectSummary, ProjectError> {
            if !valid_id(id) {
                return Err(ProjectError::Invalid);
            }
            self.read(&self.directory()?)?
                .projects
                .iter()
                .find(|p| p.id == id)
                .map(|p| self.summary(p))
                .ok_or(ProjectError::NotFound)
        }
    }
    // Separate child module keeps registry persistence and worker verification unchanged.
    mod inventory;
    pub(super) mod selected_files;
    fn conflict(a: &Record, b: &Record) -> bool {
        a.id == b.id
            || overlaps(&a.path, &b.path)
            || (a.identity.device == b.identity.device && a.identity.inode == b.identity.inode)
    }
}

#[cfg(not(unix))]
impl ProjectStore {
    pub fn open(_: &Path) -> Result<Self, ProjectError> {
        Err(ProjectError::Unavailable)
    }
    pub fn review(&self, _: &str, _: &str, _: &Path) -> Result<RegistrationReview, ProjectError> {
        Err(ProjectError::Unavailable)
    }
    pub fn register_reviewed(&self, _: RegistrationReview) -> Result<ProjectSummary, ProjectError> {
        Err(ProjectError::Unavailable)
    }
    pub fn list(&self) -> Result<Vec<ProjectSummary>, ProjectError> {
        Err(ProjectError::Unavailable)
    }
    pub fn selected_project_metadata_fingerprint(&self,_:&str)->Result<[u8;32],ProjectError>{Err(ProjectError::Unavailable)}
    pub fn status(&self, _: &str) -> Result<ProjectSummary, ProjectError> {
        Err(ProjectError::Unavailable)
    }
    pub fn review_inventory(&self, _: &str) -> Result<ProjectInventoryReview, ProjectError> {
        Err(ProjectError::Unavailable)
    }
    pub fn inventory_review_current(&self,_:&ProjectInventoryReview)->bool{false}
    pub fn artifact_exact_current(&self,_:&ReviewedProjectText)->bool{false}
    pub fn inventory_reviewed(
        &self,
        _: ProjectInventoryReview,
    ) -> Result<ProjectInventory, ProjectError> {
        Err(ProjectError::Unavailable)
    }
    pub fn inventory_entries<'a>(
        &self,
        _: &'a ProjectInventory,
    ) -> Result<&'a [ProjectEntry], ProjectError> {
        Err(ProjectError::Unavailable)
    }
    pub fn review_text(&self, _: ProjectInventory, _: &str) -> Result<ProjectTextReview, ProjectError> {
        Err(ProjectError::Unavailable)
    }
    pub fn read_reviewed_artifact(&self, _: ProjectTextReview) -> Result<ReviewedProjectText,ProjectError>{Err(ProjectError::Unavailable)}
    pub fn artifact_current(&self, _: &ReviewedProjectText)->bool{false}
    pub fn read_reviewed_text(&self, _: ProjectTextReview) -> Result<String, ProjectError> {
        Err(ProjectError::Unavailable)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    struct Fixture {
        _temp: tempfile::TempDir,
        home: PathBuf,
        sibling: PathBuf,
        folder: PathBuf,
        other: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let home = base.join("host/profiles/owner");
            let sibling = base.join("host/profiles/other");
            let folder = base.join("project-k");
            let other = base.join("project-l");
            for p in [&home, &sibling, &folder, &other] {
                fs::create_dir_all(p).unwrap();
                fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
            }
            Self {
                _temp: temp,
                home,
                sibling,
                folder,
                other,
            }
        }
        fn store(&self) -> ProjectStore {
            ProjectStore::open(&self.home).unwrap()
        }
    }
    #[test]
    fn selected_project_metadata_proof_reopens_without_project_content_and_rejects_replacement(){
        let f=Fixture::new();
        let store=f.store();
        store.register_reviewed(store.review("project-k","Project K",&f.folder).unwrap()).unwrap();
        // A project context path that would be refused by actual content
        // review. The metadata proof never examines it.
        fs::write(f.other.join("decoy"),b"foreign content").unwrap();
        symlink(f.other.join("decoy"),f.folder.join("AGENTS.md")).unwrap();
        let proof=store.selected_project_metadata_fingerprint("project-k").unwrap();
        assert!(store.project_context("project-k").is_err());
        fs::write(f.folder.join("new.txt"),b"ordinary content edit").unwrap();
        assert_eq!(f.store().selected_project_metadata_fingerprint("project-k").unwrap(),proof);
        for mode in [0o750,0o705,0o755]{
            fs::set_permissions(&f.home,fs::Permissions::from_mode(mode)).unwrap();
            // Both the earlier trusted store and a new store revalidate
            // profile privacy; owner-only registry alone is insufficient.
            assert!(store.selected_project_metadata_fingerprint("project-k").is_err());
            assert!(f.store().selected_project_metadata_fingerprint("project-k").is_err());
        }
        fs::set_permissions(&f.home,fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(f.store().selected_project_metadata_fingerprint("project-k").unwrap(),proof);
        assert!(ProjectStore::open(&f.sibling).unwrap().selected_project_metadata_fingerprint("project-k").is_err());
        fs::copy(f.home.join(FILE),f.sibling.join(FILE)).unwrap();
        assert!(ProjectStore::open(&f.sibling).unwrap().selected_project_metadata_fingerprint("project-k").is_err());
        let same=f.home.join("same-registry");
        fs::copy(f.home.join(FILE),&same).unwrap();
        fs::rename(&same,f.home.join(FILE)).unwrap();
        assert_ne!(f.store().selected_project_metadata_fingerprint("project-k").unwrap(),proof);
        // Replacement at exactly the registered path is not that project.
        fs::rename(&f.folder,f.other.join("prior-root")).unwrap();
        fs::create_dir(&f.folder).unwrap();
        fs::set_permissions(&f.folder,fs::Permissions::from_mode(0o700)).unwrap();
        assert!(f.store().selected_project_metadata_fingerprint("project-k").is_err());
    }

    #[test]
    fn project_registry_review_and_reopen() {
        let f = Fixture::new();
        let store = f.store();
        assert!(store.list().unwrap().is_empty());
        assert!(!f.home.join(FILE).exists());
        assert!(!f.home.join("projects.registry.lock").exists());
        fs::write(f.folder.join("private.txt"), b"fixture contents never read").unwrap();
        let review = store.review("project-k", "Project K", &f.folder).unwrap();
        assert_eq!(review.path(), f.folder);
        assert!(!f.home.join(FILE).exists());
        let summary = store.register_reviewed(review).unwrap();
        assert_eq!(summary.status, ProjectStatus::Ready);
        let bytes = fs::read(f.home.join(FILE)).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("fixture contents never read"));
        assert_eq!(f.store().status("project-k").unwrap(), summary);
        assert_eq!(f.store().list().unwrap(), vec![summary]);
        assert_eq!(fs::read(f.home.join(FILE)).unwrap(), bytes);
        assert_eq!(
            fs::metadata(f.home.join(FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    #[test]
    fn project_registry_rejects_aliases_foreign_and_overlap() {
        let f = Fixture::new();
        let store = f.store();
        let sub = f.folder.join("nested");
        fs::create_dir(&sub).unwrap();
        let alias = f.other.join("alias");
        symlink(&f.folder, &alias).unwrap();
        for p in [
            &alias,
            &f.home,
            &f.sibling,
            f.home.parent().unwrap(),
            f.home.parent().unwrap().parent().unwrap(),
        ] {
            assert!(store.review("project-k", "Project K", p).is_err());
        }
        assert!(store.review("bad/id", "Project K", &f.folder).is_err());
        assert!(store.review("good", "bad\nname", &f.folder).is_err());
        assert!(store.review("good", "Good", Path::new("/")).is_err());
        assert!(store
            .review("good", "Good", &f.folder.join("..").join("project-k"))
            .is_err());
        store
            .register_reviewed(store.review("project-k", "Project K", &f.folder).unwrap())
            .unwrap();
        assert!(store.review("project-k", "Different", &f.other).is_err());
        assert!(store.review("other", "Same folder", &f.folder).is_err());
        assert!(store.review("nested", "Nested", &sub).is_err());
    }
    #[test]
    fn project_registry_refuses_stale_review_and_replacement() {
        let f = Fixture::new();
        let store = f.store();
        let old = f.folder.with_extension("old");
        let review = store.review("project-k", "Project K", &f.folder).unwrap();
        fs::rename(&f.folder, &old).unwrap();
        fs::create_dir(&f.folder).unwrap();
        assert_eq!(
            store.register_reviewed(review).unwrap_err(),
            ProjectError::Conflict
        );
        assert!(!f.home.join(FILE).exists());
        store
            .register_reviewed(store.review("project-k", "Project K", &f.folder).unwrap())
            .unwrap();
        fs::remove_dir(&f.folder).unwrap();
        symlink(&old, &f.folder).unwrap();
        assert_eq!(
            store.status("project-k").unwrap().status,
            ProjectStatus::MissingOrChanged
        );
    }
    #[test]
    fn project_registry_profiles_and_concurrent_proposals() {
        let f = Fixture::new();
        let owner = f.store();
        let other = ProjectStore::open(&f.sibling).unwrap();
        let review = owner.review("project-k", "Project K", &f.folder).unwrap();
        assert_eq!(
            other.register_reviewed(review).unwrap_err(),
            ProjectError::Conflict
        );
        let a = owner.review("project-k", "One", &f.folder).unwrap();
        let b = owner.review("project-k", "Two", &f.other).unwrap();
        owner.register_reviewed(a).unwrap();
        assert_eq!(
            owner.register_reviewed(b).unwrap_err(),
            ProjectError::Conflict
        );
        assert!(other.list().unwrap().is_empty());
        assert_eq!(
            other.status("project-k").unwrap_err(),
            ProjectError::NotFound
        );
        fs::copy(f.home.join(FILE), f.sibling.join(FILE)).unwrap();
        assert_eq!(other.list().unwrap_err(), ProjectError::Unavailable);
    }
    #[test]
    fn project_registry_lock_contention_does_not_lose_data() {
        use rustix::fs::{self as rfs, FlockOperation, Mode, OFlags};
        let f = Fixture::new();
        let store = f.store();
        store
            .register_reviewed(store.review("project-k", "Project K", &f.folder).unwrap())
            .unwrap();
        let baseline = fs::read(f.home.join(FILE)).unwrap();
        let lock = rfs::open(
            f.home.join("projects.registry.lock"),
            OFlags::RDWR,
            Mode::empty(),
        )
        .unwrap();
        rfs::flock(&lock, FlockOperation::LockExclusive).unwrap();
        let review = store.review("project-l", "Project L", &f.other).unwrap();
        assert!(store.register_reviewed(review).is_err());
        assert_eq!(fs::read(f.home.join(FILE)).unwrap(), baseline);
        rfs::flock(&lock, FlockOperation::Unlock).unwrap();
        drop(lock);
        let mut review = store.review("project-l", "Project L", &f.other).unwrap();
        review.reviewed_at = std::time::Instant::now() - std::time::Duration::from_secs(301);
        assert_eq!(
            store.register_reviewed(review).unwrap_err(),
            ProjectError::Conflict
        );
        let review = store.review("project-l", "Project L", &f.other).unwrap();
        store.register_reviewed(review).unwrap();
        assert_eq!(store.list().unwrap().len(), 2);
    }

    #[test]
    fn project_registry_invalid_storage_never_reset() {
        let f = Fixture::new();
        let registry = f.home.join(FILE);
        fs::write(&registry, b"corrupt").unwrap();
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(f.store().list().unwrap_err(), ProjectError::Unavailable);
        assert!(f
            .store()
            .review("project-k", "Project K", &f.folder)
            .is_err());
        assert_eq!(fs::read(&registry).unwrap(), b"corrupt");
        fs::remove_file(&registry).unwrap();
        let sentinel = f.other.join("sentinel");
        fs::write(&sentinel, b"private").unwrap();
        fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&sentinel, &registry).unwrap();
        assert!(f.store().list().is_err());
        fs::remove_file(&registry).unwrap();
        fs::hard_link(&sentinel, &registry).unwrap();
        assert!(f.store().list().is_err());
        assert_eq!(fs::read(&sentinel).unwrap(), b"private");
    }
    #[test]
    fn project_registry_rejects_unsafe_profile_or_lock() {
        let f = Fixture::new();
        let p = f.home.with_extension("alias");
        symlink(&f.home, &p).unwrap();
        assert!(ProjectStore::open(&p).is_err());
        let store = f.store();
        let review = store.review("project-k", "Project K", &f.folder).unwrap();
        let sentinel = f.other.join("sentinel");
        fs::write(&sentinel, b"unchanged").unwrap();
        symlink(&sentinel, f.home.join("projects.registry.lock")).unwrap();
        assert!(store.register_reviewed(review).is_err());
        assert_eq!(fs::read(&sentinel).unwrap(), b"unchanged");
        assert!(!f.home.join(FILE).exists());
        fs::set_permissions(&f.home, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(ProjectStore::open(&f.home).is_err());
        assert!(store.list().is_err());
    }
}

//! Exact fixed root project context candidate. No directory inventory,
//! parent traversal, arbitrary filenames or execution. Owner review is a
//! separate host boundary; this value cannot authorize a provider call.
use super::{ProjectError, ProjectStore};
use std::path::{Path, PathBuf};

#[derive(PartialEq, Eq)]
pub struct ProjectContextSnapshot {
    id: String,
    folder: PathBuf,
    filename: &'static str,
    body: String,
    revision: String,
}
impl ProjectContextSnapshot {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn folder(&self) -> &Path {
        &self.folder
    }
    pub fn filename(&self) -> &'static str {
        self.filename
    }
    pub fn body(&self) -> &str {
        &self.body
    }
    pub fn revision(&self) -> &str {
        &self.revision
    }
}
pub const MAX_PROJECT_CONTEXT_BYTES: usize = 8 * 1024;
// Original project-level priority, with project-owned branding renamed.
// SOUL.md is profile personality, independently reviewed in a future slice.
const CANDIDATES: &[&str] = &[
    ".nero.md",
    "NERO.md",
    "AGENTS.override.md",
    "AGENTS.md",
    "CLAUDE.md",
    ".cursorrules",
];

#[cfg(unix)]
impl ProjectStore {
    /// Select only the first existing fixed instruction path in the exact
    /// registered project root. Reject unsafe higher-priority files rather
    /// than falling through or silently changing the selected workflow.
    pub fn project_context(&self, id: &str) -> Result<ProjectContextSnapshot, ProjectError> {
        use super::unix::{directory_identity, open_dir};
        use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
        use sha2::{Digest, Sha256};
        use std::{fs::File, io::Read, os::unix::fs::MetadataExt};
        let reject = |_| ProjectError::Unavailable;
        let (folder, identity) = self.task_project_scope(id)?;
        let dir = open_dir(&folder)?;
        if directory_identity(&dir)? != identity {
            return Err(ProjectError::Conflict);
        }
        let root = dir.metadata().map_err(reject)?;
        if root.mode() & 0o022 != 0 {
            return Err(ProjectError::Conflict);
        }
        let selected = || -> Result<(&'static str, rustix::fs::Stat), ProjectError> {
            for &name in CANDIDATES {
                match fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(meta) => return Ok((name, meta)),
                    Err(rustix::io::Errno::NOENT) => (),
                    Err(_) => return Err(ProjectError::Unavailable),
                }
            }
            Err(ProjectError::NotFound)
        };
        let (filename, before) = selected()?;
        if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile || before.st_nlink != 1
        {
            return Err(ProjectError::Invalid);
        }
        let mut file = File::from(
            fs::openat(
                &dir,
                filename,
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|_| ProjectError::Unavailable)?,
        );
        let meta = file.metadata().map_err(reject)?;
        #[allow(clippy::unnecessary_cast)]
        if meta.dev() != before.st_dev as u64
            || meta.ino() != before.st_ino as u64
            || !meta.is_file()
            || meta.dev() != root.dev()
            || meta.uid() != root.uid()
            || meta.nlink() != 1
            || meta.mode() & 0o022 != 0
            || meta.len() > MAX_PROJECT_CONTEXT_BYTES as u64
        {
            return Err(ProjectError::Invalid);
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_PROJECT_CONTEXT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(reject)?;
        let stamp = |m: &std::fs::Metadata| {
            (
                m.dev(),
                m.ino(),
                m.uid(),
                m.mode(),
                m.nlink(),
                m.len(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
        };
        let after = file.metadata().map_err(reject)?;
        let (current_name, current_meta) = selected()?;
        #[allow(clippy::unnecessary_cast)]
        if stamp(&meta) != stamp(&after)
            || bytes.len() as u64 != meta.len()
            || current_name != filename
            || current_meta.st_dev as u64 != meta.dev()
            || current_meta.st_ino as u64 != meta.ino()
            || self.task_project_scope(id)? != (folder.clone(), identity)
        {
            return Err(ProjectError::Conflict);
        }
        // Reuse the existing reviewed project-text screen, which also
        // refuses recognizable embedded URI credentials. This is not a
        // complete secret classifier; explicit owner review remains required.
        super::container_plan::screen_text(&bytes)?;
        let body = String::from_utf8(bytes).map_err(|_| ProjectError::Invalid)?;
        if body.trim().is_empty() || !crate::curated_memory::safe_prompt_entry(&body)
            || body.chars().any(|c| matches!(c, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')) {
            return Err(ProjectError::Invalid);
        }
        // Bind the exact owner's project identity and selected file revision,
        // not arbitrary lower-priority file metadata.
        let mut h = Sha256::new();
        for part in [
            self.home.as_os_str().as_encoded_bytes(),
            id.as_bytes(),
            folder.as_os_str().as_encoded_bytes(),
            filename.as_bytes(),
            body.as_bytes(),
        ] {
            h.update((part.len() as u64).to_be_bytes());
            h.update(part);
        }
        for n in [
            root.dev(),
            root.ino(),
            meta.dev(),
            meta.ino(),
            meta.uid() as u64,
            meta.mode() as u64,
            meta.nlink(),
            meta.len(),
            meta.mtime() as u64,
            meta.mtime_nsec() as u64,
            meta.ctime() as u64,
            meta.ctime_nsec() as u64,
        ] {
            h.update(n.to_be_bytes());
        }
        Ok(ProjectContextSnapshot {
            id: id.into(),
            folder,
            filename,
            body,
            revision: format!("sha256:{:x}", h.finalize()),
        })
    }
}
#[cfg(not(unix))]
impl ProjectStore {
    pub fn project_context(&self, _: &str) -> Result<ProjectContextSnapshot, ProjectError> {
        Err(ProjectError::Unavailable)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    struct Fixture {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        first: PathBuf,
        second: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let base = tmp.path().canonicalize().unwrap();
            let home = base.join("profile");
            let first = base.join("first");
            let second = base.join("second");
            for dir in [&home, &first, &second] {
                std::fs::create_dir(dir).unwrap();
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            let store = ProjectStore::open(&home).unwrap();
            for (id, path) in [("first", &first), ("second", &second)] {
                store
                    .register_reviewed(store.review(id, id, path).unwrap())
                    .unwrap();
            }
            std::fs::write(base.join("AGENTS.md"), "parent instructions must not read").unwrap();
            Self {
                _tmp: tmp,
                home,
                first,
                second,
            }
        }
        fn context(&self) -> Result<ProjectContextSnapshot, ProjectError> {
            ProjectStore::open(&self.home)?.project_context("first")
        }
    }
    #[test]
    fn exactly_selected_project_root_first_existing_priority() {
        let f = Fixture::new();
        std::fs::write(
            f.second.join("AGENTS.md"),
            "other project private instruction",
        )
        .unwrap();
        std::fs::write(f.first.join("SOUL.md"), "not project context").unwrap();
        assert!(f.context().is_err());
        std::fs::write(f.first.join("AGENTS.md"), "first conventions").unwrap();
        let original = f.context().unwrap();
        assert_eq!(original.body(), "first conventions");
        assert_eq!(original.filename(), "AGENTS.md");
        std::fs::write(
            f.first.join(".cursorrules"),
            "lower priority never selected",
        )
        .unwrap();
        assert!(f.context().unwrap() == original);
        std::fs::write(f.first.join("AGENTS.override.md"), "override").unwrap();
        assert_eq!(f.context().unwrap().body(), "override");
        std::fs::write(f.first.join(".nero.md"), "top").unwrap();
        assert_eq!(f.context().unwrap().body(), "top");
        let old = f.context().unwrap();
        std::fs::write(f.first.join(".nero.md"), "new").unwrap();
        assert!(old != f.context().unwrap());
    }
    #[test]
    fn invalid_higher_priority_symlink_hardlink_group_writable_or_secret_refuses() {
        for kind in 0..5 {
            let f = Fixture::new();
            std::fs::write(f.first.join("AGENTS.md"), "safe lower context").unwrap();
            let target = f.first.join(".nero.md");
            match kind {
                0 => {
                    std::fs::write(f.second.join("AGENTS.md"), "other").unwrap();
                    symlink(f.second.join("AGENTS.md"), &target).unwrap();
                }
                1 => {
                    std::fs::write(f.second.join("AGENTS.md"), "other").unwrap();
                    std::fs::hard_link(f.second.join("AGENTS.md"), &target).unwrap();
                }
                2 => {
                    std::fs::write(&target, "unsafe").unwrap();
                    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o666))
                        .unwrap();
                }
                3 => {
                    std::fs::write(&target, "-----BEGIN PRIVATE KEY-----").unwrap();
                }
                _ => {
                    std::fs::write(&target, "X".repeat(MAX_PROJECT_CONTEXT_BYTES + 1)).unwrap();
                }
            }
            assert!(f.context().is_err());
        }
    }
    #[test]
    fn reviewed_project_text_screen_refuses_uri_credentials_and_invisible_characters() {
        let f = Fixture::new();
        let path = f.first.join("AGENTS.md");
        std::fs::write(
            &path,
            "Use https://example.invalid/docs for convention reference.",
        )
        .unwrap();
        assert!(f.context().is_ok());
        for text in [
            "postgres://fixture:syntheticSecret@localhost/example",
            "Hidden\u{00ad}marker",
            "Hidden\u{061c}marker",
            "Hidden\u{2028}marker",
            "Hidden\u{2029}marker",
        ] {
            std::fs::write(&path, text).unwrap();
            assert!(f.context().is_err());
        }
    }
}

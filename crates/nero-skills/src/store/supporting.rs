use super::*;
use crate::support_path::*;
use rustix::fs::{self as rfs, AtFlags, FileType, Mode, OFlags};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::os::unix::fs::MetadataExt;

fn refusal() -> SkillError {
    SkillError::GuardViolation("Supporting text scope unavailable, unsafe or changed".into())
}
fn directory_ok(d: &File, device: u64) -> Result<(), SkillError> {
    let m = d.metadata()?;
    if !m.is_dir()
        || m.dev() != device
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o077 != 0
    {
        return Err(refusal());
    }
    Ok(())
}
fn child_dir(parent: &File, name: &str, device: u64) -> Result<Option<File>, SkillError> {
    let fd = match rfs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(_) => return Err(refusal()),
    };
    let dir = File::from(fd);
    directory_ok(&dir, device)?;
    Ok(Some(dir))
}
fn read_text(parent: &File, name: &str, device: u64) -> Result<Vec<u8>, SkillError> {
    let before = rfs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| refusal())?;
    if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile || before.st_nlink != 1 {
        return Err(refusal());
    }
    let fd = rfs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| refusal())?;
    let mut file = File::from(fd);
    let meta = file.metadata()?;
    #[allow(clippy::unnecessary_cast)]
    if before.st_ino as u64 != meta.ino() || before.st_dev as u64 != meta.dev() {
        return Err(refusal());
    }
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.dev() != device
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.len() > MAX_TEXT as u64
    {
        return Err(refusal());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_TEXT as u64 + 1)
        .read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    if bytes.len() > MAX_TEXT
        || after.ino() != meta.ino()
        || after.len() != meta.len()
        || after.mtime() != meta.mtime()
        || after.mtime_nsec() != meta.mtime_nsec()
        || after.ctime() != meta.ctime()
        || after.ctime_nsec() != meta.ctime_nsec()
        || after.nlink() != 1
    {
        return Err(refusal());
    }
    Ok(bytes)
}
fn content_ok(s: &str) -> bool {
    // Supplement the supporting-file syntax/assignment guard with the same
    // bounded credential and injection predicate used by curated memory.
    // Both reads and proposed replacements must pass; never echo the text
    // on refusal. This remains conservative, not a full secret classifier.
    safe_text(s) && nero_config::curated_memory::safe_prompt_entry(s)
}
fn revision(skill_revision: &str, path: &str, bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    for part in [skill_revision.as_bytes(), path.as_bytes(), bytes] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part);
    }
    format!("sha256:{:x}", h.finalize())
}
fn refuse_catalog(dir: &File) -> Result<(), SkillError> {
    // Catalog/provider-owned metadata is not a local editable skill.
    // Refuse generic catalog/provenance markers without reading them.
    let mut entries = rfs::Dir::read_from(dir).map_err(|_| refusal())?;
    let mut count = 0;
    while let Some(entry) = entries.read() {
        count += 1;
        if count > MAX_VISITS {
            return Err(refusal());
        }
        let entry = entry.map_err(|_| refusal())?;
        if let Ok(name) = entry.file_name().to_str() {
            let name = name.to_ascii_lowercase();
            if name.starts_with('.') && (name.contains("catalog") || name.contains("provenance")) {
                return Err(refusal());
            }
        }
    }
    Ok(())
}
impl FileSkillStore {
    fn verify_support_skill(
        &self,
        relative: &Path,
        skill_revision: &str,
    ) -> Result<(), SkillError> {
        self.private_review_root()?;
        let raw = nero_config::private_file::read_private_file(
            &self.skills_dir.join(relative).join("SKILL.md"),
        )
        .map_err(|_| refusal())?
        .ok_or_else(refusal)?;
        if raw.len() > crate::patch::MAX_SKILL_BYTES
            || self.reviewed_revision(relative, &raw)? != skill_revision
        {
            return Err(refusal());
        }
        Ok(())
    }
    async fn support_root(
        &self,
        skill: &Skill,
        skill_revision: &str,
    ) -> Result<(PathBuf, File, u64), SkillError> {
        let relative = self.skill_dir(&skill.name, skill.category.as_deref())?;
        let id = relative.to_str().ok_or_else(refusal)?;
        if self.resolve_dir(id).await?.as_ref() != Some(&relative) {
            return Err(refusal());
        }
        self.verify_support_skill(&relative, skill_revision)?;
        let dir = File::from(self.open_relative_directory(&relative, false)?);
        let device = dir.metadata()?.dev();
        directory_ok(&dir, device)?;
        refuse_catalog(&dir)?;
        Ok((relative, dir, device))
    }
    fn support_parent(
        &self,
        root: File,
        path: &str,
        device: u64,
    ) -> Result<(File, String), SkillError> {
        if !safe_path(path) {
            return Err(refusal());
        }
        let mut parts: Vec<_> = path.split('/').collect();
        let name = parts.pop().ok_or_else(refusal)?;
        let mut parent = root;
        for p in parts {
            parent = child_dir(&parent, p, device)?.ok_or_else(refusal)?;
        }
        Ok((parent, name.to_owned()))
    }
    pub(super) async fn supporting_list(
        &self,
        skill: &Skill,
        skill_revision: &str,
    ) -> Result<Vec<String>, SkillError> {
        let (relative, root, device) = self.support_root(skill, skill_revision).await?;
        let mut stack = Vec::new();
        for name in ["references", "templates"] {
            // Missing/unsafe branches never expose names.
            if let Ok(Some(dir)) = child_dir(&root, name, device) {
                stack.push((name.to_owned(), dir, 1usize));
            }
        }
        let mut names = Vec::new();
        let mut visited = 0;
        while let Some((prefix, dir, depth)) = stack.pop() {
            let mut iterator = rfs::Dir::read_from(&dir).map_err(|_| refusal())?;
            while let Some(entry) = iterator.read() {
                visited += 1;
                if visited > MAX_VISITS {
                    return Err(refusal());
                }
                let entry = entry.map_err(|_| refusal())?;
                let Ok(name) = entry.file_name().to_str() else {
                    continue;
                };
                if !safe_component(name) {
                    continue;
                }
                let path = format!("{prefix}/{name}");
                let meta =
                    rfs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| refusal())?;
                #[allow(clippy::unnecessary_cast)]
                if meta.st_uid != rustix::process::geteuid().as_raw()
                    || meta.st_dev as u64 != device
                    || meta.st_mode & 0o077 != 0
                {
                    continue;
                }
                match FileType::from_raw_mode(meta.st_mode) {
                    FileType::Directory if depth + 1 < MAX_DEPTH => {
                        if let Ok(Some(child)) = child_dir(&dir, name, device) {
                            stack.push((path, child, depth + 1));
                        }
                    }
                    FileType::RegularFile
                        if meta.st_nlink == 1
                            && meta.st_size >= 0
                            && (meta.st_size as u64) <= MAX_TEXT as u64
                            && safe_path(&path) =>
                    {
                        if names.len() >= MAX_FILES {
                            return Err(refusal());
                        }
                        names.push(path);
                    }
                    _ => {}
                }
            }
        }
        self.verify_support_skill(&relative, skill_revision)?;
        names.sort_unstable();
        Ok(names)
    }
    pub(super) async fn supporting_read(
        &self,
        skill: &Skill,
        skill_revision: &str,
        path: &str,
    ) -> Result<SupportingText, SkillError> {
        if !safe_path(path) {
            return Err(refusal());
        }
        let (relative, root, device) = self.support_root(skill, skill_revision).await?;
        let (parent, name) = self.support_parent(root, path, device)?;
        let bytes = read_text(&parent, &name, device)?;
        let content = std::str::from_utf8(&bytes).map_err(|_| refusal())?;
        if !content_ok(content) {
            return Err(refusal());
        }
        self.verify_support_skill(&relative, skill_revision)?;
        Ok(SupportingText {
            path: path.to_owned(),
            content: content.to_owned(),
            revision: revision(skill_revision, path, &bytes),
        })
    }
    fn absent_snapshot(
        root: &File, parent: &File, name: &str, skill_revision: &str, path: &str,
    ) -> Result<String, SkillError> {
        match rfs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => (),
            _ => return Err(refusal()),
        }
        let root = root.metadata()?;
        let parent = parent.metadata()?;
        // Parent change (even create/remove) invalidates absence evidence.
        let stamp = format!("{}/{}/{}/{}/{}/{}/{}", root.dev(), root.ino(), parent.dev(),
            parent.ino(), parent.ctime(), parent.ctime_nsec(), parent.mtime_nsec());
        Ok(revision(skill_revision, path, stamp.as_bytes()))
    }
    pub(super) async fn supporting_absence(
        &self, skill: &Skill, skill_revision: &str, path: &str,
    ) -> Result<String, SkillError> {
        if self.supporting_list(skill,skill_revision).await?.len() >= MAX_FILES { return Err(refusal()); }
        let (relative, root, device) = self.support_root(skill, skill_revision).await?;
        let (parent, name) = self.support_parent(root.try_clone()?, path, device)?;
        let snapshot = Self::absent_snapshot(&root,&parent,&name,skill_revision,path)?;
        self.verify_support_skill(&relative, skill_revision)?;
        Ok(snapshot)
    }
    pub(super) async fn supporting_create(
        &self, skill: &Skill, skill_revision: &str, path: &str, snapshot: &str, content: &str,
    ) -> Result<(), SkillError> {
        use std::io::Write;
        if !safe_path(path) || !content_ok(content) { return Err(refusal()); }
        if self.supporting_list(skill,skill_revision).await?.len() >= MAX_FILES { return Err(refusal()); }
        let (relative, root, device) = self.support_root(skill, skill_revision).await?;
        let (parent, name) = self.support_parent(root.try_clone()?, path, device)?;
        if Self::absent_snapshot(&root,&parent,&name,skill_revision,path)? != snapshot {
            return Err(refusal());
        }
        let parent_meta = parent.metadata()?;
        let root_meta = root.metadata()?;
        // No path-based directory creation; hold the reviewed directory fd.
        let temp = format!(".support-create-{}",uuid::Uuid::new_v4());
        let mut file = File::from(rfs::openat(&parent,temp.as_str(),
            OFlags::WRONLY|OFlags::CREATE|OFlags::EXCL|OFlags::NOFOLLOW|OFlags::CLOEXEC,
            Mode::RUSR|Mode::WUSR).map_err(|_|refusal())?);
        let result = (|| -> Result<(), SkillError> {
            let m = file.metadata()?;
            if !m.is_file() || m.nlink()!=1 || m.uid()!=rustix::process::geteuid().as_raw() || m.mode()&0o777 != 0o600 {
                return Err(refusal());
            }
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            self.verify_support_skill(&relative, skill_revision)?;
            let fresh_root=File::from(self.open_relative_directory(&relative,false)?);
            refuse_catalog(&fresh_root)?;
            let m=fresh_root.metadata()?;
            if (m.dev(),m.ino())!=(root_meta.dev(),root_meta.ino()) {return Err(refusal());}
            let (fresh_parent,fresh_name)=self.support_parent(fresh_root,path,device)?;
            let m=fresh_parent.metadata()?;
            if (m.dev(),m.ino())!=(parent_meta.dev(),parent_meta.ino()) || fresh_name!=name {return Err(refusal());}
            // No-clobber atomic publication from same private directory.
            rfs::linkat(&parent,temp.as_str(),&parent,name.as_str(),AtFlags::empty()).map_err(|_|refusal())?;
            Ok(())
        })();
        // Never unlink the requested destination, including on failure.
        rfs::unlinkat(&parent,temp.as_str(),AtFlags::empty()).map_err(|_|refusal())?;
        result?;
        parent.sync_all()?;
        Ok(())
    }
    pub(super) async fn supporting_replace(
        &self,
        skill: &Skill,
        skill_revision: &str,
        path: &str,
        expected: &str,
        content: &str,
    ) -> Result<(), SkillError> {
        if !safe_path(path)
            || !content_ok(content)
            || expected.len() != 71
            || !expected.starts_with("sha256:")
        {
            return Err(refusal());
        }
        let (relative, root, device) = self.support_root(skill, skill_revision).await?;
        let root_meta = root.metadata()?;
        let root_identity = (root_meta.dev(), root_meta.ino());
        let (parent, name) = self.support_parent(root, path, device)?;
        let parent_meta = parent.metadata()?;
        let parent_identity = (parent_meta.dev(), parent_meta.ino());
        let original = read_text(&parent, &name, device)?;
        if revision(skill_revision, path, &original) != expected || original == content.as_bytes() {
            return Err(refusal());
        }
        let full = self.skills_dir.join(&relative).join(path);
        // Existing file only. The same private-file helper provides lock,
        // nofollow, single-link identity checks and atomic replace; never
        // overwrite unknown/current bytes, create a missing target or execute.
        nero_config::private_file::update_private_file(&full, |current| {
            let fail = || {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Reviewed supporting text changed",
                )
            };
            let current = current.ok_or_else(fail)?;
            self.verify_support_skill(&relative, skill_revision)
                .map_err(|_| fail())?;
            let root = File::from(
                self.open_relative_directory(&relative, false)
                    .map_err(|_| fail())?,
            );
            refuse_catalog(&root).map_err(|_| fail())?;
            let m = root.metadata().map_err(|_| fail())?;
            if (m.dev(), m.ino()) != root_identity {
                return Err(fail());
            }
            let (current_parent, current_name) = self
                .support_parent(root, path, device)
                .map_err(|_| fail())?;
            let m = current_parent.metadata().map_err(|_| fail())?;
            if (m.dev(), m.ino()) != parent_identity
                || read_text(&current_parent, &current_name, device).map_err(|_| fail())?
                    != original
            {
                return Err(fail());
            }
            if current != original || revision(skill_revision, path, &current) != expected {
                return Err(fail());
            }
            Ok((Some(content.as_bytes().to_vec()), ()))
        })
        .map_err(|_| refusal())?;
        Ok(())
    }
}

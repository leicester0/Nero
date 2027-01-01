use super::*;

const MAX_SCANNED: usize = 4096;
const MAX_VISIBLE: usize = 256;
const REVIEW_TTL: std::time::Duration = std::time::Duration::from_secs(120);
const RESULT_TTL: std::time::Duration = std::time::Duration::from_secs(60);

fn stamp(dir: &File) -> Result<DirectoryStamp, ProjectError> {
    let m = dir.metadata().map_err(|_| ProjectError::Unavailable)?;
    Ok(DirectoryStamp {
        identity: identity(&m),
        modified: (m.mtime(), m.mtime_nsec()),
        changed: (m.ctime(), m.ctime_nsec()),
    })
}
fn inspect(
    dir: &File,
    name: &str,
    root: Identity,
) -> Result<Option<(ProjectEntry, EntryIdentity)>, ProjectError> {
    if !safe_inventory_name(name) {
        return Ok(None);
    }
    let meta =
        fs::statat(dir, name, fs::AtFlags::SYMLINK_NOFOLLOW).map_err(|_| ProjectError::Conflict)?;
    #[allow(clippy::unnecessary_cast)]
    let ident = EntryIdentity {
        device: meta.st_dev as u64,
        inode: meta.st_ino as u64,
        owner: meta.st_uid,
        mode: meta.st_mode as u32,
        links: meta.st_nlink as u64,
    };
    if ident.device != root.device || ident.owner != root.owner || ident.mode & 0o022 != 0 {
        return Ok(None);
    }
    let kind = match fs::FileType::from_raw_mode(meta.st_mode) {
        fs::FileType::RegularFile if ident.links == 1 => ProjectEntryKind::File,
        fs::FileType::Directory => ProjectEntryKind::Directory,
        _ => return Ok(None),
    };
    Ok(Some((
        ProjectEntry {
            name: name.to_owned(),
            kind,
        },
        ident,
    )))
}
impl ProjectStore {
    fn inventory_record(&self, id: &str) -> Result<Record, ProjectError> {
        if !valid_id(id) {
            return Err(ProjectError::Invalid);
        }
        self.read(&self.directory()?)?
            .projects
            .into_iter()
            .find(|p| p.id == id)
            .ok_or(ProjectError::NotFound)
    }
    fn inventory_directory(&self, record: &Record) -> Result<File, ProjectError> {
        if &self.inventory_record(&record.id)? != record {
            return Err(ProjectError::Conflict);
        }
        let dir = open_dir(&record.path)?;
        let meta = dir.metadata().map_err(|_| ProjectError::Unavailable)?;
        if identity(&meta) != record.identity || meta.mode() & 0o022 != 0 {
            return Err(ProjectError::Conflict);
        }
        Ok(dir)
    }
    /// Prepare metadata-only review from an already-registered project. No enumeration.
    /// The owner boundary must show the folder and explicitly approve before consumption.
    pub fn review_inventory(&self, id: &str) -> Result<ProjectInventoryReview, ProjectError> {
        let project = self.inventory_record(id)?;
        self.inventory_directory(&project)?;
        Ok(ProjectInventoryReview {
            profile: self.profile,
            profile_path: self.home.clone(),
            project,
            reviewed_at: std::time::Instant::now(),
        })
    }
    /// Read-only projection check for a pending registered root proposal.
    pub fn inventory_review_current(&self,review:&ProjectInventoryReview)->bool{
        review.profile==self.profile&&review.profile_path==self.home
            &&review.reviewed_at.elapsed()<=REVIEW_TTL&&self.inventory_directory(&review.project).is_ok()
    }
    /// One-use host-only review consumption. No recursive traversal or file opens.
    pub fn inventory_reviewed(
        &self,
        review: ProjectInventoryReview,
    ) -> Result<ProjectInventory, ProjectError> {
        if review.profile != self.profile
            || review.profile_path != self.home
            || review.reviewed_at.elapsed() > REVIEW_TTL
        {
            return Err(ProjectError::Conflict);
        }
        let dir = self.inventory_directory(&review.project)?;
        let before = stamp(&dir)?;
        let mut iterator = io(fs::Dir::read_from(&dir))?;
        let mut entries = Vec::new();
        let mut scanned = 0;
        while let Some(entry) = iterator.read() {
            scanned += 1;
            if scanned > MAX_SCANNED {
                return Err(ProjectError::Unavailable);
            }
            let entry = io(entry)?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if let Some(value) = inspect(&dir, name, review.project.identity)? {
                if entries.len() >= MAX_VISIBLE {
                    return Err(ProjectError::Unavailable);
                }
                entries.push(value);
            }
        }
        entries.sort_unstable_by(|a, b| a.0.name.cmp(&b.0.name));
        let (entries, identities) = entries.into_iter().unzip();
        // Check both open descriptor and registered path, including change stamp.
        if before != stamp(&dir)? || before != stamp(&self.inventory_directory(&review.project)?)? {
            return Err(ProjectError::Conflict);
        }
        let result = ProjectInventory {
            profile: self.profile,
            profile_path: self.home.clone(),
            project: review.project,
            captured_at: std::time::Instant::now(),
            stamp: before,
            entries,
            identities,
        };
        self.inventory_entries(&result)?;
        Ok(result)
    }
    /// Prepare an exact read review from a previously approved inventory. No
    /// content open or read occurs until the review is consumed.
    pub fn review_text(
        &self,
        inventory: ProjectInventory,
        name: &str,
    ) -> Result<ProjectTextReview, ProjectError> {
        self.inventory_entries(&inventory)?;
        if !safe_inventory_name(name)
            || !crate::project_registry::container_plan::valid_text_path(Path::new(name))
        {
            return Err(ProjectError::Invalid);
        }
        let entry = inventory
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .ok_or(ProjectError::Invalid)?;
        if entry.kind != ProjectEntryKind::File {
            return Err(ProjectError::Invalid);
        }
        let dir = self.inventory_directory(&inventory.project)?;
        let meta = fs::statat(&dir, name, fs::AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| ProjectError::Conflict)?;
        let length = u64::try_from(meta.st_size).map_err(|_| ProjectError::Invalid)?;
        if length > MAX_PROJECT_TEXT_BYTES {
            return Err(ProjectError::Invalid);
        }
        #[allow(clippy::unnecessary_cast)]
        let review = ProjectTextReview {
            inventory,
            name: name.to_owned(),
            length,
            modified: (meta.st_mtime as i64, meta.st_mtime_nsec as i64),
            changed: (meta.st_ctime as i64, meta.st_ctime_nsec as i64),
            reviewed_at: std::time::Instant::now(),
        };
        self.inventory_entries(&review.inventory)?;
        Ok(review)
    }

    /// Read only the exact approved file, with descriptor and path checks
    /// before/after. Never follow symlinks, traverse subdirectories, open
    /// nonregular files, return partial/binary text, mutate, or call a provider.
    pub fn read_reviewed_text(&self, review: ProjectTextReview) -> Result<String, ProjectError> {
        self.read_reviewed_artifact(review).map(|r|r.text)
    }
    pub fn read_reviewed_artifact(&self, review: ProjectTextReview) -> Result<ReviewedProjectText, ProjectError> {
        if review.reviewed_at.elapsed() > RESULT_TTL || review.length > MAX_PROJECT_TEXT_BYTES {
            return Err(ProjectError::Conflict);
        }
        self.inventory_entries(&review.inventory)?;
        let expected = review
            .inventory
            .entries
            .iter()
            .position(|entry| entry.name == review.name && entry.kind == ProjectEntryKind::File)
            .and_then(|i| review.inventory.identities.get(i))
            .ok_or(ProjectError::Conflict)?;
        let dir = self.inventory_directory(&review.inventory.project)?;
        let mut file = File::from(
            fs::openat(
                &dir,
                review.name.as_str(),
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|_| ProjectError::Conflict)?,
        );
        let check = |file: &File| -> Result<(), ProjectError> {
            let m = file.metadata().map_err(|_| ProjectError::Conflict)?;
            if !m.is_file()
                || m.dev() != expected.device
                || m.ino() != expected.inode
                || m.uid() != expected.owner
                || m.mode() != expected.mode
                || m.nlink() != 1
                || m.len() != review.length
                || (m.mtime(), m.mtime_nsec()) != review.modified
                || (m.ctime(), m.ctime_nsec()) != review.changed
            {
                return Err(ProjectError::Conflict);
            }
            Ok(())
        };
        check(&file)?;
        let mut bytes = Vec::new();
        (&mut file)
            .take(review.length + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ProjectError::Unavailable)?;
        if bytes.len() as u64 != review.length {
            return Err(ProjectError::Conflict);
        }
        check(&file)?;
        self.inventory_entries(&review.inventory)?;
        // Reopen exact path via the freshly validated root, so a replacement
        // between descriptor read and return cannot reuse the original handle.
        let root = self.inventory_directory(&review.inventory.project)?;
        let current = File::from(
            fs::openat(
                &root,
                review.name.as_str(),
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|_| ProjectError::Conflict)?,
        );
        check(&current)?;
        if review.reviewed_at.elapsed() > RESULT_TTL {
            return Err(ProjectError::Conflict);
        }
        crate::project_registry::container_plan::screen_text(&bytes)?;
        let text = String::from_utf8(bytes).map_err(|_| ProjectError::Invalid)?;
        if text.chars().any(|c| matches!(c, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')) {
            return Err(ProjectError::Invalid);
        }
        Ok(ReviewedProjectText{review,text})
    }
    /// Recheck the exact retained artifact under its existing reviewed
    /// capability. Never select another file or return fresh contents.
    pub fn artifact_exact_current(&self,artifact:&ReviewedProjectText)->bool{
        if !self.artifact_current(artifact){return false;}
        let r=&artifact.review;
        let check=||->Result<bool,ProjectError>{
            let root=self.inventory_directory(&r.inventory.project)?;
            let mut file=File::from(io(fs::openat(&root,r.name.as_str(),
                OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty()))?);
            let expected=r.inventory.entries.iter().position(|e|e.name==r.name&&e.kind==ProjectEntryKind::File)
                .and_then(|i|r.inventory.identities.get(i)).ok_or(ProjectError::Conflict)?;
            let before=file.metadata().map_err(|_|ProjectError::Conflict)?;
            let matches=|m:&std::fs::Metadata|m.is_file()&&m.dev()==expected.device&&m.ino()==expected.inode
                &&m.uid()==expected.owner&&m.mode()==expected.mode&&m.nlink()==1&&m.len()==r.length
                &&(m.mtime(),m.mtime_nsec())==r.modified&&(m.ctime(),m.ctime_nsec())==r.changed;
            if !matches(&before){return Ok(false);}
            let mut bytes=Vec::new();
            (&mut file).take(r.length+1).read_to_end(&mut bytes).map_err(|_|ProjectError::Conflict)?;
            let after=file.metadata().map_err(|_|ProjectError::Conflict)?;
            Ok(matches(&after)&&bytes.as_slice()==artifact.text.as_bytes())
        };
        check().is_ok_and(|v|v)&&self.artifact_current(artifact)
    }
    /// Validate only existing reviewed metadata; never reread file contents
    /// or enumerate new entries. The receipt expires with its inventory.
    pub fn artifact_current(&self,artifact:&ReviewedProjectText)->bool{
        let r=&artifact.review;
        if r.reviewed_at.elapsed()>RESULT_TTL||self.inventory_entries(&r.inventory).is_err(){return false;}
        let Some(expected)=r.inventory.entries.iter().position(|e|e.name==r.name&&e.kind==ProjectEntryKind::File)
            .and_then(|i|r.inventory.identities.get(i))else{return false;};
        let check=||->Result<bool,ProjectError>{
            let dir=self.inventory_directory(&r.inventory.project)?;
            let m=io(fs::statat(&dir,r.name.as_str(),fs::AtFlags::SYMLINK_NOFOLLOW))?;
            #[allow(clippy::unnecessary_cast)]
            Ok(m.st_dev as u64==expected.device&&m.st_ino as u64==expected.inode
                &&m.st_uid==expected.owner&&m.st_mode as u32==expected.mode&&m.st_nlink==1
                &&u64::try_from(m.st_size).ok()==Some(r.length)
                &&(m.st_mtime as i64,m.st_mtime_nsec as i64)==r.modified
                &&(m.st_ctime as i64,m.st_ctime_nsec as i64)==r.changed)
        };
        check().is_ok_and(|v|v)&&self.inventory_entries(&r.inventory).is_ok()
            &&check().is_ok_and(|v|v)&&r.reviewed_at.elapsed()<=RESULT_TTL
    }
    /// Explicit view validation only: compare root and listed entry metadata, never
    /// re-enumerate or fetch contents. Caller must discard the snapshot on failure.
    pub fn inventory_entries<'a>(
        &self,
        result: &'a ProjectInventory,
    ) -> Result<&'a [ProjectEntry], ProjectError> {
        if result.profile != self.profile
            || result.profile_path != self.home
            || result.captured_at.elapsed() > RESULT_TTL
        {
            return Err(ProjectError::Conflict);
        }
        let dir = self.inventory_directory(&result.project)?;
        if stamp(&dir)? != result.stamp {
            return Err(ProjectError::Conflict);
        }
        for (entry, expected) in result.entries.iter().zip(&result.identities) {
            if !inspect(&dir, &entry.name, result.project.identity)?
                .is_some_and(|(actual, ident)| actual == *entry && ident == *expected)
            {
                return Err(ProjectError::Conflict);
            }
        }
        if stamp(&dir)? != result.stamp
            || stamp(&self.inventory_directory(&result.project)?)? != result.stamp
        {
            return Err(ProjectError::Conflict);
        }
        Ok(&result.entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    fn fixture() -> (tempfile::TempDir, ProjectStore, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().canonicalize().unwrap();
        let home = base.join("profile");
        let project = base.join("project");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&project).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let store = ProjectStore::open(&home).unwrap();
        store
            .register_reviewed(store.review("project-k", "Project K", &project).unwrap())
            .unwrap();
        (t, store, project)
    }
    #[test]
    fn reviewed_inventory_only_immediate_safe_names() {
        use std::fs as local;
        let (t, store, project) = fixture();
        local::write(project.join("README.md"), b"SECRET FIXTURE CONTENT").unwrap();
        local::create_dir(project.join("src")).unwrap();
        local::write(project.join("src/private"), b"PRIVATE INNER").unwrap();
        local::write(project.join(".env"), b"HIDDEN").unwrap();
        local::write(project.join("bad\nname"), b"CONTROL").unwrap();
        local::write(project.join("x\u{202e}y"), b"BIDI").unwrap();
        local::write(project.join("bad\\name"), b"BACKSLASH").unwrap();
        let sentinel = t.path().join("sentinel");
        local::write(&sentinel, b"OUTSIDE").unwrap();
        local::hard_link(&sentinel, project.join("hardlinked")).unwrap();
        symlink(&sentinel, project.join("symlink")).unwrap();
        // Rustix does not expose mkfifoat on Apple targets. Keep testing a real
        // FIFO on macOS using the system utility with a fixed fixture path.
        #[cfg(not(target_os = "macos"))]
        fs::mkfifoat(open_dir(&project).unwrap(), "fifo", Mode::RUSR | Mode::WUSR).unwrap();
        #[cfg(target_os = "macos")]
        assert!(std::process::Command::new("/usr/bin/mkfifo")
            .env_clear()
            .args(["-m", "600"])
            .arg(project.join("fifo"))
            .status()
            .unwrap()
            .success());
        use std::os::unix::fs::FileTypeExt;
        assert!(local::symlink_metadata(project.join("fifo"))
            .unwrap()
            .file_type()
            .is_fifo());
        local::write(project.join("unsafe"), b"mode").unwrap();
        local::set_permissions(project.join("unsafe"), local::Permissions::from_mode(0o666))
            .unwrap();
        let review = store.review_inventory("project-k").unwrap();
        let result = store.inventory_reviewed(review).unwrap();
        let entries = store.inventory_entries(&result).unwrap();
        assert_eq!(
            entries,
            &[
                ProjectEntry {
                    name: "README.md".into(),
                    kind: ProjectEntryKind::File
                },
                ProjectEntry {
                    name: "src".into(),
                    kind: ProjectEntryKind::Directory
                },
            ]
        );
        let output = serde_json::to_string(entries).unwrap();
        assert!(
            !output.contains("SECRET")
                && !output.contains("PRIVATE")
                && !output.contains("OUTSIDE")
        );
    }
    #[test]
    fn reviewed_inventory_rejects_foreign_profile_expiry_and_replacement() {
        let (t, store, project) = fixture();
        let other = t.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let other_store = ProjectStore::open(&other.canonicalize().unwrap()).unwrap();
        assert!(other_store
            .inventory_reviewed(store.review_inventory("project-k").unwrap())
            .is_err());
        let mut expired = store.review_inventory("project-k").unwrap();
        expired.reviewed_at = std::time::Instant::now() - std::time::Duration::from_secs(121);
        assert!(store.inventory_reviewed(expired).is_err());
        let review = store.review_inventory("project-k").unwrap();
        let moved = project.with_extension("old");
        std::fs::rename(&project, &moved).unwrap();
        symlink(moved, &project).unwrap();
        assert!(store.inventory_reviewed(review).is_err());
    }
    #[test]
    fn reviewed_text_reads_only_exact_bounded_immediate_file() {
        let (t, store, project) = fixture();
        let path = project.join("README.md");
        std::fs::write(&path, b"safe literal <script>text</script>").unwrap();
        std::fs::write(project.join("credentials.json"), b"not displayed").unwrap();
        std::fs::write(project.join("binary.txt"), [0xff, 0]).unwrap();
        std::fs::write(
            project.join("huge.txt"),
            vec![b'x'; MAX_PROJECT_TEXT_BYTES as usize + 1],
        )
        .unwrap();
        std::fs::write(
            project.join("secret.txt"),
            b"PRIVATE KEY-----\n-----BEGIN PRIVATE KEY-----",
        )
        .unwrap();
        std::fs::create_dir(project.join("nested")).unwrap();
        std::fs::write(project.join("nested/inside.txt"), b"private").unwrap();
        std::fs::write(t.path().join("outside.txt"), b"outside").unwrap();
        symlink(t.path().join("outside.txt"), project.join("symlink.txt")).unwrap();
        std::fs::hard_link(t.path().join("outside.txt"), project.join("hardlink.txt")).unwrap();
        let inventory = || {
            store
                .inventory_reviewed(store.review_inventory("project-k").unwrap())
                .unwrap()
        };
        for name in [
            "credentials.json",
            "huge.txt",
            "../outside.txt",
            "nested/inside.txt",
            "symlink.txt",
            "hardlink.txt",
        ] {
            assert!(store.review_text(inventory(), name).is_err(), "{name}");
        }
        for name in ["binary.txt", "secret.txt"] {
            let review = store.review_text(inventory(), name).unwrap();
            assert!(store.read_reviewed_text(review).is_err(), "{name}");
        }
        let review = store.review_text(inventory(), "README.md").unwrap();
        assert_eq!(
            review.bytes(),
            b"safe literal <script>text</script>".len() as u64
        );
        assert_eq!(
            store.read_reviewed_text(review).unwrap(),
            "safe literal <script>text</script>"
        );
        let review = store.review_text(inventory(), "README.md").unwrap();
        std::fs::write(&path, b"changes").unwrap();
        assert!(store.read_reviewed_text(review).is_err());
        let review = store.review_text(inventory(), "README.md").unwrap();
        std::fs::remove_file(&path).unwrap();
        symlink(t.path().join("outside.txt"), &path).unwrap();
        assert!(store.read_reviewed_text(review).is_err());
    }
    #[test]
    fn reviewed_inventory_detects_stale_metadata_and_size_limit() {
        let (t, store, project) = fixture();
        std::fs::write(project.join("first"), b"fixture").unwrap();
        let result = store
            .inventory_reviewed(store.review_inventory("project-k").unwrap())
            .unwrap();
        std::fs::hard_link(project.join("first"), t.path().join("outside")).unwrap();
        assert!(store.inventory_entries(&result).is_err());
        std::fs::remove_file(t.path().join("outside")).unwrap();
        let mut result = store
            .inventory_reviewed(store.review_inventory("project-k").unwrap())
            .unwrap();
        result.captured_at = std::time::Instant::now() - std::time::Duration::from_secs(61);
        assert!(store.inventory_entries(&result).is_err());
        let result = store
            .inventory_reviewed(store.review_inventory("project-k").unwrap())
            .unwrap();
        std::fs::write(project.join("second"), b"fixture").unwrap();
        assert!(store.inventory_entries(&result).is_err());
        for i in 0..MAX_VISIBLE {
            std::fs::write(project.join(format!("file-{i:03}")), b"").unwrap();
        }
        assert!(store
            .inventory_reviewed(store.review_inventory("project-k").unwrap())
            .is_err());
    }
}

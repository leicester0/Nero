//! Owner-private profile credential file writes. All paths are traversed by
//! descriptor without symlinks. Existing unsafe files are never chmod'd or
//! overwritten; user must review permissions explicitly.
use std::{io, path::Path};
const MAX: usize = 4 * 1024 * 1024;
fn unsafe_path() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "Credential storage requires an owner-private directory (0700) and regular private single-link files (0600); review permissions manually.")
}
#[cfg(unix)]
mod unix {
    use super::*;
    use rustix::fs::{self, AtFlags, Mode, OFlags};
    use std::{
        fs::File,
        io::{Read, Write},
        os::unix::fs::MetadataExt,
        path::Component,
        sync::atomic::{AtomicU64, Ordering},
    };
    fn directory(path: &Path, create: bool) -> io::Result<File> {
        if !path.is_absolute()
            || !path
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
        {
            return Err(unsafe_path());
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut dir = fs::open("/", flags, Mode::empty())?;
        for comp in path.components() {
            if let Component::Normal(name) = comp {
                dir = match fs::openat(&dir, name, flags, Mode::empty()) {
                    Ok(fd) => fd,
                    Err(rustix::io::Errno::NOENT) if create => {
                        match fs::mkdirat(&dir, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
                            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                            Err(e) => return Err(e.into()),
                        }
                        fs::openat(&dir, name, flags, Mode::empty())?
                    }
                    Err(e) => return Err(e.into()),
                };
            }
        }
        let dir = File::from(dir);
        let meta = dir.metadata()?;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(unsafe_path());
        }
        Ok(dir)
    }
    fn parent(path: &Path, create: bool) -> io::Result<(File, &std::ffi::OsStr)> {
        let name = path.file_name().ok_or_else(unsafe_path)?;
        if name == ".credential-write.lock"
            || name.to_string_lossy().starts_with(".credential-write-")
        {
            return Err(unsafe_path());
        }
        Ok((
            directory(path.parent().ok_or_else(unsafe_path)?, create)?,
            name,
        ))
    }
    fn checked(file: &File) -> io::Result<std::fs::Metadata> {
        let m = file.metadata()?;
        if !m.is_file()
            || m.nlink() != 1
            || m.uid() != rustix::process::geteuid().as_raw()
            || m.mode() & 0o077 != 0
        {
            return Err(unsafe_path());
        }
        Ok(m)
    }
    fn open_owned(dir: &File, name: &std::ffi::OsStr) -> io::Result<Option<File>> {
        let fd = match fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let file = File::from(fd);
        checked(&file)?;
        Ok(Some(file))
    }
    fn read(file: &File) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        file.take(MAX as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Credential file exceeds size limit",
            ));
        }
        Ok(bytes)
    }
    // Narrow model-settings CAS. Only the existing selected profile's exact
    // config.yaml is eligible. Opaque revisions are never displayed or sent.
    const CONFIG_MAX: usize = 2 * 1024 * 1024;
    #[derive(PartialEq, Eq,serde::Serialize)]
    struct ExactFile {
        dev: u64, ino: u64, len: u64, mtime: i64, mtime_nsec: i64, ctime: i64, ctime_nsec: i64,
        digest: [u8;32],
    }
    #[derive(PartialEq, Eq)]
    pub(crate) struct ProfileConfigRevision {
        root: (u64,u64),
        file: Option<ExactFile>,
    }
    impl ProfileConfigRevision{
        pub(crate) fn root_identity(&self)->(u64,u64){self.root}
        pub(crate) fn profile_prompt_source_digest(&self)->Option<[u8;32]>{
            use sha2::{Digest,Sha256};
            let bytes=serde_json::to_vec(&(self.root,&self.file)).ok()?;
            let mut hash=Sha256::new();hash.update(b"nero-profile-prompt-source-v1\0");
            hash.update(bytes);Some(hash.finalize().into())
        }
        pub(crate) fn matches_file_identity(&self,dev:u64,ino:u64)->bool{
            self.file.as_ref().is_some_and(|f|f.dev==dev&&f.ino==ino)
        }
        pub(crate) fn context_preference_fingerprint(&self,home:&Path)->Option<[u8;32]>{
            use sha2::{Digest,Sha256};
            let f=self.file.as_ref()?;
            let payload=serde_json::to_vec(&(home,self.root,f.dev,f.ino,f.len,
                f.mtime,f.mtime_nsec,f.ctime,f.ctime_nsec,f.digest)).ok()?;
            let mut hash=Sha256::new();
            hash.update(b"nero-context-preference-config-v1\0");hash.update(payload);
            Some(hash.finalize().into())
        }
        /// Binds a reviewed preference to this selected physical profile,
        /// independent of later atomic replacements of its config file.
        /// A copied or moved profile needs a new explicit owner review.
        pub(crate) fn conversation_binding(&self,home:&Path)->String{
            use sha2::{Digest,Sha256};
            use std::os::unix::ffi::OsStrExt;
            let bytes=home.as_os_str().as_bytes();
            let mut hash=Sha256::new();
            hash.update(b"nero-conversation-profile-v1");
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
            hash.update(self.root.0.to_be_bytes());
            hash.update(self.root.1.to_be_bytes());
            hash.update(rustix::process::geteuid().as_raw().to_be_bytes());
            format!("sha256:{:x}",hash.finalize())
        }
    }
    fn config_root(dir:&File)->io::Result<(u64,u64)> {
        let meta=dir.metadata()?;
        if meta.mode()&0o777!=0o700{return Err(unsafe_path());}
        Ok((meta.dev(),meta.ino()))
    }
    fn config_stamp(file:&File, bytes:&[u8])->io::Result<ExactFile> {
        use sha2::{Digest,Sha256};
        let meta=checked(file)?;
        if meta.mode()&0o777!=0o600||meta.len()>CONFIG_MAX as u64||meta.len()!=bytes.len() as u64{return Err(unsafe_path());}
        Ok(ExactFile{dev:meta.dev(),ino:meta.ino(),len:meta.len(),mtime:meta.mtime(),mtime_nsec:meta.mtime_nsec(),
            ctime:meta.ctime(),ctime_nsec:meta.ctime_nsec(),digest:Sha256::digest(bytes).into()})
    }
    fn config_bytes_limit(file:&File,limit:usize)->io::Result<Vec<u8>> {
        let before=checked(file)?;
        if before.mode()&0o777!=0o600||before.len()>limit as u64{return Err(unsafe_path());}
        let mut bytes=Vec::new();
        file.take(limit as u64+1).read_to_end(&mut bytes)?;
        let after=checked(file)?;
        if before.dev()!=after.dev()||before.ino()!=after.ino()||before.len()!=after.len()
            ||before.mtime()!=after.mtime()||before.mtime_nsec()!=after.mtime_nsec()
            ||before.ctime()!=after.ctime()||before.ctime_nsec()!=after.ctime_nsec()||bytes.len()>limit{
            return Err(unsafe_path());
        }
        Ok(bytes)
    }
    fn config_snapshot_limit(dir:&File,name:&std::ffi::OsStr,limit:usize)->io::Result<(Option<Vec<u8>>,ProfileConfigRevision)> {
        let root=config_root(dir)?;
        let file=open_owned(dir,name)?;
        let bytes=file.as_ref().map(|file|config_bytes_limit(file,limit)).transpose()?;
        let stamp=file.as_ref().zip(bytes.as_ref()).map(|(f,b)|config_stamp(f,b)).transpose()?;
        let again=open_owned(dir,name)?;
        let check=again.as_ref().map(|file|config_bytes_limit(file,limit)).transpose()?;
        let after=again.as_ref().zip(check.as_ref()).map(|(f,b)|config_stamp(f,b)).transpose()?;
        if stamp!=after||config_root(dir)?!=root{return Err(unsafe_path());}
        Ok((bytes,ProfileConfigRevision{root,file:stamp}))
    }
    fn config_snapshot(dir:&File,name:&std::ffi::OsStr)->io::Result<(Option<Vec<u8>>,ProfileConfigRevision)> {
        config_snapshot_limit(dir,name,CONFIG_MAX)
    }
    /// Read only the fixed selected persistent memory target. Never create
    /// storage or disclose another target, and bind its physical revision.
    pub(crate) fn read_reviewed_memory_target(home:&Path,target:crate::curated_memory::Target,limit:usize)
        ->io::Result<(Option<Vec<u8>>,ProfileConfigRevision)>{
        if limit>CONFIG_MAX{return Err(unsafe_path());}
        let path=home.join("memories");
        let dir=strict_state_dir(&path)?;
        let name=match target{crate::curated_memory::Target::Memory=>"MEMORY.md",crate::curated_memory::Target::User=>"USER.md"};
        let result=config_snapshot_limit(&dir,std::ffi::OsStr::new(name),limit)?;
        if config_root(&strict_state_dir(&path)?)?!=result.1.root{return Err(unsafe_path());}
        Ok(result)
    }
    /// Fixed profile prompt source only. No arbitrary path or ambient home.
    pub(crate) fn read_reviewed_profile_soul(home:&Path)->io::Result<(Option<Vec<u8>>,ProfileConfigRevision)> {
        let dir=directory(home,false)?;
        let result=config_snapshot_limit(&dir,std::ffi::OsStr::new("SOUL.md"),8192)?;
        if config_root(&directory(home,false)?)?!=result.1.root{return Err(unsafe_path());}
        Ok(result)
    }
    /// Optional exact private personalities directory and explicit slug. Its
    /// missing state is distinct from an existing directory/missing file.
    pub(crate) fn read_reviewed_profile_personality(home:&Path,slug:&str)
        ->io::Result<Option<(Option<Vec<u8>>,ProfileConfigRevision)>>{
        if slug.is_empty()||slug.len()>64||!slug.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||b==b'-'||b==b'_'){
            return Err(unsafe_path());
        }
        let path=home.join("personalities");
        let dir=match strict_state_dir(&path){Ok(dir)=>dir,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e)};
        let filename=format!("{slug}.md");
        let result=config_snapshot_limit(&dir,std::ffi::OsStr::new(&filename),8192)?;
        if config_root(&strict_state_dir(&path)?)?!=result.1.root{return Err(unsafe_path());}
        Ok(Some(result))
    }
    pub(crate) fn read_reviewed_profile_config(home:&Path)->io::Result<(Option<Vec<u8>>,ProfileConfigRevision)> {
        let dir=directory(home,false)?;
        let result=config_snapshot(&dir,std::ffi::OsStr::new("config.yaml"))?;
        if config_root(&directory(home,false)?)?!=result.1.root{return Err(unsafe_path());}
        Ok(result)
    }
    // Fixed selected .env only. Stat-only proof before an owner reviews the
    // generated HTTPS credential reference. Never read bytes at this stage.
    const HTTPS_ENV_MAX:usize=64*1024;
    #[derive(PartialEq,Eq)]
    pub(crate) struct HttpsEnvIdentity{
        root:(u64,u64),
        file:Option<(u64,u64,u64,i64,i64,i64,i64)>,
    }
    impl HttpsEnvIdentity {
        pub(crate) fn root_identity(&self)->(u64,u64){self.root}
        pub(crate) fn exists(&self)->bool{self.file.is_some()}
        /// Nonsecret physical file identity only. Never hash key contents
        /// into persistent preference metadata or project raw paths.
        pub(crate) fn mode_scope_fingerprint(&self,home:&Path)->Option<String>{
            use sha2::{Digest,Sha256};
            let file=self.file?;
            let encoded=serde_json::to_vec(&(home,self.root,file)).ok()?;
            let mut hash=Sha256::new();hash.update(b"nero-https-chat-mode-env-identity-v1\0");hash.update(encoded);
            Some(format!("sha256:{:x}",hash.finalize()))
        }
    }
    fn env_stat(dir:&File)->io::Result<HttpsEnvIdentity>{
        let root=config_root(dir)?;
        let Some(file)=open_owned(dir,std::ffi::OsStr::new(".env"))?else{return Ok(HttpsEnvIdentity{root,file:None});};
        let meta=checked(&file)?;
        if meta.mode()&0o777!=0o600||meta.len()>HTTPS_ENV_MAX as u64{return Err(unsafe_path());}
        Ok(HttpsEnvIdentity{root,file:Some((meta.dev(),meta.ino(),meta.len(),meta.mtime(),meta.mtime_nsec(),meta.ctime(),meta.ctime_nsec()))})
    }
    // Explicit absence records the owner-private root identity, not a
    // durable absence generation. Cooperating credential writer never
    // removes the entire .env file. A noncooperating same-UID process can
    // create/remove .env between observations; no hostile ABA guarantee.
    pub(crate) fn held_https_env_optional_identity(home:&Path)->io::Result<HttpsEnvIdentity>{
        let before=env_stat(&directory(home,false)?)?;
        let after=env_stat(&directory(home,false)?)?;
        if before!=after{return Err(unsafe_path());}
        Ok(before)
    }
    pub(crate) fn held_https_env_identity(home:&Path)->io::Result<HttpsEnvIdentity>{
        let identity=held_https_env_optional_identity(home)?;
        if !identity.exists(){return Err(unsafe_path());}
        Ok(identity)
    }
    /// Only after exact explicit owner approval. Existing descriptor-relative
    /// reader pins raw bytes and physical revision; no creation or mutation.
    /// Explicit absence is distinct from any existing file or unsafe path.
    pub(crate) fn read_held_https_env_optional(home:&Path,expected:&HttpsEnvIdentity)->io::Result<(Option<Vec<u8>>,ProfileConfigRevision)>{
        let dir=directory(home,false)?;
        if &env_stat(&dir)?!=expected{return Err(unsafe_path());}
        let (bytes,revision)=config_snapshot_limit(&dir,std::ffi::OsStr::new(".env"),HTTPS_ENV_MAX)?;
        let observed=HttpsEnvIdentity{root:revision.root,file:revision.file.as_ref().map(|file|(file.dev,file.ino,file.len,file.mtime,file.mtime_nsec,file.ctime,file.ctime_nsec))};
        if &observed!=expected||held_https_env_optional_identity(home)?!=observed{return Err(unsafe_path());}
        Ok((bytes,revision))
    }
    pub(crate) fn read_held_https_env(home:&Path,expected:&HttpsEnvIdentity)->io::Result<(Vec<u8>,ProfileConfigRevision)>{
        if !expected.exists(){return Err(unsafe_path());}
        let (bytes,revision)=read_held_https_env_optional(home,expected)?;
        Ok((bytes.ok_or_else(unsafe_path)?,revision))
    }
    /// Exact fixed .env guarded CAS, including an explicitly approved absent
    /// file. Same cooperating owner private profile lock as config writer.
    /// Never a generic writable path or arbitrary key-name API.
    pub(crate) fn update_held_https_env_guarded<T>(
        home:&Path,revision:&ProfileConfigRevision,
        edit:impl FnOnce(Option<Vec<u8>>)->io::Result<(Option<Vec<u8>>,T)>,
        before_publish:&dyn Fn()->bool,published:&dyn Fn(u64,u64),
    )->io::Result<T>{
        update_private_file_inner(&home.join(".env"),Some(revision),edit,
            Some(MemoryWriteHooks{limit:HTTPS_ENV_MAX,before_publish,published}))
    }
    pub(crate) fn update_reviewed_profile_config<T>(
        home:&Path,revision:&ProfileConfigRevision,
        edit:impl FnOnce(Option<Vec<u8>>)->io::Result<(Option<Vec<u8>>,T)>
    )->io::Result<T>{
        update_private_file_inner(&home.join("config.yaml"),Some(revision),edit,None)
    }
    /// Exact private config CAS with final synchronous owner admission
    /// and publication notification. No provider call or custom file path.
    pub(crate) fn update_reviewed_profile_config_guarded<T>(
        home:&Path,revision:&ProfileConfigRevision,
        edit:impl FnOnce(Option<Vec<u8>>)->io::Result<(Option<Vec<u8>>,T)>,
        before_publish:&dyn Fn()->bool,published:&dyn Fn(u64,u64),
    )->io::Result<T>{
        update_private_file_inner(&home.join("config.yaml"),Some(revision),edit,
            Some(MemoryWriteHooks{limit:CONFIG_MAX,before_publish,published}))
    }
    struct MemoryWriteHooks<'a>{limit:usize,before_publish:&'a dyn Fn()->bool,published:&'a dyn Fn(u64,u64)}
    /// Only the selected memory target, exact existing private parent, and
    /// immutable physical revision are eligible. Hook is notified only after
    /// successful atomic publication, before cleanup/directory durability.
    pub(crate) fn update_reviewed_memory_target<T>(
        home:&Path,target:crate::curated_memory::Target,revision:&ProfileConfigRevision,limit:usize,
        edit:impl FnOnce(Option<Vec<u8>>)->io::Result<(Option<Vec<u8>>,T)>,
        before_publish:&dyn Fn()->bool,published:&dyn Fn(u64,u64),
    )->io::Result<T>{
        if limit>CONFIG_MAX{return Err(unsafe_path());}
        let dir=home.join("memories");
        if config_root(&strict_state_dir(&dir)?)?!=revision.root{return Err(unsafe_path());}
        let name=match target{crate::curated_memory::Target::Memory=>"MEMORY.md",crate::curated_memory::Target::User=>"USER.md"};
        update_private_file_inner(&dir.join(name),Some(revision),edit,Some(MemoryWriteHooks{limit,before_publish,published}))
    }
    // Strict scheduler data root. The selected profile itself must be
    // private, as well as its cron child. Never chmod an existing path.
    pub fn ensure_private_state_directory(path: &Path) -> io::Result<()> {
        let profile = path.parent().ok_or_else(unsafe_path)?;
        let root = directory(profile, true)?;
        if root.metadata()?.mode() & 0o777 != 0o700 {
            return Err(unsafe_path());
        }
        let dir = directory(path, true)?;
        if dir.metadata()?.mode() & 0o777 != 0o700 {
            return Err(unsafe_path());
        }
        // Publish the child directory durably before any file claim.
        root.sync_all()?;
        Ok(())
    }

    fn strict_state_dir(path: &Path) -> io::Result<File> {
        if !path.is_absolute()
            || !path.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
        {
            return Err(unsafe_path());
        }
        let name = path.file_name().ok_or_else(unsafe_path)?;
        let profile = directory(path.parent().ok_or_else(unsafe_path)?, false)?;
        // Validate the existing profile BEFORE distinguishing a missing child
        // from an unavailable, non-private or incorrectly permissioned one.
        if profile.metadata()?.mode() & 0o777 != 0o700 {
            return Err(unsafe_path());
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let dir = File::from(fs::openat(&profile, name, flags, Mode::empty())?);
        let meta = dir.metadata()?;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o777 != 0o700 {
            return Err(unsafe_path());
        }
        Ok(dir)
    }
    fn strict_state_file(file: &File, limit: usize) -> io::Result<std::fs::Metadata> {
        let meta = checked(file)?;
        if meta.mode() & 0o777 != 0o600 || meta.len() > limit as u64 {
            return Err(unsafe_path());
        }
        Ok(meta)
    }
    /// List existing private state only. A missing directory is an empty
    /// snapshot, never an instruction to create the profile or its child.
    pub fn list_private_state_names(path: &Path, limit: usize) -> io::Result<Vec<String>> {
        let dir = match strict_state_dir(path) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut entries = fs::Dir::read_from(&dir)?;
        let mut names = Vec::new();
        let mut seen = 0usize;
        while let Some(entry) = entries.next() {
            let entry = entry?;
            let name = entry.file_name().to_str().map_err(|_| unsafe_path())?;
            if name == "." || name == ".." { continue; }
            seen += 1;
            if seen > limit { return Err(unsafe_path()); }
            if name.ends_with(".json") { names.push(name.to_owned()); }
        }
        Ok(names)
    }
    pub fn read_private_state_file(path: &Path, limit: usize) -> io::Result<Option<Vec<u8>>> {
        let dir = strict_state_dir(path.parent().ok_or_else(unsafe_path)?)?;
        let name = path.file_name().ok_or_else(unsafe_path)?;
        let Some(file) = open_owned(&dir, name)? else { return Ok(None); };
        strict_state_file(&file, limit)?;
        let mut bytes = Vec::new();
        (&file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > limit { return Err(unsafe_path()); }
        Ok(Some(bytes))
    }
    pub fn write_private_state_file(path: &Path, bytes: &[u8], limit: usize) -> io::Result<()> {
        if bytes.len() > limit { return Err(unsafe_path()); }
        // Reuse the private lock, exclusive temporary inode, sync and
        // atomic checked publication implementation. Refuse unsafe legacy
        // file modes/types before entering the cooperating-writer protocol.
        read_private_state_file(path, limit)?;
        update_private_file(path, |_| Ok((Some(bytes.to_vec()), ())))
    }
    pub fn delete_private_state_file(path: &Path, limit: usize) -> io::Result<()> {
        let dir = strict_state_dir(path.parent().ok_or_else(unsafe_path)?)?;
        let name = path.file_name().ok_or_else(unsafe_path)?;
        let lock = File::from(fs::openat(
            &dir, ".credential-write.lock",
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        checked(&lock)?;
        let _guard = crate::profile_lock::ProfileLock::acquire(lock)?;
        let Some(file) = open_owned(&dir, name)? else { return Ok(()); };
        let original = strict_state_file(&file, limit)?;
        let current = open_owned(&dir, name)?.ok_or_else(unsafe_path)?;
        let current = strict_state_file(&current, limit)?;
        if (original.dev(), original.ino()) != (current.dev(), current.ino()) {
            return Err(unsafe_path());
        }
        fs::unlinkat(&dir, name, AtFlags::empty())?;
        dir.sync_all()?;
        Ok(())
    }

    pub fn ensure_private_directory(path: &Path) -> io::Result<()> {
        directory(path, true).map(drop)
    }
    pub fn read_private_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
        let (dir, name) = parent(path, false)?;
        open_owned(&dir, name)?.as_ref().map(read).transpose()
    }
    pub fn update_private_file<T>(
        path: &Path,
        edit: impl FnOnce(Option<Vec<u8>>) -> io::Result<(Option<Vec<u8>>, T)>,
    ) -> io::Result<T> {
        update_private_file_inner(path,None,edit,None)
    }
    fn update_private_file_inner<T>(
        path: &Path,
        expected: Option<&ProfileConfigRevision>,
        edit: impl FnOnce(Option<Vec<u8>>) -> io::Result<(Option<Vec<u8>>, T)>,
        memory:Option<MemoryWriteHooks<'_>>,
    ) -> io::Result<T> {
        let limit=memory.as_ref().map_or(CONFIG_MAX,|h|h.limit);
        let (dir, name) = parent(path, expected.is_none())?;
        if let Some(revision)=expected{
            if config_root(&dir)?!=revision.root{return Err(unsafe_path());}
        }
        // Cooperating writers use the same stable lock. No unlink of this
        // inode; all sensitive data stays under a private directory fd.
        let lock = File::from(fs::openat(
            &dir,
            ".credential-write.lock",
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        checked(&lock)?;
        let _guard = crate::profile_lock::ProfileLock::acquire(lock)?;
        let old = open_owned(&dir, name)?;
        let old_stamp = old.as_ref().map(checked).transpose()?;
        let input = if let Some(revision)=expected {
            let (bytes,current)=config_snapshot_limit(&dir,name,limit)?;
            if current.root!=revision.root||current.file!=revision.file{return Err(unsafe_path());}
            if old_stamp.as_ref().map(|m|(m.dev(),m.ino()))!=revision.file.as_ref().map(|f|(f.dev,f.ino)){
                return Err(unsafe_path());
            }
            bytes
        }else{old.as_ref().map(read).transpose()?};
        let (output, result) = edit(input)?;
        let Some(output) = output else {
            return Ok(result);
        };
        if output.len() > if expected.is_some(){limit}else{MAX} {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Credential file exceeds size limit",
            ));
        }
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let tmp = format!(
            ".credential-write-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let mut file = File::from(fs::openat(
            &dir,
            tmp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let written = (|| -> io::Result<()> {
            let staged=checked(&file)?;
            file.write_all(&output)?;
            file.sync_all()?;
            if let Some(revision)=expected{
                let (_,current)=config_snapshot_limit(&dir,name,limit)?;
                if current.root!=revision.root||current.file!=revision.file
                    ||config_root(&directory(path.parent().ok_or_else(unsafe_path)?,false)?)?!=revision.root{
                    return Err(unsafe_path());
                }
            }
            match old {
                None => {
                    // Final trusted memory guard after fsync and exact CAS.
                    if memory.as_ref().is_some_and(|h|!std::panic::catch_unwind(std::panic::AssertUnwindSafe(h.before_publish)).unwrap_or(false)){return Err(unsafe_path());}
                    // Atomic no-clobber publication; EEXIST refuses races.
                    fs::linkat(&dir, tmp.as_str(), &dir, name, AtFlags::empty())?;
                    if let Some(h)=&memory{(h.published)(staged.dev(),staged.ino());}
                    fs::unlinkat(&dir, tmp.as_str(), AtFlags::empty())?;
                }
                Some(_old) => {
                    let current = open_owned(&dir, name)?.ok_or_else(unsafe_path)?;
                    let a = old_stamp.as_ref().ok_or_else(unsafe_path)?;
                    let b = checked(&current)?;
                    if a.dev() != b.dev()
                        || a.ino() != b.ino()
                        || a.mtime() != b.mtime()
                        || a.mtime_nsec() != b.mtime_nsec()
                        || a.len() != b.len()
                    {
                        return Err(unsafe_path());
                    }
                    if memory.as_ref().is_some_and(|h|!std::panic::catch_unwind(std::panic::AssertUnwindSafe(h.before_publish)).unwrap_or(false)){return Err(unsafe_path());}
                    fs::renameat(&dir, tmp.as_str(), &dir, name)?;
                    if let Some(h)=&memory{(h.published)(staged.dev(),staged.ino());}
                }
            }
            dir.sync_all()?;
            Ok(())
        })();
        if written.is_err() {
            let _ = fs::unlinkat(&dir, tmp.as_str(), AtFlags::empty());
        }
        written?;
        Ok(result)
    }
}
#[cfg(unix)]
pub(crate) use unix::{HttpsEnvIdentity,held_https_env_identity,read_held_https_env,held_https_env_optional_identity,read_held_https_env_optional,update_held_https_env_guarded};
#[cfg(unix)]
pub(crate) use unix::{ProfileConfigRevision,read_reviewed_profile_config,update_reviewed_profile_config,update_reviewed_profile_config_guarded,read_reviewed_memory_target,update_reviewed_memory_target};
#[cfg(unix)]
pub(crate) use unix::{read_reviewed_profile_soul,read_reviewed_profile_personality};
/// Private digest of the exact loaded config revision for held remembered
/// selection metadata. Includes device/inode/raw bytes and ctime, never raw
/// configuration or credentials. No connection/dispatch authorization.
pub fn selected_context_config_fingerprint(home:&Path,loaded:&crate::GatewayConfig)->Option<[u8;32]>{
    #[cfg(unix)] {
        let(raw,revision)=read_reviewed_profile_config(home).ok()?;
        let config:crate::GatewayConfig=serde_yaml::from_slice(raw.as_deref()?).ok()?;
        if &config!=loaded{return None;}
        crate::validate_config(&config).ok()?;
        if read_reviewed_profile_config(home).ok()?.1!=revision{return None;}
        revision.context_preference_fingerprint(home)
    }
    #[cfg(not(unix))] {let _=(home,loaded);None}
}
#[cfg(unix)]
pub use unix::{ensure_private_directory, read_private_file, update_private_file, ensure_private_state_directory, list_private_state_names, read_private_state_file, write_private_state_file, delete_private_state_file};
#[cfg(not(unix))]
pub fn ensure_private_directory(_path: &Path) -> io::Result<()> {
    Err(unsafe_path())
}
#[cfg(not(unix))]
pub fn read_private_file(_path: &Path) -> io::Result<Option<Vec<u8>>> {
    Err(unsafe_path())
}
#[cfg(not(unix))]
pub fn update_private_file<T>(
    _path: &Path,
    _edit: impl FnOnce(Option<Vec<u8>>) -> io::Result<(Option<Vec<u8>>, T)>,
) -> io::Result<T> {
    Err(unsafe_path())
}
#[cfg(not(unix))]
pub fn ensure_private_state_directory(_: &Path) -> io::Result<()> { Err(unsafe_path()) }
#[cfg(not(unix))]
pub fn list_private_state_names(_: &Path, _: usize) -> io::Result<Vec<String>> { Err(unsafe_path()) }
#[cfg(not(unix))]
pub fn read_private_state_file(_: &Path, _: usize) -> io::Result<Option<Vec<u8>>> { Err(unsafe_path()) }
#[cfg(not(unix))]
pub fn write_private_state_file(_: &Path, _: &[u8], _: usize) -> io::Result<()> { Err(unsafe_path()) }
#[cfg(not(unix))]
pub fn delete_private_state_file(_: &Path, _: usize) -> io::Result<()> { Err(unsafe_path()) }

pub fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    update_private_file(path, |_| Ok((Some(bytes.to_vec()), ())))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    #[test]
    fn private_create_replace_and_reject_unsafe_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("profile");
        let path = home.join("config.yaml");
        write_private_file(&path, b"first").unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&home), 0o700);
        assert_eq!(mode(&path), 0o600);
        write_private_file(&path, b"second").unwrap();
        assert_eq!(read_private_file(&path).unwrap().unwrap(), b"second");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(write_private_file(&path, b"refused").is_err());
        assert_eq!(mode(&path), 0o644);
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let alias = home.join("alias");
        std::fs::hard_link(&path, &alias).unwrap();
        assert!(write_private_file(&path, b"refused").is_err());
        std::fs::remove_file(alias).unwrap();
        let external = temp.path().join("other");
        std::fs::write(&external, b"untouched").unwrap();
        let env = home.join(".env");
        symlink(&external, &env).unwrap();
        assert!(write_private_file(&env, b"refused").is_err());
        assert_eq!(std::fs::read(external).unwrap(), b"untouched");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(write_private_file(&path, b"refused").is_err());
        assert_eq!(mode(&home), 0o755);
    }
    #[test]
    fn private_writer_waits_for_short_lock_contention_without_losing_data() {
        use rustix::fs::{self, FlockOperation, Mode, OFlags};
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("profile");
        let path = home.join(".env");
        write_private_file(&path, b"first").unwrap();
        let lock = fs::open(
            home.join(".credential-write.lock"),
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .unwrap();
        fs::flock(&lock, FlockOperation::LockExclusive).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            fs::flock(&lock, FlockOperation::Unlock).unwrap();
        });
        update_private_file(&path, |old| {
            let mut value = old.unwrap();
            value.extend_from_slice(b" second");
            Ok((Some(value), ()))
        })
        .unwrap();
        release.join().unwrap();
        assert_eq!(read_private_file(&path).unwrap().unwrap(), b"first second");
    }
    #[test]
    fn refuses_parent_symlink_and_preexisting_lock_symlink() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("profile");
        ensure_private_directory(&home).unwrap();
        let outside = temp.path().join("outside");
        symlink(&home, &outside).unwrap();
        assert!(write_private_file(&outside.join(".env"), b"no").is_err());
        assert!(!home.join(".env").exists());
        let other = temp.path().join("other");
        std::fs::write(&other, b"untouched").unwrap();
        symlink(&other, home.join(".credential-write.lock")).unwrap();
        assert!(write_private_file(&home.join(".env"), b"no").is_err());
        assert_eq!(std::fs::read(other).unwrap(), b"untouched");
    }
}

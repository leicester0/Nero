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
        let (dir, name) = parent(path, true)?;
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
        let input = old.as_ref().map(read).transpose()?;
        let (output, result) = edit(input)?;
        let Some(output) = output else {
            return Ok(result);
        };
        if output.len() > MAX {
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
            checked(&file)?;
            file.write_all(&output)?;
            file.sync_all()?;
            match old {
                None => {
                    // Atomic no-clobber publication; EEXIST refuses races.
                    fs::linkat(&dir, tmp.as_str(), &dir, name, AtFlags::empty())?;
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
                    fs::renameat(&dir, tmp.as_str(), &dir, name)?;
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
pub use unix::{ensure_private_directory, read_private_file, update_private_file};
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

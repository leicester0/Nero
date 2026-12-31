//! Shared exclusive profile cron/gateway lease. The actual stable
//! `gateway.lock` inode is the authority, not a PID/status probe. Independent
//! schedulers may acquire it for one local CRUD operation; the gateway holds
//! it for its full process lifetime. Never unlink or chmod an unsafe lock.
use crate::scheduler::CronError;
use std::path::{Path, PathBuf};

fn unavailable() -> CronError {
    CronError::Scheduler(
        "Private cron/gateway owner lease unavailable; review profile permissions".into(),
    )
}
fn occupied() -> CronError {
    CronError::OwnerBusy
}

#[cfg(unix)]
mod unix {
    use super::*;
    use rustix::fs::{self, FlockOperation, Mode, OFlags};
    use std::{fs::File, os::unix::fs::MetadataExt, path::Component};

    const LOCK: &str = "gateway.lock";
    fn profile_dir(home: &Path, create: bool) -> Result<File, CronError> {
        if !home.is_absolute()
            || home.parent().is_none()
            || home.as_os_str() != home.components().collect::<PathBuf>().as_os_str()
            || home
                .components()
                .any(|part| !matches!(part, Component::RootDir | Component::Normal(_)))
        {
            return Err(unavailable());
        }
        if create {
            nero_config::private_file::ensure_private_directory(home).map_err(|_| unavailable())?;
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut fd = fs::open("/", flags, Mode::empty()).map_err(|_| unavailable())?;
        for part in home.components() {
            if let Component::Normal(name) = part {
                fd = fs::openat(&fd, name, flags, Mode::empty()).map_err(|_| unavailable())?;
            }
        }
        let dir = File::from(fd);
        let m = dir.metadata().map_err(|_| unavailable())?;
        if !m.is_dir()
            || m.uid() != rustix::process::geteuid().as_raw()
            || m.mode() & 0o7777 != 0o700
        {
            return Err(unavailable());
        }
        Ok(dir)
    }
    fn open_lock(dir: &File, create: bool) -> Result<Option<File>, CronError> {
        let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let flags = if create {
            flags | OFlags::CREATE
        } else {
            flags
        };
        let fd = match fs::openat(dir, LOCK, flags, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) if !create => return Ok(None),
            Err(_) => return Err(unavailable()),
        };
        let file = File::from(fd);
        let m = file.metadata().map_err(|_| unavailable())?;
        if !m.is_file()
            || m.nlink() != 1
            || m.uid() != rustix::process::geteuid().as_raw()
            || m.mode() & 0o7777 != 0o600
        {
            return Err(unavailable());
        }
        Ok(Some(file))
    }
    fn identity(file: &File) -> Result<(u64, u64), CronError> {
        let m = file.metadata().map_err(|_| unavailable())?;
        Ok((m.dev(), m.ino()))
    }
    fn try_lock(file: &File) -> Result<bool, CronError> {
        match fs::flock(file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(true),
            Err(e) if e == rustix::io::Errno::AGAIN || e == rustix::io::Errno::WOULDBLOCK => {
                Ok(false)
            }
            Err(_) => Err(unavailable()),
        }
    }

    pub struct ProfileCronLease {
        home: PathBuf,
        dir: File,
        lock: File,
    }
    impl ProfileCronLease {
        /// Acquires the exact stable gateway owner lock or fails before any
        /// durable cron job is read for mutation. No status-then-act race.
        pub fn acquire(home: &Path) -> Result<Self, CronError> {
            let dir = profile_dir(home, true)?;
            let lock = open_lock(&dir, true)?.ok_or_else(unavailable)?;
            if !try_lock(&lock)? {
                return Err(occupied());
            }
            let this = Self {
                home: home.into(),
                dir,
                lock,
            };
            this.verify()?;
            Ok(this)
        }
        pub fn home(&self) -> &Path {
            &self.home
        }

        /// Verify that the selected profile and stable path still identify
        /// the held descriptor. Reject a replacement instead of accepting a
        /// new lock inode, even if the replacement is owner-private.
        pub fn verify(&self) -> Result<(), CronError> {
            let current = profile_dir(&self.home, false)?;
            let file = open_lock(&current, false)?.ok_or_else(unavailable)?;
            if identity(&current)? != identity(&self.dir)?
                || identity(&file)? != identity(&self.lock)?
            {
                return Err(unavailable());
            }
            Ok(())
        }

        /// Probe for status only, never create a profile/lock or authorize a
        /// later mutation. A mutation still must acquire its own descriptor.
        pub fn held(home: &Path) -> Result<bool, CronError> {
            match std::fs::symlink_metadata(home) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                _ => (),
            }
            let dir = profile_dir(home, false)?;
            let Some(lock) = open_lock(&dir, false)? else {
                return Ok(false);
            };
            if !try_lock(&lock)? {
                return Ok(true);
            }
            fs::flock(&lock, FlockOperation::NonBlockingUnlock).map_err(|_| unavailable())?;
            Ok(false)
        }
    }
    impl Drop for ProfileCronLease {
        fn drop(&mut self) {
            // Explicit unlock, including if fork temporarily inherited the
            // open file description. Never delete the stable lock path.
            let _ = fs::flock(&self.lock, FlockOperation::NonBlockingUnlock);
        }
    }
}
#[cfg(unix)]
pub use unix::ProfileCronLease;
#[cfg(not(unix))]
pub struct ProfileCronLease {
    _private: (),
}
#[cfg(not(unix))]
impl ProfileCronLease {
    pub fn acquire(_: &Path) -> Result<Self, CronError> {
        Err(unavailable())
    }
    pub fn home(&self) -> &Path {
        unreachable!()
    }
    pub fn verify(&self) -> Result<(), CronError> {
        Err(unavailable())
    }
    pub fn held(_: &Path) -> Result<bool, CronError> {
        Err(unavailable())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
    };
    #[test]
    fn single_stable_private_lock_refuses_other_owner_and_remains_after_release() {
        let home = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let other = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let lease = ProfileCronLease::acquire(home.path()).unwrap();
        assert!(ProfileCronLease::held(home.path()).unwrap());
        assert!(matches!(
            ProfileCronLease::acquire(home.path()),
            Err(CronError::OwnerBusy)
        ));
        assert!(ProfileCronLease::acquire(other.path()).is_ok());
        lease.verify().unwrap();
        drop(lease);
        assert!(home.path().join("gateway.lock").exists());
        assert!(!ProfileCronLease::held(home.path()).unwrap());
        assert!(ProfileCronLease::acquire(home.path()).is_ok());
    }
    #[test]
    fn unsafe_profile_and_lock_aliases_fail_without_modification() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("profile");
        fs::create_dir(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ProfileCronLease::acquire(&home).is_err());
        assert_eq!(
            fs::metadata(&home).unwrap().permissions().mode() & 0o777,
            0o755
        );
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let outside = tmp.path().join("outside");
        fs::write(&outside, b"fixture").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
        let lock = home.join("gateway.lock");
        symlink(&outside, &lock).unwrap();
        assert!(ProfileCronLease::acquire(&home).is_err());
        fs::remove_file(&lock).unwrap();
        fs::hard_link(&outside, &lock).unwrap();
        assert!(ProfileCronLease::acquire(&home).is_err());
        assert_eq!(fs::read(outside).unwrap(), b"fixture");
    }
}

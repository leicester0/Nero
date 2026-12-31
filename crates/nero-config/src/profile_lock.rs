//! Bounded lock acquisition for already-validated stable owner-only lock files.
//! `flock` belongs to the open file description: a concurrent fork can inherit
//! the descriptor temporarily even with CLOEXEC, delaying release on close.
//! Explicit LOCK_UN releases it before the guard's file closes. No unlink,
//! chmod, or lock-file recreation occurs here.
#![cfg(unix)]
use rustix::{
    fs::{self, FlockOperation},
    io::Errno,
};
use std::{
    fs::File,
    io,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_millis(750);
const POLL: Duration = Duration::from_millis(10);

pub(crate) struct ProfileLock {
    file: File,
}
impl ProfileLock {
    pub(crate) fn acquire(file: File) -> io::Result<Self> {
        Self::acquire_with_deadline(file, WAIT)
    }
    fn acquire_with_deadline(file: File, timeout: Duration) -> io::Result<Self> {
        let start = Instant::now();
        loop {
            match fs::flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(Self { file }),
                Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK || e == Errno::INTR => {
                    let remaining = timeout.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        return Err(io::Error::from(e));
                    }
                    std::thread::sleep(POLL.min(remaining));
                    if start.elapsed() >= timeout {
                        return Err(io::Error::from(e));
                    }
                }
                Err(e) => return Err(io::Error::from(e)),
            }
        }
    }
}
impl Drop for ProfileLock {
    fn drop(&mut self) {
        let start = Instant::now();
        loop {
            match fs::flock(&self.file, FlockOperation::NonBlockingUnlock) {
                Err(Errno::INTR) if start.elapsed() < WAIT => continue,
                _ => break,
            }
        }
        // Even an unlock failure closes our descriptor; no stale-lock deletion.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
    fn open(path: &std::path::Path) -> File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .open(path)
            .unwrap()
    }
    #[test]
    fn explicit_unlock_releases_shared_open_description_even_if_clone_remains() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("stable.lock");
        let file = open(&path);
        // dup models a transient inherited descriptor sharing the same open
        // file description: dropping the original alone would not unlock.
        let inherited = file.try_clone().unwrap();
        let guard = ProfileLock::acquire(file).unwrap();
        let contender = open(&path);
        assert!(
            matches!(fs::flock(&contender,FlockOperation::NonBlockingLockExclusive), Err(e) if e == Errno::WOULDBLOCK || e == Errno::AGAIN)
        );
        drop(guard);
        let next =
            ProfileLock::acquire_with_deadline(contender, Duration::from_millis(50)).unwrap();
        drop(next);
        // Its continued lifetime cannot keep the original guard's lock held.
        assert!(inherited.metadata().is_ok());
    }
    #[test]
    fn retries_brief_contention_and_fails_at_bounded_deadline() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("stable.lock");
        let guard = ProfileLock::acquire(open(&path)).unwrap();
        let started = Instant::now();
        let timeout = ProfileLock::acquire_with_deadline(open(&path), Duration::from_millis(40));
        assert!(timeout.is_err());
        assert!(started.elapsed() >= Duration::from_millis(40));
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(guard);
        });
        let next = ProfileLock::acquire(open(&path)).unwrap();
        release.join().unwrap();
        drop(next);
    }
}

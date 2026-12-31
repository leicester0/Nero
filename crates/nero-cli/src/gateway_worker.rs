//! Native gateway cron/webhook sidecar. Messaging adapters are deliberately
//! not claimed here. This worker uses a profile-owned process lease and
//! starts only already-registered persisted cron jobs and local receivers.
use nero_agent::{
    agent_builder::{build_provider, parse_model_string},
    agent_loop::ToolRegistry,
};
use nero_cli::webhook_delivery::LocalWebhookReceivers;
use nero_config::GatewayConfig;
use nero_core::AgentError;
use nero_cron::{CronRunner, CronScheduler, FileJobPersistence};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[cfg(unix)]
mod lease {
    use super::*;
    use std::fs::{self, File, OpenOptions};
    use std::io::Write;
    use std::os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    };

    const LOCK_NAME: &str = "gateway.lock";
    const PID_NAME: &str = "gateway.pid";
    const CONTROL_NAME: &str = "gateway.control";

    fn io_error(_: std::io::Error) -> AgentError {
        AgentError::Io("Gateway state lease operation failed".into())
    }

    fn secure_owner(metadata: &fs::Metadata) -> bool {
        metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o022 == 0
    }

    fn prepare_home(home: &Path) -> Result<(), AgentError> {
        fs::create_dir_all(home).map_err(io_error)?;
        let m = fs::symlink_metadata(home).map_err(io_error)?;
        if !m.is_dir() || m.file_type().is_symlink() || !secure_owner(&m) {
            return Err(AgentError::Config("Gateway state directory must be owned, not symlinked, and not group/world-writable".into()));
        }
        Ok(())
    }

    fn open_lock(home: &Path) -> Result<File, AgentError> {
        prepare_home(home)?;
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(home.join(LOCK_NAME))
            .map_err(io_error)?;
        let m = f.metadata().map_err(io_error)?;
        if !m.is_file() || !secure_owner(&m) {
            return Err(AgentError::Config(
                "Gateway lock has unsafe ownership/type".into(),
            ));
        }
        Ok(f)
    }

    fn try_lock(f: &File) -> Result<bool, AgentError> {
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::WouldBlock {
            Ok(false)
        } else {
            Err(io_error(err))
        }
    }

    /// Read small owned regular state only. Reject symlinks and avoid
    /// unbounded allocations when a path is not one of our state files.
    fn read_owned(path: &Path) -> Result<Option<String>, AgentError> {
        let f = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(e)),
        };
        let m = f.metadata().map_err(io_error)?;
        if !m.is_file() || !secure_owner(&m) || m.len() > 128 {
            return Err(AgentError::Config("Unsafe gateway state file".into()));
        }
        use std::io::Read;
        let mut buf = String::new();
        f.take(129).read_to_string(&mut buf).map_err(io_error)?;
        if buf.len() > 128 {
            return Err(AgentError::Config("Oversized gateway state file".into()));
        }
        Ok(Some(buf.trim().to_owned()))
    }

    fn create_owned(path: &Path, text: &str) -> Result<(), AgentError> {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(io_error)?;
        f.write_all(text.as_bytes()).map_err(io_error)?;
        f.sync_all().map_err(io_error)
    }

    fn remove_matching(path: &Path, expected: &str) {
        if read_owned(path).ok().flatten().as_deref() == Some(expected) {
            let _ = fs::remove_file(path);
        }
    }

    fn process_alive(pid: u32) -> bool {
        pid > 0
            && pid <= i32::MAX as u32
            && (unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
    }

    fn stop_path(home: &Path, token: &str) -> PathBuf {
        home.join(format!("gateway.stop.{token}"))
    }

    pub struct GatewayLease {
        // The descriptor remains locked for the process lifetime; never
        // unlink the lock file (which could create a second lock inode).
        _lock: File,
        home: PathBuf,
        token: String,
        pid: String,
    }

    impl GatewayLease {
        pub fn acquire(home: &Path) -> Result<Self, AgentError> {
            let lock = open_lock(home)?;
            if !try_lock(&lock)? {
                return Err(AgentError::Config(
                    "Gateway worker is already running or its state lease is held.".into(),
                ));
            }

            // Handle a stale PID only when no worker owns the lease and
            // the state files are regular/owned. Never signal any PID read
            // from a mutable file.
            let pid_path = home.join(PID_NAME);
            if let Some(old) = read_owned(&pid_path)? {
                let old_pid = old
                    .parse::<u32>()
                    .ok()
                    .filter(|p| *p > 0 && *p <= i32::MAX as u32)
                    .ok_or_else(|| {
                        AgentError::Config(
                            "Invalid existing gateway PID; inspect it manually.".into(),
                        )
                    })?;
                if process_alive(old_pid) {
                    return Err(AgentError::Config(
                        "Existing gateway PID belongs to a live process; refusing to replace it."
                            .into(),
                    ));
                }
                remove_matching(&pid_path, &old);
            }
            let control_path = home.join(CONTROL_NAME);
            if let Some(old) = read_owned(&control_path)? {
                if uuid::Uuid::parse_str(&old).is_err() {
                    return Err(AgentError::Config(
                        "Invalid existing gateway control file".into(),
                    ));
                }
                remove_matching(&control_path, &old);
                remove_matching(&stop_path(home, &old), &old);
            }

            let token = uuid::Uuid::new_v4().to_string();
            let pid = std::process::id().to_string();
            create_owned(&control_path, &token)?;
            Ok(Self {
                _lock: lock,
                home: home.to_owned(),
                token,
                pid,
            })
        }

        pub fn publish_ready(&self) -> Result<(), AgentError> {
            // A PID file denotes an already validated, signal-ready worker.
            create_owned(&self.home.join(PID_NAME), &self.pid)
        }

        pub fn stop_requested(&self) -> bool {
            read_owned(&stop_path(&self.home, &self.token))
                .ok()
                .flatten()
                .as_deref()
                == Some(&self.token)
        }
    }

    impl Drop for GatewayLease {
        fn drop(&mut self) {
            remove_matching(&self.home.join(PID_NAME), &self.pid);
            remove_matching(&self.home.join(CONTROL_NAME), &self.token);
            remove_matching(&stop_path(&self.home, &self.token), &self.token);
        }
    }

    /// Check the real lease, not the PID alone. No signal is sent by status.
    pub fn status(home: &Path) -> Result<Option<u32>, AgentError> {
        if !home.join(LOCK_NAME).exists() {
            return Ok(None);
        }
        let lock = open_lock(home)?;
        if try_lock(&lock)? {
            return Ok(None);
        }
        Ok(read_owned(&home.join(PID_NAME))?
            .and_then(|p| p.parse().ok())
            .filter(|pid| process_alive(*pid)))
    }

    /// Cooperative shutdown scoped to the current random control token.
    /// Protects an unrelated/reused PID: a mutable PID file is not authority
    /// to signal or delete any other process.
    pub fn request_stop(home: &Path) -> Result<bool, AgentError> {
        if status(home)?.is_none() {
            return Ok(false);
        }
        let token = read_owned(&home.join(CONTROL_NAME))?
            .ok_or_else(|| AgentError::Config("Gateway control file unavailable".into()))?;
        if uuid::Uuid::parse_str(&token).is_err() {
            return Err(AgentError::Config("Invalid gateway control file".into()));
        }
        let path = stop_path(home, &token);
        if read_owned(&path)?.as_deref() != Some(&token) {
            create_owned(&path, &token)?;
        }
        Ok(true)
    }
}

#[cfg(unix)]
pub use lease::{request_stop, status};

#[cfg(not(unix))]
pub fn status(_home: &Path) -> Result<Option<u32>, AgentError> {
    Err(AgentError::Config(
        "Native gateway process leases are not implemented on this platform".into(),
    ))
}

#[cfg(not(unix))]
pub fn request_stop(_home: &Path) -> Result<bool, AgentError> {
    Err(AgentError::Config(
        "Native gateway process leases are not implemented on this platform".into(),
    ))
}

#[cfg(unix)]
pub async fn run(home: PathBuf, config: GatewayConfig) -> Result<(), AgentError> {
    let lease = lease::GatewayLease::acquire(&home)?;
    // Validate and freeze receivers before readiness. The worker is local-only:
    // a stale or tampered registry cannot cause an unverified outgoing request.
    let receivers = LocalWebhookReceivers::load(&home.join("webhooks.json"))?;
    let model = config.model.as_deref().unwrap_or("openai:gpt-4o-mini");
    let (provider_name, model_name) = parse_model_string(model);
    let provider = build_provider(&config, model);
    let runner = Arc::new(
        CronRunner::new(provider, Arc::new(ToolRegistry::new()))
            .with_bound_model(provider_name, model_name),
    );
    let persistence = Arc::new(FileJobPersistence::with_dir(home.join("cron")));
    let mut scheduler = CronScheduler::new(persistence, runner);
    scheduler
        .load_persisted_jobs()
        .await
        .map_err(|e| AgentError::Config(e.to_string()))?;
    let (tx, mut rx) = tokio::sync::broadcast::channel(64);
    scheduler.set_completion_broadcast(tx);

    // Install signal handlers before publishing readiness.
    use tokio::signal::unix::{signal, SignalKind};
    let mut interrupt = signal(SignalKind::interrupt())
        .map_err(|_| AgentError::Io("Could not install gateway interrupt handler".into()))?;
    let mut terminate = signal(SignalKind::terminate())
        .map_err(|_| AgentError::Io("Could not install gateway terminate handler".into()))?;
    // Publish only after configuration, state and signal handlers are set;
    // no due job may execute if creating our owned PID receipt failed.
    lease.publish_ready()?;
    scheduler.start().await;
    println!("Nero gateway cron worker running; registered local webhook receivers enabled. Messaging adapters are not connected.");

    let delivery = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let _ = receivers.deliver(&event).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    tracing::warn!("Cron webhook queue lagged; delivery is best effort.")
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let mut stop_poll = tokio::time::interval(Duration::from_millis(200));
    loop {
        tokio::select! {
            _ = interrupt.recv() => break,
            _ = terminate.recv() => break,
            _ = stop_poll.tick() => if lease.stop_requested() { break; },
        }
    }
    scheduler.stop().await;
    delivery.abort();
    let _ = delivery.await;
    // Lease drop removes only this worker's owner-matched state.
    Ok(())
}

#[cfg(not(unix))]
pub async fn run(_home: PathBuf, _config: GatewayConfig) -> Result<(), AgentError> {
    Err(AgentError::Config(
        "Native gateway process leases are not implemented on this platform".into(),
    ))
}

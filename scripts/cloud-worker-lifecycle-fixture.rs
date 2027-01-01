//! Actual bounded **synthetic process** acceptance. This standalone executable
//! launches only itself with fixed child roles, no shell, arbitrary commands,
//! source paths, network, provider, credentials, engine or user profile.
//! Separate owner-private working directories are NOT a security sandbox.
//! This does not authorize or attest real employee worker execution.
#[cfg(not(target_os = "linux"))]
compile_error!("Cloud synthetic worker lifecycle fixture requires Linux");

use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CAP: usize = 4 * 1024;
const READY_TIMEOUT: Duration = Duration::from_secs(5);
const RUN_TIMEOUT: Duration = Duration::from_secs(5);
const HELD_TIMEOUT: Duration = Duration::from_millis(150);
const POLL: Duration = Duration::from_millis(5);
const MARKER: &str = "marker.txt";
const RELEASE: &[u8] = b"release\n";
const ROOT_PREFIX: &str = "nero-worker-lifecycle-";
// Linux O_NOFOLLOW and O_NONBLOCK; fixed cloud-only executable avoids
// opening a substituted link or blocking on a substituted special file.
const NOFOLLOW_NONBLOCK: i32 = 0o400000 | 0o4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    A,
    B,
}
impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::A => "worker-a",
            Self::B => "worker-b",
        }
    }
    fn ready(self) -> &'static [u8] {
        match self {
            Self::A => b"ready-a\n",
            Self::B => b"ready-b\n",
        }
    }
    fn result(self) -> &'static [u8] {
        match self {
            Self::A => b"result-a\n",
            Self::B => b"result-b\n",
        }
    }
    fn marker(self) -> &'static [u8] {
        match self {
            Self::A => b"synthetic-role-a\n",
            Self::B => b"synthetic-role-b\n",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    Success,
    Cancel,
    Timeout,
    OverflowStdout,
    OverflowStderr,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Completed,
    Cancelled,
    TimedOut,
    OutputCap,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::other(message)
}

#[derive(Clone, Copy)]
struct Identity {
    dev: u64,
    ino: u64,
    uid: u32,
}
impl Identity {
    fn dir(path: &Path) -> io::Result<Self> {
        let m = fs::symlink_metadata(path)?;
        if !m.is_dir() || m.mode() & 0o777 != 0o700 {
            return Err(invalid("not private fixture directory"));
        }
        Ok(Self {
            dev: m.dev(),
            ino: m.ino(),
            uid: m.uid(),
        })
    }
    fn matches(self, path: &Path) -> bool {
        Self::dir(path).is_ok_and(|m| (m.dev, m.ino, m.uid) == (self.dev, self.ino, self.uid))
    }
}
struct Workspace {
    root: PathBuf,
    identity: Identity,
    workers: Vec<(Role, PathBuf, Identity)>,
}
impl Workspace {
    fn new() -> io::Result<Self> {
        let temp = fs::canonicalize("/tmp")?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| invalid("clock unavailable"))?
            .as_nanos();
        for attempt in 0..16 {
            let path = temp.join(format!(
                "{ROOT_PREFIX}{}-{nonce}-{attempt}",
                std::process::id()
            ));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    let identity = Identity::dir(&path)?;
                    let mut workspace = Self {
                        root: path,
                        identity,
                        workers: vec![],
                    };
                    for role in [Role::A, Role::B] {
                        let dir = workspace.root.join(role.name());
                        DirBuilder::new().mode(0o700).create(&dir)?;
                        let id = Identity::dir(&dir)?;
                        if id.uid != identity.uid || id.dev != identity.dev {
                            return Err(invalid("wrong fixture directory ownership"));
                        }
                        workspace.workers.push((role, dir, id));
                    }
                    return Ok(workspace);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(invalid("could not create exclusive fixture root"))
    }
    fn worker(&self, role: Role) -> &Path {
        &self
            .workers
            .iter()
            .find(|(r, _, _)| *r == role)
            .expect("fixed role")
            .1
    }
    fn marker_ok(&self, role: Role) -> io::Result<bool> {
        let (_, dir, id) = self
            .workers
            .iter()
            .find(|(r, _, _)| *r == role)
            .expect("fixed role");
        if !self.identity.matches(&self.root) || !id.matches(dir) {
            return Err(invalid("fixture workspace changed"));
        }
        let path = dir.join(MARKER);
        let m = fs::symlink_metadata(&path)?;
        if !m.is_file()
            || m.uid() != id.uid
            || m.dev() != id.dev
            || m.nlink() != 1
            || m.mode() & 0o777 != 0o600
            || m.len() != role.marker().len() as u64
        {
            return Ok(false);
        }
        // Only the expected newly created bounded fixture marker. No user data.
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(NOFOLLOW_NONBLOCK)
            .open(&path)?;
        let opened = f.metadata()?;
        if !opened.is_file()
            || (
                opened.dev(),
                opened.ino(),
                opened.uid(),
                opened.nlink(),
                opened.mode(),
                opened.len(),
            ) != (m.dev(), m.ino(), m.uid(), m.nlink(), m.mode(), m.len())
        {
            return Ok(false);
        }
        let mut bytes = Vec::new();
        (&f).take(64).read_to_end(&mut bytes)?;
        let after = f.metadata()?;
        let linked = fs::symlink_metadata(&path)?;
        Ok(bytes == role.marker()
            && after.dev() == opened.dev()
            && after.ino() == opened.ino()
            && after.ctime() == opened.ctime()
            && after.ctime_nsec() == opened.ctime_nsec()
            && linked.dev() == opened.dev()
            && linked.ino() == opened.ino()
            && linked.nlink() == 1)
    }
    fn cleanup(&self) -> bool {
        if !self.identity.matches(&self.root) {
            return false;
        }
        // Before changing anything, verify every immediate owned directory
        // and refuse even one unexpected entry. Scope is the generated root
        // only, no recursive traversal or broad cleanup.
        let Ok(rows) = fs::read_dir(&self.root) else {
            return false;
        };
        let mut count = 0;
        for row in rows {
            let Ok(row) = row else {
                return false;
            };
            count += 1;
            if count > self.workers.len()
                || !self
                    .workers
                    .iter()
                    .any(|(_, dir, id)| row.path() == *dir && id.matches(dir))
            {
                return false;
            }
        }
        if count != self.workers.len() {
            return false;
        }
        let mut marked = Vec::new();
        for (role, dir, id) in &self.workers {
            if !id.matches(dir) {
                return false;
            }
            let Ok(rows) = fs::read_dir(dir) else {
                return false;
            };
            for row in rows {
                let Ok(row) = row else {
                    return false;
                };
                if row.file_name() != MARKER
                    || !self.marker_ok(*role).unwrap_or(false)
                    || marked.contains(role)
                {
                    return false;
                }
                marked.push(*role);
            }
        }
        for (role, dir, id) in &self.workers {
            if !id.matches(dir) {
                return false;
            }
            if marked.contains(role) {
                if !self.marker_ok(*role).unwrap_or(false)
                    || fs::remove_file(dir.join(MARKER)).is_err()
                {
                    return false;
                }
            }
            if fs::remove_dir(dir).is_err() {
                return false;
            }
        }
        fs::remove_dir(&self.root).is_ok()
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.root).is_ok() {
            let _ = self.cleanup();
        }
    }
}

#[derive(Default)]
struct Capture {
    data: Vec<u8>,
    overflow: bool,
    read_error: bool,
}
type SharedCapture = Arc<Mutex<Capture>>;
fn bounded_reader(
    mut reader: impl Read + Send + 'static,
    shared: SharedCapture,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().spawn(move || {
        let mut buf = [0u8; 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut c = shared.lock().unwrap();
                    let remaining = CAP - c.data.len();
                    c.data.extend_from_slice(&buf[..n.min(remaining)]);
                    if n > remaining {
                        c.overflow = true;
                    }
                    // Drain the fixed child pipe without retaining extra bytes.
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    shared.lock().unwrap().read_error = true;
                    break;
                }
            }
        }
    })
}

struct Worker {
    role: Role,
    child: Child,
    out: SharedCapture,
    err: SharedCapture,
    readers: Vec<JoinHandle<()>>,
    reaped: bool,
    forced_stop: bool,
}
impl Worker {
    fn start(role: Role, scenario: Scenario, dir: &Path) -> io::Result<Self> {
        // Executable, role, mode and working directory are selected only here
        // from our own fixture, not supplied by a user or by an agent.
        let mode = match (scenario, role) {
            (Scenario::OverflowStdout, Role::A) => "overflow-stdout",
            (Scenario::OverflowStderr, Role::A) => "overflow-stderr",
            _ => "normal",
        };
        let child = Command::new(std::env::current_exe()?)
            .args(["--internal-fixture-child", role.name(), mode])
            .env_clear()
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut worker = Self {
            role,
            child,
            out: Arc::new(Mutex::new(Capture::default())),
            err: Arc::new(Mutex::new(Capture::default())),
            readers: vec![],
            reaped: false,
            forced_stop: false,
        };
        let stdout = worker
            .child
            .stdout
            .take()
            .ok_or_else(|| invalid("missing fixture stdout"))?;
        let stderr = worker
            .child
            .stderr
            .take()
            .ok_or_else(|| invalid("missing fixture stderr"))?;
        // A reader thread creation error drops the already-owned worker,
        // killing/reaping the exact child instead of leaving it detached.
        worker
            .readers
            .push(bounded_reader(stdout, worker.out.clone())?);
        worker
            .readers
            .push(bounded_reader(stderr, worker.err.clone())?);
        Ok(worker)
    }
    fn ready(&self) -> bool {
        self.out.lock().unwrap().data.as_slice() == self.role.ready()
    }
    fn overflow(&self) -> bool {
        self.out.lock().unwrap().overflow || self.err.lock().unwrap().overflow
    }
    fn reader_error(&self) -> bool {
        self.out.lock().unwrap().read_error || self.err.lock().unwrap().read_error
    }
    fn release(&mut self) -> io::Result<()> {
        let pipe = self
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| invalid("missing fixture stdin"))?;
        pipe.write_all(RELEASE)
    }
    fn finish(&mut self, kill: bool) -> io::Result<bool> {
        if self.reaped {
            return Ok(true);
        }
        if kill {
            if self.child.try_wait()?.is_none() {
                // Exact child handle only; keep the barrier pipe alive until
                // the kill request so EOF isn't mistaken for forced stop.
                self.child.kill()?;
                self.forced_stop = true;
            }
            self.child.stdin.take();
        }
        let status = self.child.wait()?;
        self.reaped = true;
        for t in self.readers.drain(..) {
            t.join()
                .map_err(|_| invalid("fixture pipe reader failed"))?;
        }
        Ok(status.success())
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if !self.reaped {
            self.child.stdin.take();
            let _ = self.child.kill();
            let _ = self.child.wait();
            for t in self.readers.drain(..) {
                let _ = t.join();
            }
        }
    }
}

// Only the same fixed parent executable may invoke the private child mode.
// Inspect our own process and the immediate parent's executable identity,
// never environment values, arbitrary process IDs, or process file contents.
fn fixture_parent_matches(root: &Path) -> io::Result<bool> {
    let status = fs::read_to_string("/proc/self/status")?;
    let pid = status
        .lines()
        .find_map(|line| line.strip_prefix("PPid:"))
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|p| *p > 1)
        .ok_or_else(|| invalid("fixture parent identity unavailable"))?;
    let Some(name) = root.file_name().and_then(|n| n.to_str()) else {
        return Ok(false);
    };
    let prefix = format!("{ROOT_PREFIX}{pid}-");
    let Some(suffix) = name.strip_prefix(&prefix) else {
        return Ok(false);
    };
    let Some((nonce, attempt)) = suffix.split_once('-') else {
        return Ok(false);
    };
    if nonce.is_empty()
        || !nonce.bytes().all(|b| b.is_ascii_digit())
        || !attempt.parse::<u32>().is_ok_and(|n| n < 16)
        || root.parent() != Some(fs::canonicalize("/tmp")?.as_path())
    {
        return Ok(false);
    }
    let own = fs::metadata("/proc/self/exe")?;
    let supervisor = fs::metadata(format!("/proc/{pid}/exe"))?;
    Ok((own.dev(), own.ino()) == (supervisor.dev(), supervisor.ino()))
}

fn child(role: Role, mode: &str) -> io::Result<()> {
    // Direct invocation is not an execution surface: fixed protocol, private
    // generated fixture path and no caller-supplied filename/content.
    let cwd = std::env::current_dir()?;
    let parent = cwd
        .parent()
        .ok_or_else(|| invalid("missing fixture root"))?;
    if cwd.file_name().and_then(|n| n.to_str()) != Some(role.name())
        || !fixture_parent_matches(parent)?
        || Identity::dir(&cwd)?.uid != Identity::dir(parent)?.uid
        || std::env::vars_os().next().is_some()
    {
        return Err(invalid("invalid fixed child fixture context"));
    }
    let mut out = io::stdout().lock();
    out.write_all(role.ready())?;
    out.flush()?;
    let mut message = [0u8; 8];
    io::stdin().lock().read_exact(&mut message)?;
    if message != RELEASE {
        return Err(invalid("invalid fixed child release"));
    }
    if mode != "normal" {
        // Fixed harmless excess per stream, deliberately bounded; never
        // arbitrary spam. Wait on the still-owned pipe for actual forced
        // stop; if the supervisor dies, EOF terminates the fixed child.
        if mode == "overflow-stdout" {
            out.write_all(&[b'x'; CAP + 256])?;
            out.flush()?;
        } else {
            let mut err = io::stderr().lock();
            err.write_all(&[b'x'; CAP + 256])?;
            err.flush()?;
        }
        let mut stop = [0u8; 1];
        io::stdin().lock().read_exact(&mut stop)?;
        return Err(invalid("fixture over-cap worker unexpectedly released"));
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(MARKER)?;
    file.write_all(role.marker())?;
    file.sync_all()?;
    out.write_all(role.result())?;
    out.flush()
}

struct Evidence {
    end: End,
    overlap: bool,
    markers: bool,
    capped: bool,
    reaped: bool,
    cleaned: bool,
    forced_stops: usize,
}
fn run(scenario: Scenario) -> io::Result<Evidence> {
    let workspace = Workspace::new()?;
    let mut a = Worker::start(Role::A, scenario, workspace.worker(Role::A))?;
    let mut b = Worker::start(Role::B, scenario, workspace.worker(Role::B))?;
    let until = Instant::now() + READY_TIMEOUT;
    loop {
        if a.reader_error() || b.reader_error() || a.overflow() || b.overflow() {
            return Err(invalid("fixture startup capture failed"));
        }
        if a.ready() && b.ready() && a.child.try_wait()?.is_none() && b.child.try_wait()?.is_none()
        {
            break;
        }
        if Instant::now() >= until {
            return Err(invalid("two-worker readiness timed out"));
        }
        thread::sleep(POLL);
    }
    // Both independently spawned process handles reached the barrier and
    // were simultaneously alive before either was released.
    let mut markers = false;
    let end = match scenario {
        Scenario::Cancel => {
            a.finish(true)?;
            b.finish(true)?;
            End::Cancelled
        }
        Scenario::Timeout => {
            let until = Instant::now() + HELD_TIMEOUT;
            while Instant::now() < until {
                thread::sleep(POLL);
            }
            if a.child.try_wait()?.is_some() || b.child.try_wait()?.is_some() {
                return Err(invalid("held worker exited early"));
            }
            a.finish(true)?;
            b.finish(true)?;
            End::TimedOut
        }
        Scenario::Success | Scenario::OverflowStdout | Scenario::OverflowStderr => {
            a.release()?;
            b.release()?;
            let until = Instant::now() + RUN_TIMEOUT;
            loop {
                if a.reader_error() || b.reader_error() {
                    return Err(invalid("fixture capture failed"));
                }
                if a.overflow() || b.overflow() {
                    a.finish(true)?;
                    b.finish(true)?;
                    break End::OutputCap;
                }
                if a.child.try_wait()?.is_some() && b.child.try_wait()?.is_some() {
                    let ok_a = a.finish(false)?;
                    let ok_b = b.finish(false)?;
                    if a.overflow() || b.overflow() {
                        break End::OutputCap;
                    }
                    if !ok_a || !ok_b {
                        return Err(invalid("fixture child failed"));
                    }
                    markers = workspace.marker_ok(Role::A)? && workspace.marker_ok(Role::B)?;
                    for w in [&a, &b] {
                        let expected = [w.role.ready(), w.role.result()].concat();
                        if w.out.lock().unwrap().data != expected
                            || !w.err.lock().unwrap().data.is_empty()
                        {
                            return Err(invalid("unexpected fixture output"));
                        }
                    }
                    break End::Completed;
                }
                if Instant::now() >= until {
                    a.finish(true)?;
                    b.finish(true)?;
                    break End::TimedOut;
                }
                thread::sleep(POLL);
            }
        }
    };
    let capped = [&a, &b].iter().all(|w| {
        w.out.lock().unwrap().data.len() <= CAP && w.err.lock().unwrap().data.len() <= CAP
    });
    let reaped = a.reaped && b.reaped;
    if scenario == Scenario::Success && !markers {
        return Err(invalid("separate marker evidence missing"));
    }
    let expected = match scenario {
        Scenario::Success => End::Completed,
        Scenario::Cancel => End::Cancelled,
        Scenario::Timeout => End::TimedOut,
        Scenario::OverflowStdout | Scenario::OverflowStderr => End::OutputCap,
    };
    let forced_stops = [&a, &b].iter().filter(|w| w.forced_stop).count();
    let enforced = match scenario {
        Scenario::Success => forced_stops == 0,
        Scenario::Cancel | Scenario::Timeout => forced_stops == 2,
        Scenario::OverflowStdout => a.out.lock().unwrap().overflow && a.forced_stop,
        Scenario::OverflowStderr => a.err.lock().unwrap().overflow && a.forced_stop,
    };
    if end != expected || !capped || !reaped || !enforced {
        return Err(invalid("fixture expected lifecycle result missing"));
    }
    let cleaned = workspace.cleanup();
    if !cleaned {
        return Err(invalid("owned fixture cleanup incomplete"));
    }
    Ok(Evidence {
        end,
        overlap: true,
        markers,
        capped,
        reaped,
        cleaned,
        forced_stops,
    })
}

fn cleanup_guard_fixture() -> io::Result<()> {
    let workspace = Workspace::new()?;
    // An explicitly authored synthetic unexpected entry tests that
    // nonrecursive cleanup stops before deleting even known sibling dirs.
    let unknown = workspace
        .worker(Role::B)
        .join("unexpected-fixture-sentinel");
    let sentinel = b"guard-canary-only";
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&unknown)?;
    file.write_all(sentinel)?;
    file.sync_all()?;
    let identity = file.metadata()?;
    drop(file);
    if workspace.cleanup() || !workspace.worker(Role::A).exists() {
        return Err(invalid("cleanup guard mutated unreviewed fixture scope"));
    }
    // Only this test-created canary, pinned to its actual created inode.
    let m = fs::symlink_metadata(&unknown)?;
    if !m.is_file()
        || m.dev() != identity.dev()
        || m.ino() != identity.ino()
        || m.nlink() != 1
        || m.uid() != identity.uid()
        || m.len() != identity.len()
    {
        return Err(invalid("cleanup canary changed"));
    }
    fs::remove_file(&unknown)?;
    if !workspace.cleanup() {
        return Err(invalid("known-only fixture cleanup failed"));
    }
    println!("synthetic cleanup guard: unexpected entry preserved; known-only cleanup completed");
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--synthetic-only" => {
            for scenario in [
                Scenario::Success,
                Scenario::Cancel,
                Scenario::Timeout,
                Scenario::OverflowStdout,
                Scenario::OverflowStderr,
            ] {
                let e = run(scenario)?;
                println!("synthetic process {:?}: {:?}; simultaneous_alive={}; separate_markers={}; output_bounded={}; forced_stops={}; reaped={}; owned_cleanup={}",
                    scenario,e.end,e.overlap,e.markers,e.capped,e.forced_stops,e.reaped,e.cleaned);
            }
            cleanup_guard_fixture()?;
            println!("runtime_isolation_verified=false; actual_employee_worker_execution=false; execution_authorized=false");
            Ok(())
        }
        [flag, role, mode] if flag == "--internal-fixture-child" => {
            let role = match role.as_str() {
                "worker-a" => Role::A,
                "worker-b" => Role::B,
                _ => return Err(invalid("unknown fixed role")),
            };
            match mode.as_str() {
                "normal" => child(role, "normal"),
                "overflow-stdout" if role == Role::A => child(role, "overflow-stdout"),
                "overflow-stderr" if role == Role::A => child(role, "overflow-stderr"),
                _ => Err(invalid("unknown fixed mode")),
            }
        }
        _ => Err(invalid("only --synthetic-only is supported")),
    }
}

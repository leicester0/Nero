//! Fail-closed, selected-profile HTTP session storage. The HTTP scope is a
//! single-user profile/platform boundary, NOT a multi-tenant authorization
//! service. No caller-supplied profile or session platform is accepted.
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use nero_core::{AgentError, Message, MessageRole};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};

#[cfg(unix)]
pub mod context_preference;

pub const HTTP_PLATFORM: &str = "http";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScopeError {
    #[error("Session not found")]
    NotFound,
    #[error("Invalid session request")]
    Invalid,
    #[error("Session storage unavailable")]
    Unavailable,
    #[error("Session changed; please retry")]
    Conflict,
}
impl From<ScopeError> for AgentError {
    fn from(value: ScopeError) -> Self {
        AgentError::Io(value.to_string())
    }
}
impl From<rusqlite::Error> for ScopeError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unavailable
    }
}

pub fn valid_http_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

// Deliberately opaque and not Debug/Serialize: it may contain a private path.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SessionDbIdentity {
    profile: PathBuf,
    root_dev: u64,
    root_ino: u64,
    db_dev: u64,
    db_ino: u64,
}

impl SessionDbIdentity{
    /// Exact physical profile/database check without opening SQLite, for
    /// trusted final settings guards holding an existing writer reservation.
    pub fn physical_still_current(&self,home:&Path)->bool{identify(home).is_ok_and(|current|current==*self)}
}

#[cfg(unix)]
fn validate_profile_directory(home: &Path) -> Result<std::fs::Metadata, ScopeError> {
    use std::os::unix::fs::MetadataExt;
    if !home.is_absolute()
        || home
            .components()
            .any(|p| matches!(p, std::path::Component::ParentDir))
    {
        return Err(ScopeError::Unavailable);
    }
    for ancestor in home.ancestors() {
        let meta = std::fs::symlink_metadata(ancestor).map_err(|_| ScopeError::Unavailable)?;
        if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
            return Err(ScopeError::Unavailable);
        }
    }
    let meta = std::fs::symlink_metadata(home).map_err(|_| ScopeError::Unavailable)?;
    if meta.mode() & 0o022 != 0 {
        return Err(ScopeError::Unavailable);
    }
    Ok(meta)
}

#[cfg(unix)]
fn check_sidecars(home: &Path, owner: u32) -> Result<(), ScopeError> {
    use std::os::unix::fs::MetadataExt;
    for suffix in ["sessions.db-wal", "sessions.db-shm", "sessions.db-journal"] {
        match std::fs::symlink_metadata(home.join(suffix)) {
            Ok(meta)
                if meta.file_type().is_file()
                    && meta.nlink() == 1
                    && meta.uid() == owner
                    && meta.mode() & 0o022 == 0 => {}
            Ok(_) => return Err(ScopeError::Unavailable),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ScopeError::Unavailable),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn identify(home: &Path) -> Result<SessionDbIdentity, ScopeError> {
    use std::os::unix::fs::MetadataExt;
    let root = validate_profile_directory(home)?;
    let db =
        std::fs::symlink_metadata(home.join("sessions.db")).map_err(|_| ScopeError::Unavailable)?;
    if !db.file_type().is_file()
        || db.nlink() != 1
        || db.uid() != root.uid()
        || db.mode() & 0o022 != 0
    {
        return Err(ScopeError::Unavailable);
    }
    check_sidecars(home, root.uid())?;
    Ok(SessionDbIdentity {
        profile: home.to_path_buf(),
        root_dev: root.dev(),
        root_ino: root.ino(),
        db_dev: db.dev(),
        db_ino: db.ino(),
    })
}
#[cfg(not(unix))]
fn identify(_home: &Path) -> Result<SessionDbIdentity, ScopeError> {
    // Windows identity/reparse-point inspection requires separate acceptance.
    Err(ScopeError::Unavailable)
}

/// Open only the selected profile's existing regular DB: SQLite NOFOLLOW,
/// no CREATE, checked parents and sidecars, and before/after device/inode
/// checks. A hostile owner able to swap path components at syscall speed
/// requires stronger descriptor/VFS isolation; we refuse observed changes.
pub fn open_existing_http_db(
    home: &Path,
    writable: bool,
) -> Result<(Connection, SessionDbIdentity), ScopeError> {
    let identity = identify(home)?;
    let flags = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let conn = Connection::open_with_flags(
        home.join("sessions.db"),
        flags | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE,
    )?;
    conn.busy_timeout(Duration::from_millis(1000))?;
    if identify(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    Ok((conn, identity))
}

/// Explicit owner-local CLI profile metadata only. No session content, title,
/// provider, cross-platform row, creation, or legacy fallback. Require an
/// existing private rollback-journal database with no active sidecars for this
/// read-only pilot; a busy/unsafe/legacy store is refused rather than changed.
#[cfg(unix)]
pub fn list_selected_cli_session_ids(home:&Path)->Result<Vec<String>,ScopeError>{
    use std::{io::Read,os::unix::fs::MetadataExt};
    let strict=||->Result<(u64,u64,u64,i64,i64),ScopeError>{
        let root=validate_profile_directory(home)?;
        if root.uid()!=rustix::process::geteuid().as_raw()||root.mode()&0o7777!=0o700{return Err(ScopeError::Unavailable);}
        for suffix in ["sessions.db-wal","sessions.db-shm","sessions.db-journal"]{
            if !matches!(std::fs::symlink_metadata(home.join(suffix)),Err(e) if e.kind()==std::io::ErrorKind::NotFound){
                return Err(ScopeError::Unavailable);
            }
        }
        let path=home.join("sessions.db");
        let before=std::fs::symlink_metadata(&path).map_err(|_|ScopeError::Unavailable)?;
        if !before.is_file()||before.uid()!=root.uid()||before.nlink()!=1||before.mode()&0o7777!=0o600{
            return Err(ScopeError::Unavailable);
        }
        // Reject WAL-format header before SQLite opens it. A no-create
        // read-only connection must not trigger WAL/SHM initialization.
        let fd=rustix::fs::open(&path,rustix::fs::OFlags::RDONLY|rustix::fs::OFlags::NOFOLLOW|rustix::fs::OFlags::NONBLOCK|rustix::fs::OFlags::CLOEXEC,rustix::fs::Mode::empty()).map_err(|_|ScopeError::Unavailable)?;
        let mut f=std::fs::File::from(fd);let m=f.metadata().map_err(|_|ScopeError::Unavailable)?;
        if (m.dev(),m.ino(),m.uid(),m.nlink(),m.mode())!=(before.dev(),before.ino(),before.uid(),before.nlink(),before.mode()){
            return Err(ScopeError::Unavailable);
        }
        let mut header=[0u8;20];f.read_exact(&mut header).map_err(|_|ScopeError::Unavailable)?;
        if &header[..16]!=b"SQLite format 3\0"||header[18]!=1||header[19]!=1{return Err(ScopeError::Unavailable);}
        let after=f.metadata().map_err(|_|ScopeError::Unavailable)?;
        if (m.dev(),m.ino(),m.len(),m.ctime(),m.ctime_nsec())!=(after.dev(),after.ino(),after.len(),after.ctime(),after.ctime_nsec()){
            return Err(ScopeError::Conflict);
        }
        Ok((m.dev(),m.ino(),m.len(),m.ctime(),m.ctime_nsec()))
    };
    let stamp=strict()?;
    let (conn,identity)=open_existing_http_db(home,false)?;
    conn.pragma_update(None,"query_only",true)?;
    let mut stmt=conn.prepare("SELECT id FROM sessions WHERE platform='cli' ORDER BY id LIMIT 1001")?;
    let mut ids=Vec::new();
    let mut rows=stmt.query([])?;
    while let Some(row)=rows.next()?{
        let id:String=row.get(0)?;
        if ids.len()>=1000||!valid_http_session_id(&id)||!nero_config::curated_memory::safe_prompt_entry(&id){
            return Err(ScopeError::Unavailable);
        }
        ids.push(id);
    }
    drop(rows);drop(stmt);drop(conn);
    if identify(home)?!=identity||strict()?!=stamp{return Err(ScopeError::Conflict);}
    Ok(ids)
}
#[cfg(not(unix))]
pub fn list_selected_cli_session_ids(_home:&Path)->Result<Vec<String>,ScopeError>{Err(ScopeError::Unavailable)}

// Startup owns this stable, private lock inode through creation and schema
// verification. It is intentionally never removed: unlinking would allow two
// constructors to lock different inodes. Existing reads remain CREATE-free.
#[cfg(unix)]
fn lock_initialization(
    home: &Path,
    profile: &std::fs::Metadata,
) -> Result<std::fs::File, ScopeError> {
    use rustix::fs::{self, FlockOperation, Mode, OFlags};
    use std::os::unix::fs::MetadataExt;
    let path = home.join("sessions.init.lock");
    let fd = fs::open(
        &path,
        OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|_| ScopeError::Unavailable)?;
    let lock = std::fs::File::from(fd);
    let meta = lock.metadata().map_err(|_| ScopeError::Unavailable)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != profile.uid()
        || meta.mode() & 0o077 != 0
    {
        return Err(ScopeError::Unavailable);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match fs::flock(&lock, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => break,
            Err(e) if e == rustix::io::Errno::WOULDBLOCK || e == rustix::io::Errno::INTR => {
                if std::time::Instant::now() >= deadline {
                    return Err(ScopeError::Unavailable);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return Err(ScopeError::Unavailable),
        }
    }
    let now = validate_profile_directory(home)?;
    let named = std::fs::symlink_metadata(&path).map_err(|_| ScopeError::Unavailable)?;
    if now.dev() != profile.dev()
        || now.ino() != profile.ino()
        || !named.is_file()
        || named.nlink() != 1
        || named.uid() != profile.uid()
        || named.mode() & 0o077 != 0
        || named.dev() != meta.dev()
        || named.ino() != meta.ino()
    {
        return Err(ScopeError::Conflict);
    }
    Ok(lock)
}

/// Startup only: establish a fresh profile DB when absent. Existing files
/// without the expected schema are errors, not silently initialized to empty.
#[cfg(unix)]
pub fn initialize_http_db(home: &Path) -> Result<(), ScopeError> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    if !home.is_absolute()
        || home
            .components()
            .any(|p| matches!(p, std::path::Component::ParentDir))
    {
        return Err(ScopeError::Unavailable);
    }
    // Find the nearest existing ancestor and refuse symlink/non-directory
    // components before creating any new private directories.
    let ancestor = home
        .ancestors()
        .find(|p| std::fs::symlink_metadata(p).is_ok())
        .ok_or(ScopeError::Unavailable)?;
    for p in ancestor.ancestors() {
        let meta = std::fs::symlink_metadata(p).map_err(|_| ScopeError::Unavailable)?;
        if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
            return Err(ScopeError::Unavailable);
        }
    }
    if ancestor != home {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(home)
            .map_err(|_| ScopeError::Unavailable)?;
    }
    let profile = validate_profile_directory(home)?;
    let _initialization_lock = lock_initialization(home, &profile)?;
    let path = home.join("sessions.db");
    check_sidecars(home, profile.uid())?;
    let fresh = match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // A stale journal/WAL without its primary database is not a
            // clean initialization and may contain old profile data.
            for suffix in ["sessions.db-wal", "sessions.db-shm", "sessions.db-journal"] {
                match std::fs::symlink_metadata(home.join(suffix)) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    _ => return Err(ScopeError::Unavailable),
                }
            }
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|_| ScopeError::Unavailable)?;
            true
        }
        Ok(_) => false,
        Err(_) => return Err(ScopeError::Unavailable),
    };
    let (conn, identity) = open_existing_http_db(home, true)?;
    if fresh {
        // Initialize only our newly created file. All subsequent operations
        // use NOFOLLOW and never CREATE.
        conn.execute_batch(
            "
            BEGIN IMMEDIATE;
            CREATE TABLE sessions (
                id TEXT PRIMARY KEY, model TEXT, platform TEXT DEFAULT 'cli',
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL, title TEXT,
                message_count INTEGER DEFAULT 0, system_prompt TEXT);
            CREATE TABLE messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL,
                role TEXT NOT NULL, content TEXT, tool_call_id TEXT, tool_calls TEXT,
                created_at TEXT NOT NULL, FOREIGN KEY(session_id) REFERENCES sessions(id));
            CREATE INDEX idx_messages_session ON messages(session_id);
            CREATE VIRTUAL TABLE messages_fts USING fts5(
                content, session_id UNINDEXED, role UNINDEXED,
                content='messages', content_rowid='id');
            CREATE TRIGGER messages_ai AFTER INSERT ON messages BEGIN
                INSERT INTO messages_fts(rowid,content,session_id,role)
                VALUES (new.id,new.content,new.session_id,new.role);
            END;
            COMMIT;
        ",
        )?;
    } else {
        // Compile the exact expected columns, not just table presence.
        conn.prepare("SELECT id,model,platform,created_at,updated_at,title,message_count,system_prompt FROM sessions LIMIT 0")?;
        conn.prepare("SELECT id,session_id,role,content,tool_call_id,tool_calls,created_at FROM messages LIMIT 0")?;
    }
    if identify(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn initialize_http_db(_home: &Path) -> Result<(), ScopeError> {
    Err(ScopeError::Unavailable)
}

/// Enforce exact HTTP platform and valid opaque ID; nonexistent and foreign
/// rows produce the same NotFound result (not an existence oracle).
pub fn require_http_session(conn: &Connection, id: &str) -> Result<(), ScopeError> {
    if !valid_http_session_id(id) {
        return Err(ScopeError::NotFound);
    }
    let owned: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sessions WHERE id=?1 AND platform=?2",
            params![id, HTTP_PLATFORM],
            |row| row.get(0),
        )
        .optional()?;
    if owned.is_none() {
        return Err(ScopeError::NotFound);
    }
    Ok(())
}

// Raw content stays only in an authorized in-process snapshot. No Debug,
// Serialize, or output of arbitrary raw SQLite errors.
pub struct StoredHttpMessage {
    pub id: i64,
    pub role: String,
    pub content: Option<String>,
    pub tool_call_id: Option<String>,
    pub tool_calls: Option<String>,
    pub created_at: String,
}

pub struct HttpSessionSnapshot {
    pub identity: SessionDbIdentity,
    pub revision: [u8; 32],
    pub title: Option<String>,
    pub messages: Vec<StoredHttpMessage>,
}

fn read_snapshot(
    conn: &Connection,
    identity: SessionDbIdentity,
    id: &str,
) -> Result<HttpSessionSnapshot, ScopeError> {
    require_http_session(conn, id)?;
    // Hash tuple encoding, preserving NULL vs empty and exact row contents.
    let metadata: (
        String,
        Option<String>,
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
    ) = conn.query_row(
        "SELECT id,model,created_at,updated_at,title,message_count,system_prompt
                       FROM sessions WHERE id=?1 AND platform=?2",
        params![id, HTTP_PLATFORM],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        },
    )?;
    let mut hasher = Sha256::new();
    let encoded = serde_json::to_vec(&metadata).map_err(|_| ScopeError::Unavailable)?;
    hasher.update((encoded.len() as u64).to_be_bytes());
    hasher.update(&encoded);
    let mut stmt = conn.prepare("SELECT id,role,content,tool_call_id,tool_calls,created_at FROM messages WHERE session_id=?1 ORDER BY id ASC")?;
    let mut rows = stmt.query(params![id])?;
    let mut messages = Vec::new();
    let mut bytes = encoded.len();
    while let Some(row) = rows.next()? {
        let m = StoredHttpMessage {
            id: row.get(0)?,
            role: row.get(1)?,
            content: row.get(2)?,
            tool_call_id: row.get(3)?,
            tool_calls: row.get(4)?,
            created_at: row.get(5)?,
        };
        let encoded = serde_json::to_vec(&(
            m.id,
            &m.role,
            &m.content,
            &m.tool_call_id,
            &m.tool_calls,
            &m.created_at,
        ))
        .map_err(|_| ScopeError::Unavailable)?;
        bytes = bytes.saturating_add(encoded.len());
        // Be honest when history exceeds bounded review size, never silently
        // omit content from the revision or overwrite partial history.
        if bytes > 32 * 1024 * 1024 || messages.len() >= 20_000 {
            return Err(ScopeError::Unavailable);
        }
        hasher.update((encoded.len() as u64).to_be_bytes());
        hasher.update(&encoded);
        messages.push(m);
    }
    Ok(HttpSessionSnapshot {
        identity,
        revision: hasher.finalize().into(),
        title: metadata.4,
        messages,
    })
}

pub fn snapshot_http_session(home: &Path, id: &str) -> Result<HttpSessionSnapshot, ScopeError> {
    let (mut conn, identity) = open_existing_http_db(home, false)?;
    let tx = conn.transaction()?;
    let snapshot = read_snapshot(&tx, identity.clone(), id)?;
    if identify(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    tx.commit()?;
    Ok(snapshot)
}

/// Insert exclusively an empty HTTP session, never upsert an existing ID.
pub fn create_http_session(
    home: &Path,
    id: &str,
    title: &str,
    model: Option<&str>,
) -> Result<String, ScopeError> {
    create_http_session_inner(home,id,title,model,None,None)
}
/// Held explicit owner profile create, never upserts an external ID.
pub fn create_http_session_guarded(home:&Path,id:&str,title:&str,model:Option<&str>,expected:&SessionDbIdentity,current:&dyn Fn()->bool)->Result<String,ScopeError>{
    create_http_session_inner(home,id,title,model,Some(expected),Some(current))
}
fn create_http_session_inner(home:&Path,id:&str,title:&str,model:Option<&str>,expected:Option<&SessionDbIdentity>,current:Option<&dyn Fn()->bool>)->Result<String,ScopeError>{
    if !valid_http_session_id(id) || title.trim().is_empty() || title.len() > 1000 {
        return Err(ScopeError::Invalid);
    }
    let (mut conn, identity) = open_existing_http_db(home, true)?;
    if expected.is_some_and(|v|v!=&identity){return Err(ScopeError::Conflict);}
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    refuse_active_native_turn(&tx,id)?;
    let now = Utc::now().to_rfc3339();
    tx.execute("INSERT INTO sessions(id,model,platform,created_at,updated_at,title,message_count,system_prompt)
                VALUES(?1,?2,?3,?4,?4,?5,0,NULL)", params![id,model,HTTP_PLATFORM,now,title.trim()])?;
    if identify(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    if current.is_some_and(|check|!std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)).unwrap_or(false)){return Err(ScopeError::Conflict);}
    tx.commit()?;
    Ok(now)
}

// Both legacy and native title updates use the same claim check within their
// IMMEDIATE transactions, after exact HTTP session ownership is established.
pub(crate) fn refuse_active_native_turn(conn: &Connection, id: &str) -> Result<(), ScopeError> {
    let claims: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",
        [], |r| r.get(0),
    )?;
    if claims && conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE session_id=?1 AND expires_at>?2)",
        params![id, Utc::now().timestamp()], |r| r.get::<_, bool>(0),
    )? {
        return Err(ScopeError::Conflict);
    }
    Ok(())
}

pub(crate) fn require_live_turn_claim(conn:&Connection,id:&str,claim_id:&str)->Result<(),ScopeError>{
    if claim_id.len()!=36 || uuid::Uuid::parse_str(claim_id).is_err(){return Err(ScopeError::Conflict);}
    let owned:bool=conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE session_id=?1 AND claim_id=?2 AND expires_at>?3)",
        params![id,claim_id,Utc::now().timestamp()],|r|r.get(0))?;
    if !owned{return Err(ScopeError::Conflict);}
    Ok(())
}

/// Legacy HTTP/WS runs have no proven wall-clock bound. They must not use
/// the native 90-second expiration as a recovery mechanism while an actual
/// provider or blocking handler can still be active. A non-expiring exact row
/// is held by all owned dispatch lifetimes. Clean completion/cancellation
/// releases it; a crashed process leaves a fail-closed hold pending explicit
/// offline owner recovery (no automatic stale-row deletion).
pub(crate) struct LegacyHttpTurnClaim {
    home: PathBuf,
    identity: SessionDbIdentity,
    session: String,
    id: String,
    revision: Option<[u8; 32]>,
}
impl LegacyHttpTurnClaim {
    pub(crate) fn acquire(home: &Path, session: &str) -> Result<(Self,HttpSessionSnapshot),ScopeError> {
        let (mut conn,identity)=open_existing_http_db(home,true)?;
        let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let snapshot=read_snapshot(&tx,identity.clone(),session)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS nero_native_turn_claims (
            session_id TEXT PRIMARY KEY, claim_id TEXT NOT NULL, expires_at INTEGER NOT NULL
        )")?;
        let now=Utc::now().timestamp();
        tx.execute("DELETE FROM nero_native_turn_claims WHERE session_id=?1 AND expires_at<=?2",params![session,now])?;
        let id=uuid::Uuid::new_v4().to_string();
        if tx.execute("INSERT OR IGNORE INTO nero_native_turn_claims(session_id,claim_id,expires_at) VALUES(?1,?2,?3)",params![session,id,i64::MAX])?!=1 {
            return Err(ScopeError::Conflict);
        }
        if identify(home)?!=identity{return Err(ScopeError::Conflict);}
        tx.commit()?;
        let claim=Self{home:home.into(),identity,session:session.into(),id,revision:Some(snapshot.revision)};
        Ok((claim,snapshot))
    }
    /// Reserve an unscoped local session ID in the same namespace, even
    /// when no sessions row exists yet. The HTTP creator shares this row
    /// check transaction, so it cannot adopt the ID during local inference.
    pub(crate) fn acquire_non_http(home:&Path,session:&str)->Result<Self,ScopeError>{
        let (mut conn,identity)=open_existing_http_db(home,true)?;
        let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let is_http:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND platform=?2)",
            params![session,HTTP_PLATFORM],|r|r.get(0))?;
        if is_http{return Err(ScopeError::Conflict);}
        tx.execute_batch("CREATE TABLE IF NOT EXISTS nero_native_turn_claims (
            session_id TEXT PRIMARY KEY, claim_id TEXT NOT NULL, expires_at INTEGER NOT NULL
        )")?;
        tx.execute("DELETE FROM nero_native_turn_claims WHERE session_id=?1 AND expires_at<=?2",params![session,Utc::now().timestamp()])?;
        let id=uuid::Uuid::new_v4().to_string();
        if tx.execute("INSERT OR IGNORE INTO nero_native_turn_claims(session_id,claim_id,expires_at) VALUES(?1,?2,?3)",params![session,id,i64::MAX])?!=1{return Err(ScopeError::Conflict);}
        if identify(home)?!=identity{return Err(ScopeError::Conflict);}
        tx.commit()?;
        Ok(Self{home:home.into(),identity,session:session.into(),id,revision:None})
    }
    pub(crate) fn home(&self)->&Path{&self.home}
    pub(crate) fn id(&self)->&str{&self.id}
    /// Open the exact identity reserved by an unscoped local turn. Do not
    /// use a later generic SQLite open which could select a copied DB with
    /// the same claim row. A different session or HTTP claim is refused.
    pub(crate) fn open_non_http_connection(&self,session:&str,writable:bool)->Result<Connection,ScopeError>{
        if self.revision.is_some()||self.session!=session{return Err(ScopeError::Conflict);}
        let (conn,identity)=open_existing_http_db(&self.home,writable)?;
        if identity!=self.identity{return Err(ScopeError::Conflict);}
        self.verify_non_http_connection(&conn,session)?;
        Ok(conn)
    }
    /// Call inside the same read/write transaction both before and after
    /// reading/replacing the non-HTTP transcript, and immediately before
    /// committing. The descriptor's opening identity was checked above;
    /// this also refuses any observed selected-path replacement.
    pub(crate) fn verify_non_http_connection(&self,conn:&Connection,session:&str)->Result<(),ScopeError>{
        if self.revision.is_some()||self.session!=session||identify(&self.home)?!=self.identity{return Err(ScopeError::Conflict);}
        let owns:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE session_id=?1 AND claim_id=?2 AND expires_at=?3)",
            params![self.session,self.id,i64::MAX],|r|r.get(0))?;
        let is_http:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND platform=?2)",
            params![self.session,HTTP_PLATFORM],|r|r.get(0))?;
        if !owns||is_http||identify(&self.home)?!=self.identity{return Err(ScopeError::Conflict);}
        Ok(())
    }
    pub(crate) fn still_owned(&self)->Result<(),ScopeError>{
        let (mut conn,identity)=open_existing_http_db(&self.home,false)?;
        if identity!=self.identity{return Err(ScopeError::Conflict);}
        let tx=conn.transaction()?;
        let owns:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE session_id=?1 AND claim_id=?2 AND expires_at=?3)",
            params![self.session,self.id,i64::MAX],|r|r.get(0))?;
        if !owns || identify(&self.home)?!=identity{return Err(ScopeError::Conflict);}
        if let Some(revision)=self.revision{
            if read_snapshot(&tx,identity.clone(),&self.session)?.revision!=revision{return Err(ScopeError::Conflict);}
        }else{
            let is_http:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND platform=?2)",
                params![self.session,HTTP_PLATFORM],|r|r.get(0))?;
            if is_http{return Err(ScopeError::Conflict);}
        }
        tx.commit()?;
        Ok(())
    }
}
impl Drop for LegacyHttpTurnClaim {
    fn drop(&mut self){
        // Only delete our exact row from the same database identity. Never
        // auto-clear a foreign/crashed owner or a replacement profile.
        if let Ok((conn,identity))=open_existing_http_db(&self.home,true){
            if identity==self.identity {
                let _=conn.execute("DELETE FROM nero_native_turn_claims WHERE session_id=?1 AND claim_id=?2",params![self.session,self.id]);
            }
        }
    }
}

/// Title-only UPDATE: all original metadata, IDs, messages, and timestamps
/// stay byte-for-byte unchanged, including updated_at.
pub fn rename_http_session(home: &Path, id: &str, title: &str) -> Result<(), ScopeError> {
    if title.trim().is_empty() || title.len() > 1000 {
        return Err(ScopeError::Invalid);
    }
    let (mut conn, identity) = open_existing_http_db(home, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_http_session(&tx, id)?;
    refuse_active_native_turn(&tx, id)?;
    let changed = tx.execute(
        "UPDATE sessions SET title=?1 WHERE id=?2 AND platform=?3",
        params![title.trim(), id, HTTP_PLATFORM],
    )?;
    if changed != 1 || identify(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    tx.commit()?;
    Ok(())
}

/// Explicit native title-only CAS. Verify the exact selected snapshot within
/// the same IMMEDIATE transaction. Never rewrite messages, timestamps,
/// system prompt, model, platform, or FTS content. Refuse a live native text
/// claim so a rename cannot invalidate an already-started provider request.
pub fn rename_http_session_cas(
    home:&Path,id:&str,expected_identity:&SessionDbIdentity,expected_revision:&[u8;32],title:&str,
)->Result<HttpSessionSnapshot,ScopeError>{
    if title.trim().is_empty()||title.len()>400||title.chars().count()>100||title.chars().any(char::is_control){
        return Err(ScopeError::Invalid);
    }
    let (mut conn,identity)=open_existing_http_db(home,true)?;
    if &identity!=expected_identity{return Err(ScopeError::Conflict);}
    let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current=read_snapshot(&tx,identity.clone(),id)?;
    if &current.revision!=expected_revision{return Err(ScopeError::Conflict);}
    refuse_active_native_turn(&tx,id)?;
    let changed=tx.execute("UPDATE sessions SET title=?1 WHERE id=?2 AND platform=?3",params![title.trim(),id,HTTP_PLATFORM])?;
    if changed!=1||identify(home)?!=identity{return Err(ScopeError::Conflict);}
    let updated=read_snapshot(&tx,identity.clone(),id)?;
    if identify(home)?!=identity{return Err(ScopeError::Conflict);}
    tx.commit()?;
    Ok(updated)
}

fn rebuild_search_index_if_present(conn: &Connection) -> Result<(), ScopeError> {
    let present: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='messages_fts'",
        [],
        |row| row.get(0),
    )?;
    if present != 0 {
        // Donor's insert-only FTS trigger leaves stale terms after deletion.
        // Rebuild only the derived index within the same transaction; all
        // other session and message rows stay unchanged.
        conn.execute(
            "INSERT INTO messages_fts(messages_fts) VALUES ('rebuild')",
            [],
        )?;
    }
    Ok(())
}

pub fn delete_http_session(home: &Path, id: &str) -> Result<(), ScopeError> {
    let (mut conn, identity) = open_existing_http_db(home, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_http_session(&tx, id)?;
    refuse_active_native_turn(&tx, id)?;
    tx.execute("DELETE FROM messages WHERE session_id=?1", params![id])?;
    let changed = tx.execute(
        "DELETE FROM sessions WHERE id=?1 AND platform=?2",
        params![id, HTTP_PLATFORM],
    )?;
    if changed != 1 {
        return Err(ScopeError::Conflict);
    }
    rebuild_search_index_if_present(&tx)?;
    if identify(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    tx.commit()?;
    Ok(())
}

/// Append one explicit tool-free native turn only after verifying the exact
/// earlier profile identity and row revision. Preserve previous row IDs,
/// tool payloads and timestamps. The revision is generated by the trusted
/// session store, never from model-provided JSON.
pub fn append_http_turn(
    home: &Path,
    id: &str,
    expected_identity: &SessionDbIdentity,
    expected_revision: &[u8; 32],
    user: &str,
    assistant: &str,
    model: Option<&str>,
) -> Result<usize, ScopeError> {
    append_http_turn_inner(home,id,expected_identity,expected_revision,user,assistant,model,None,false).map(|(count,_)|count)
}

/// The native ordinary text writer verifies its exact live claim in the
/// same transaction as the transcript CAS, not only before that transaction.
pub fn append_claimed_http_turn(
    home:&Path,id:&str,expected_identity:&SessionDbIdentity,expected_revision:&[u8;32],
    user:&str,assistant:&str,model:Option<&str>,claim_id:&str,
)->Result<usize,ScopeError>{
    append_http_turn_inner(home,id,expected_identity,expected_revision,user,assistant,model,Some(claim_id),false).map(|(count,_)|count)
}

/// Exact committed ordinary text pair, captured under the same claim and
/// transaction. The opaque receipt contains no message bodies.
pub fn append_claimed_http_turn_with_receipt(
    home:&Path,id:&str,expected_identity:&SessionDbIdentity,expected_revision:&[u8;32],
    user:&str,assistant:&str,model:Option<&str>,claim_id:&str,
)->Result<CommittedHttpAgentResult,ScopeError>{
    append_http_turn_inner(home,id,expected_identity,expected_revision,user,assistant,model,Some(claim_id),true)?
        .1.ok_or(ScopeError::Conflict)
}

fn append_http_turn_inner(
    home:&Path,id:&str,expected_identity:&SessionDbIdentity,expected_revision:&[u8;32],
    user:&str,assistant:&str,model:Option<&str>,claim_id:Option<&str>,capture_receipt:bool,
)->Result<(usize,Option<CommittedHttpAgentResult>),ScopeError>{
    if user.trim().is_empty()
        || assistant.trim().is_empty()
        || user.len() > 1_000_000
        || assistant.len() > 4_000_000
    {
        return Err(ScopeError::Invalid);
    }
    let (mut conn, identity) = open_existing_http_db(home, true)?;
    if &identity != expected_identity {
        return Err(ScopeError::Conflict);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(claim_id)=claim_id{require_live_turn_claim(&tx,id,claim_id)?;}
    else{refuse_active_native_turn(&tx,id)?;}
    let current = read_snapshot(&tx, identity.clone(), id)?;
    if &current.revision != expected_revision {
        return Err(ScopeError::Conflict);
    }
    let count = current.messages.len() + 2;
    let now = Utc::now().to_rfc3339();
    for (role, content) in [("user", user), ("assistant", assistant)] {
        tx.execute(
            "INSERT INTO messages(session_id,role,content,tool_call_id,tool_calls,created_at)
                    VALUES(?1,?2,?3,NULL,NULL,?4)",
            params![id, role, content, now],
        )?;
    }
    let changed = tx.execute(
        "UPDATE sessions SET updated_at=?1,message_count=?2,model=COALESCE(?3,model)
                            WHERE id=?4 AND platform=?5",
        params![now, count as i64, model, id, HTTP_PLATFORM],
    )?;
    if changed != 1 || identify(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    let receipt=if capture_receipt{
        let committed=read_snapshot(&tx,identity.clone(),id)?;
        if committed.messages.len()!=count||identify(home)?!=identity{return Err(ScopeError::Conflict);}
        Some(CommittedHttpAgentResult{session:id.to_owned(),identity:identity.clone(),revision:committed.revision,message_count:count})
    }else{None};
    if let Some(claim_id)=claim_id{require_live_turn_claim(&tx,id,claim_id)?;}
    tx.commit()?;
    Ok((count,receipt))
}

/// Convert the owned snapshot into messages for an existing tool-enabled
/// HTTP assistant. No invalid roles or malformed tool JSON are silently
/// rewritten.
pub fn to_agent_messages(snapshot: &HttpSessionSnapshot) -> Result<Vec<Message>, ScopeError> {
    snapshot
        .messages
        .iter()
        .map(|m| {
            let role = match m.role.as_str() {
                "system" => MessageRole::System,
                "user" => MessageRole::User,
                "assistant" => MessageRole::Assistant,
                "tool" => MessageRole::Tool,
                _ => return Err(ScopeError::Unavailable),
            };
            let tool_calls = m
                .tool_calls
                .as_ref()
                .map(|v| serde_json::from_str(v))
                .transpose()
                .map_err(|_| ScopeError::Unavailable)?;
            Ok(Message {
                role,
                content: m.content.clone(),
                tool_call_id: m.tool_call_id.clone(),
                tool_calls,
                name: None,
                reasoning_content: None,
                cache_control: None,
            })
        })
        .collect()
}

/// Append the actual tool-enabled turn to the exact prior snapshot. Agent
/// context compression is never used to rewrite the durable transcript.
/// If the original user input cannot be identified exactly in the returned
/// conversation, reject rather than guessing what should be persisted.
pub fn append_http_agent_result(
    home: &Path,
    id: &str,
    expected: &HttpSessionSnapshot,
    requested_text: &str,
    result: &[Message],
    model: &str,
) -> Result<usize, ScopeError> {
    append_http_agent_result_inner(home,id,expected,requested_text,result,model,None,false,None,None,None).map(|(count,_)|count)
}

/// Exact native reviewed worker append. The claim identity and expiry are
/// checked in the same write transaction as the prior history revision.
pub fn append_claimed_http_agent_result(
    home: &Path, id: &str, expected: &HttpSessionSnapshot, requested_text: &str,
    result: &[Message], model: &str, claim_id: &str,
) -> Result<usize, ScopeError> {
    if claim_id.len()!=36 || uuid::Uuid::parse_str(claim_id).is_err() {
        return Err(ScopeError::Conflict);
    }
    append_http_agent_result_inner(home,id,expected,requested_text,result,model,Some(claim_id),false,None,None,None).map(|(count,_)|count)
}

/// Opaque proof of an exact committed native HTTP transcript. No raw
/// content, Debug, Serialize, or externally supplied revision. Only present
/// Saved while this exact selected conversation revision still exists.
pub struct CommittedHttpAgentResult {
    session:String,
    identity:SessionDbIdentity,
    revision:[u8;32],
    message_count:usize,
}
impl CommittedHttpAgentResult {
    pub fn message_count(&self)->usize{self.message_count}
    pub fn matches_snapshot(&self,id:&str,snapshot:&HttpSessionSnapshot)->bool{
        id==self.session&&snapshot.identity==self.identity&&snapshot.revision==self.revision
    }
    pub fn still_current(&self,home:&Path,id:&str)->bool{
        snapshot_http_session(home,id).is_ok_and(|snapshot|self.matches_snapshot(id,&snapshot))
    }
}
/// Same exact claim and append CAS, but capture the final revision in the
/// same write transaction. Legacy callers retain their count-only API.
pub fn append_claimed_http_agent_result_with_receipt(
    home:&Path,id:&str,expected:&HttpSessionSnapshot,requested_text:&str,result:&[Message],model:&str,claim_id:&str,
)->Result<CommittedHttpAgentResult,ScopeError>{
    if claim_id.len()!=36||uuid::Uuid::parse_str(claim_id).is_err(){return Err(ScopeError::Conflict);}
    append_http_agent_result_inner(home,id,expected,requested_text,result,model,Some(claim_id),true,None,None,None)?
        .1.ok_or(ScopeError::Conflict)
}
/// Held native final-commit guard for trusted non-database source proofs.
/// Same exact native claim/history CAS. The callback MUST be synchronous,
/// read-only and must not open or query this database; the writer already
/// owns exact old revision and claim. False/panic rolls back the entire turn.
pub fn append_claimed_http_agent_result_with_guarded_receipt(
    home:&Path,id:&str,expected:&HttpSessionSnapshot,requested_text:&str,result:&[Message],model:&str,claim_id:&str,
    source_current:&dyn Fn()->bool,
)->Result<CommittedHttpAgentResult,ScopeError>{
    if claim_id.len()!=36||uuid::Uuid::parse_str(claim_id).is_err(){return Err(ScopeError::Conflict);}
    append_http_agent_result_inner(home,id,expected,requested_text,result,model,Some(claim_id),true,Some(source_current),None,None)?
        .1.ok_or(ScopeError::Conflict)
}
/// Held profile-specific append: exact absence of any separate remembered
/// session scope is checked against the SAME writer transaction. Never
/// treats missing/deleted/changed selected evidence as permission to send.
#[cfg(unix)]
pub fn append_claimed_profile_agent_result_with_guarded_receipt(
    home:&Path,id:&str,expected:&HttpSessionSnapshot,requested_text:&str,result:&[Message],model:&str,claim_id:&str,
    absence:&context_preference::AbsentContextPreference,source_current:&dyn Fn()->bool,
)->Result<CommittedHttpAgentResult,ScopeError>{
    if claim_id.len()!=36||uuid::Uuid::parse_str(claim_id).is_err(){return Err(ScopeError::Conflict);}
    let verify=|conn:&Connection,identity:&SessionDbIdentity|absence.matches_in_transaction(conn,home,identity,id);
    append_http_agent_result_inner(home,id,expected,requested_text,result,model,Some(claim_id),true,Some(source_current),Some(&verify),None)?
        .1.ok_or(ScopeError::Conflict)
}
/// Held owner-local transport only. The trusted final commit wrapper must
/// invoke the single commit closure exactly once, or return a refusal.
/// No additional DB or model work is permitted inside the wrapper.
pub fn append_claimed_http_agent_result_with_commit_gate(
    home:&Path,id:&str,expected:&HttpSessionSnapshot,requested_text:&str,result:&[Message],model:&str,claim_id:&str,
    source_current:&dyn Fn()->bool,
    commit_gate:&dyn Fn(&mut dyn FnMut()->Result<(),ScopeError>)->Result<(),ScopeError>,
)->Result<CommittedHttpAgentResult,ScopeError>{
    if claim_id.len()!=36||uuid::Uuid::parse_str(claim_id).is_err(){return Err(ScopeError::Conflict);}
    append_http_agent_result_inner(home,id,expected,requested_text,result,model,Some(claim_id),true,Some(source_current),None,Some(commit_gate))?
        .1.ok_or(ScopeError::Conflict)
}
fn append_http_agent_result_inner(
    home: &Path, id: &str, expected: &HttpSessionSnapshot, requested_text: &str,
    result: &[Message], model: &str, claim_id: Option<&str>, capture_receipt:bool,
    source_current:Option<&dyn Fn()->bool>,
    preference_current:Option<&dyn Fn(&Connection,&SessionDbIdentity)->Result<bool,ScopeError>>,
    commit_gate:Option<&dyn Fn(&mut dyn FnMut()->Result<(),ScopeError>)->Result<(),ScopeError>>,
) -> Result<(usize,Option<CommittedHttpAgentResult>), ScopeError> {
    let check_sources=||->Result<(),ScopeError>{
        if source_current.is_some_and(|guard|!std::panic::catch_unwind(std::panic::AssertUnwindSafe(guard)).unwrap_or(false)){
            return Err(ScopeError::Conflict);
        }
        Ok(())
    };
    let start = result
        .iter()
        .rposition(|m| m.role == MessageRole::User && m.content.as_deref() == Some(requested_text))
        .ok_or(ScopeError::Conflict)?;
    let turn = &result[start..];
    if turn.len() < 2
        || !turn
            .iter()
            .skip(1)
            .any(|m| m.role == MessageRole::Assistant)
        || turn.iter().skip(1).any(|m| m.role == MessageRole::User)
        || turn.len() > 1000
    {
        return Err(ScopeError::Conflict);
    }
    let (mut conn, identity) = open_existing_http_db(home, true)?;
    if identity != expected.identity {
        return Err(ScopeError::Conflict);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(claim_id) = claim_id {
        require_live_turn_claim(&tx,id,claim_id)?;
    } else {
        refuse_active_native_turn(&tx,id)?;
    }
    let current = read_snapshot(&tx, identity.clone(), id)?;
    if current.revision != expected.revision {
        return Err(ScopeError::Conflict);
    }
    if let Some(check)=preference_current{if !check(&tx,&identity)?{return Err(ScopeError::Conflict);}}
    check_sources()?;
    let now = Utc::now().to_rfc3339();
    let count = current.messages.len() + turn.len();
    for m in turn {
        let role = match m.role {
            MessageRole::System => "system",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool => "tool",
        };
        let calls = m
            .tool_calls
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| ScopeError::Unavailable)?;
        tx.execute("INSERT INTO messages(session_id,role,content,tool_call_id,tool_calls,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
                   params![id,role,m.content.as_deref(),m.tool_call_id.as_deref(),calls,now])?;
    }
    let changed = tx.execute(
        "UPDATE sessions SET model=?1,updated_at=?2,message_count=?3 WHERE id=?4 AND platform=?5",
        params![model, now, count as i64, id, HTTP_PLATFORM],
    )?;
    if changed != 1 || identify(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    let receipt=if capture_receipt{
        let committed=read_snapshot(&tx,identity.clone(),id)?;
        if committed.messages.len()!=count||identify(home)?!=identity{return Err(ScopeError::Conflict);}
        Some(CommittedHttpAgentResult{session:id.to_owned(),identity:identity.clone(),revision:committed.revision,message_count:count})
    }else{None};
    if let Some(claim_id) = claim_id {
        require_live_turn_claim(&tx,id,claim_id)?;
    }
    // Final guard after all staged rows/receipt and live claim checks.
    // Recheck physical database/claim after the callback too: even a slow
    // trusted checker must not allow an expired claim or replaced database.
    if source_current.is_some(){
        check_sources()?;
        if identify(home)?!=identity{return Err(ScopeError::Conflict);}
        if let Some(claim_id)=claim_id{require_live_turn_claim(&tx,id,claim_id)?;}
        if let Some(check)=preference_current{if !check(&tx,&identity)?{return Err(ScopeError::Conflict);}}
    }
    if let Some(gate)=commit_gate{
        let mut pending=Some(tx);
        let mut committed=false;
        gate(&mut ||{
            pending.take().ok_or(ScopeError::Conflict)?.commit()?;
            committed=true;Ok(())
        })?;
        if !committed{return Err(ScopeError::Conflict);}
    }else{tx.commit()?;}
    Ok((count,receipt))
}

/// Reset only an existing HTTP session; leave metadata intact except for
/// message count and updated timestamp.
pub fn clear_http_history(home: &Path, id: &str) -> Result<(), ScopeError> {
    let (mut conn, identity) = open_existing_http_db(home, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_http_session(&tx, id)?;
    refuse_active_native_turn(&tx, id)?;
    tx.execute("DELETE FROM messages WHERE session_id=?1", params![id])?;
    let changed = tx.execute(
        "UPDATE sessions SET message_count=0,updated_at=?1 WHERE id=?2 AND platform=?3",
        params![Utc::now().to_rfc3339(), id, HTTP_PLATFORM],
    )?;
    if changed != 1 {
        return Err(ScopeError::Conflict);
    }
    rebuild_search_index_if_present(&tx)?;
    if identify(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    tx.commit()?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    fn home() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        initialize_http_db(&path).unwrap();
        (temp, path)
    }

    fn seed(home: &Path) {
        let (conn, _) = open_existing_http_db(home, true).unwrap();
        for (id, platform, body) in [
            ("owned", "http", "syntheticuniqueword"),
            ("foreign", "cli", "foreignfixture"),
        ] {
            conn.execute("INSERT INTO sessions(id,model,platform,created_at,updated_at,title,message_count,system_prompt)
                VALUES(?1,'fixture',?2,'2020-01-01T00:00:00Z','2020-01-01T00:00:01Z','Original',1,'synthetic system')",params![id,platform]).unwrap();
            conn.execute(
                "INSERT INTO messages(session_id,role,content,created_at)
                VALUES(?1,'user',?2,'2020-01-01T00:00:02Z')",
                params![id, body],
            )
            .unwrap();
        }
    }

    #[test]
    fn native_title_cas_preserves_all_non_title_data_and_refuses_stale_or_active_turn() {
        let (_temp,home)=home();seed(&home);
        let before=snapshot_http_session(&home,"owned").unwrap();
        let (conn,_)=open_existing_http_db(&home,true).unwrap();
        let metadata=||conn.query_row("SELECT model,platform,created_at,updated_at,message_count,system_prompt FROM sessions WHERE id='owned'",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,String>(5)?))).unwrap();
        let original_metadata=metadata();
        conn.execute("CREATE TABLE nero_native_turn_claims(session_id TEXT PRIMARY KEY,claim_id TEXT NOT NULL,expires_at INTEGER NOT NULL)",[]).unwrap();
        conn.execute("INSERT INTO nero_native_turn_claims VALUES ('owned','fixture',?1)",params![Utc::now().timestamp()+60]).unwrap();
        assert!(matches!(rename_http_session_cas(&home,"owned",&before.identity,&before.revision,"New"),Err(ScopeError::Conflict)));
        conn.execute("UPDATE nero_native_turn_claims SET expires_at=0 WHERE session_id='owned'",[]).unwrap();
        for title in ["","  ","bad\nname",&"x".repeat(101)]{
            assert!(matches!(rename_http_session_cas(&home,"owned",&before.identity,&before.revision,title),Err(ScopeError::Invalid)));
        }
        assert!(matches!(rename_http_session_cas(&home,"foreign",&before.identity,&before.revision,"Denied"),Err(ScopeError::NotFound)));
        let after=rename_http_session_cas(&home,"owned",&before.identity,&before.revision,"New <title>").unwrap();
        assert_eq!(after.title.as_deref(),Some("New <title>"));assert_ne!(before.revision,after.revision);
        assert_eq!(metadata(),original_metadata);
        assert_eq!(after.messages.len(),before.messages.len());
        for (a,b) in after.messages.iter().zip(before.messages.iter()){
            assert_eq!((&a.id,&a.role,&a.content,&a.tool_call_id,&a.tool_calls,&a.created_at),(&b.id,&b.role,&b.content,&b.tool_call_id,&b.tool_calls,&b.created_at));
        }
        assert!(matches!(rename_http_session_cas(&home,"owned",&before.identity,&before.revision,"Stale"),Err(ScopeError::Conflict)));
        let foreign:String=conn.query_row("SELECT title FROM sessions WHERE id='foreign'",[],|r|r.get(0)).unwrap();assert_eq!(foreign,"Original");
    }

    #[test]
    fn rename_preserves_exact_metadata_and_rows_and_refuses_foreign() {
        let (_tmp, home) = home();
        seed(&home);
        let before = snapshot_http_session(&home, "owned").unwrap();
        rename_http_session(&home, "owned", "Changed").unwrap();
        let after = snapshot_http_session(&home, "owned").unwrap();
        assert_eq!(after.title.as_deref(), Some("Changed"));
        assert_eq!(after.messages[0].id, before.messages[0].id);
        assert_eq!(after.messages[0].content, before.messages[0].content);
        assert_eq!(after.messages[0].created_at, before.messages[0].created_at);
        assert_eq!(after.messages[0].tool_calls, before.messages[0].tool_calls);
        let (conn, _) = open_existing_http_db(&home, false).unwrap();
        let times: (String, String, String) = conn
            .query_row(
                "SELECT created_at,updated_at,system_prompt FROM sessions WHERE id='owned'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            times,
            (
                "2020-01-01T00:00:00Z".into(),
                "2020-01-01T00:00:01Z".into(),
                "synthetic system".into()
            )
        );
        for id in ["foreign", "absent", "../owned"] {
            assert_eq!(
                rename_http_session(&home, id, "Forbidden"),
                Err(ScopeError::NotFound)
            );
            assert_eq!(delete_http_session(&home, id), Err(ScopeError::NotFound));
            assert!(matches!(
                snapshot_http_session(&home, id),
                Err(ScopeError::NotFound)
            ));
        }
        let foreign_title: String = conn
            .query_row("SELECT title FROM sessions WHERE id='foreign'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(foreign_title, "Original");
    }

    #[test]
    fn delete_rolls_back_on_failure_and_removes_only_selected_rows_and_index() {
        let (_tmp, home) = home();
        seed(&home);
        {
            let (conn, _) = open_existing_http_db(&home, true).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER reject_owned_delete BEFORE DELETE ON sessions WHEN old.id='owned'
                BEGIN SELECT RAISE(ABORT,'synthetic abort'); END;",
            )
            .unwrap();
        }
        assert_eq!(
            delete_http_session(&home, "owned"),
            Err(ScopeError::Unavailable)
        );
        assert_eq!(
            snapshot_http_session(&home, "owned")
                .unwrap()
                .messages
                .len(),
            1
        );
        {
            let (conn, _) = open_existing_http_db(&home, true).unwrap();
            conn.execute("DROP TRIGGER reject_owned_delete", [])
                .unwrap();
        }
        delete_http_session(&home, "owned").unwrap();
        assert!(matches!(
            snapshot_http_session(&home, "owned"),
            Err(ScopeError::NotFound)
        ));
        let (conn, _) = open_existing_http_db(&home, false).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM messages WHERE session_id='foreign'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        let owned_index: i64 = conn
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'syntheticuniqueword'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(owned_index, 0);
        let foreign_index: i64 = conn
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'foreignfixture'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(foreign_index, 1);
    }

    #[test]
    fn guarded_native_receipt_veto_after_staged_rows_rolls_back_then_exact_success(){
        use std::cell::Cell;
        let (_tmp,home)=home();seed(&home);
        let (claim,before)=LegacyHttpTurnClaim::acquire(&home,"owned").unwrap();
        let result=vec![Message::user("New question"),Message::assistant("New answer")];
        let checks=Cell::new(0);
        let guarded=append_claimed_http_agent_result_with_guarded_receipt(&home,"owned",&before,"New question",&result,"fixture",claim.id(),
            &||{checks.set(checks.get()+1);checks.get()==1});
        assert!(matches!(guarded,Err(ScopeError::Conflict)));assert_eq!(checks.get(),2);
        assert_eq!(snapshot_http_session(&home,"owned").unwrap().revision,before.revision);
        claim.still_owned().unwrap();
        let guarded=append_claimed_http_agent_result_with_guarded_receipt(&home,"owned",&before,"New question",&result,"fixture",claim.id(),&||false);
        assert!(matches!(guarded,Err(ScopeError::Conflict)));
        let guarded=append_claimed_http_agent_result_with_guarded_receipt(&home,"owned",&before,"New question",&result,"fixture",claim.id(),&||panic!("synthetic guard failure"));
        assert!(matches!(guarded,Err(ScopeError::Conflict)));
        assert_eq!(snapshot_http_session(&home,"owned").unwrap().revision,before.revision);
        let saved=append_claimed_http_agent_result_with_guarded_receipt(&home,"owned",&before,"New question",&result,"fixture",claim.id(),&||true).unwrap();
        assert_eq!(saved.message_count(),before.messages.len()+2);assert!(saved.still_current(&home,"owned"));
    }
    #[test]
    fn held_acp_final_commit_gate_veto_after_source_and_database_checks_rolls_back(){
        use std::cell::Cell;
        let (_tmp,home)=home();seed(&home);
        let (claim,before)=LegacyHttpTurnClaim::acquire(&home,"owned").unwrap();
        let result=[Message::user("New question"),Message::assistant("New answer")];
        let checks=Cell::new(0);let attempted=Cell::new(0);
        let veto=append_claimed_http_agent_result_with_commit_gate(&home,"owned",&before,"New question",&result,"fixture",claim.id(),
            &||{checks.set(checks.get()+1);true},&|_|{assert_eq!(checks.get(),2);attempted.set(attempted.get()+1);Err(ScopeError::Conflict)});
        assert!(matches!(veto,Err(ScopeError::Conflict)));assert_eq!(attempted.get(),1);
        assert_eq!(snapshot_http_session(&home,"owned").unwrap().revision,before.revision);
        let no_commit=append_claimed_http_agent_result_with_commit_gate(&home,"owned",&before,"New question",&result,"fixture",claim.id(),&||true,&|_|Ok(()));
        assert!(matches!(no_commit,Err(ScopeError::Conflict)));
        assert_eq!(snapshot_http_session(&home,"owned").unwrap().revision,before.revision);
        let saved=append_claimed_http_agent_result_with_commit_gate(&home,"owned",&before,"New question",&result,"fixture",claim.id(),&||true,&|commit|commit()).unwrap();
        assert_eq!(saved.message_count(),before.messages.len()+2);assert!(saved.still_current(&home,"owned"));
    }
    #[test]
    fn append_cas_checks_identity_revision_and_preserves_existing_rows() {
        let (_tmp, home) = home();
        seed(&home);
        let before = snapshot_http_session(&home, "owned").unwrap();
        let count = append_http_turn(
            &home,
            "owned",
            &before.identity,
            &before.revision,
            "synthetic user",
            "synthetic assistant",
            None,
        )
        .unwrap();
        assert_eq!(count, 3);
        let newer = snapshot_http_session(&home, "owned").unwrap();
        assert_eq!(before.messages[0].id, newer.messages[0].id);
        assert_eq!(before.messages[0].created_at, newer.messages[0].created_at);
        assert_eq!(before.messages[0].content, newer.messages[0].content);
        assert_eq!(
            append_http_turn(
                &home,
                "owned",
                &before.identity,
                &before.revision,
                "stale",
                "stale",
                None
            ),
            Err(ScopeError::Conflict)
        );
        let turn = vec![
            Message::system("synthetic changed context"),
            Message::user("new request"),
            Message::assistant("new reply"),
        ];
        let n = append_http_agent_result(&home, "owned", &newer, "new request", &turn, "fixture")
            .unwrap();
        assert_eq!(n, 5);
        let final_snapshot = snapshot_http_session(&home, "owned").unwrap();
        assert_eq!(final_snapshot.messages[0].id, before.messages[0].id);
        assert_eq!(
            final_snapshot.messages[0].created_at,
            before.messages[0].created_at
        );
        let (_other, other) = super::tests::home();
        seed(&other);
        assert_eq!(
            append_http_turn(
                &other,
                "owned",
                &before.identity,
                &before.revision,
                "foreign",
                "foreign",
                None
            ),
            Err(ScopeError::Conflict)
        );
        delete_http_session(&home, "owned").unwrap();
        assert!(append_http_agent_result(
            &home,
            "owned",
            &final_snapshot,
            "new request",
            &turn,
            "fixture"
        )
        .is_err());
        assert!(matches!(
            snapshot_http_session(&home, "owned"),
            Err(ScopeError::NotFound)
        ));
    }

    #[test]
    fn first_initialization_rejects_linked_lock_and_malformed_existing_db() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("profile");
        std::fs::create_dir(&home).unwrap();
        let target = temp.path().join("unrelated");
        std::fs::write(&target, b"unchanged").unwrap();
        symlink(&target, home.join("sessions.init.lock")).unwrap();
        assert_eq!(initialize_http_db(&home), Err(ScopeError::Unavailable));
        assert!(!home.join("sessions.db").exists());
        assert_eq!(std::fs::read(&target).unwrap(), b"unchanged");
        std::fs::remove_file(home.join("sessions.init.lock")).unwrap();
        // Not our newly created DB: do not silently overwrite invalid data.
        std::fs::write(home.join("sessions.db"), b"bad").unwrap();
        assert_eq!(initialize_http_db(&home), Err(ScopeError::Unavailable));
        assert_eq!(std::fs::read(home.join("sessions.db")).unwrap(), b"bad");
    }

    #[test]
    fn unavailable_or_linked_db_fails_closed_and_never_creates_fresh_db() {
        let (_tmp, home) = home();
        seed(&home);
        let db_path = home.join("sessions.db");
        std::fs::rename(&db_path, home.join("original.db")).unwrap();
        assert!(matches!(
            open_existing_http_db(&home, false),
            Err(ScopeError::Unavailable)
        ));
        assert_eq!(
            rename_http_session(&home, "owned", "Not allowed"),
            Err(ScopeError::Unavailable)
        );
        assert!(!db_path.exists());
        symlink(home.join("original.db"), &db_path).unwrap();
        assert!(matches!(
            open_existing_http_db(&home, true),
            Err(ScopeError::Unavailable)
        ));
        assert_eq!(initialize_http_db(&home), Err(ScopeError::Unavailable));
        std::fs::remove_file(&db_path).unwrap();
        std::fs::rename(home.join("original.db"), &db_path).unwrap();
        let parent = home.join("profile-link");
        symlink(&home, &parent).unwrap();
        assert!(matches!(
            open_existing_http_db(&parent, true),
            Err(ScopeError::Unavailable)
        ));
        let sidecar = home.join("sessions.db-wal");
        symlink(&db_path, &sidecar).unwrap();
        assert!(matches!(
            open_existing_http_db(&home, false),
            Err(ScopeError::Unavailable)
        ));
        std::fs::remove_file(sidecar).unwrap();
        assert_eq!(
            snapshot_http_session(&home, "owned")
                .unwrap()
                .title
                .as_deref(),
            Some("Original")
        );
    }
}

//! Held owner-only persistent project/skill selection metadata. Neither
//! restoration nor approval here loads project/skill contents or grants a
//! provider, tool, worker, history replay or active composer capability.
//! Cooperative native SQLite lifecycle; no malicious same-UID DB guarantee.
use super::*;
use nero_config::{project_registry::ProjectStore, GatewayConfig};
use nero_skills::{selected_skill_metadata_current, PortableSkillRoster};
use serde::{Deserialize, Serialize};
use std::{os::unix::fs::MetadataExt, time::Instant};

// Exact DDL is itself checked. A malformed or partial schema is not absence.
// INSERT cleanup covers native create, external INSERT and INSERT OR REPLACE
// even if recursive triggers are disabled. Updates of stable row identity
// clear rather than propagate preferences; title/turn/history writes don't.
const TABLE:&str="CREATE TABLE nero_context_preference_v1 (session_id TEXT PRIMARY KEY NOT NULL, row_binding BLOB NOT NULL, generation TEXT NOT NULL, selection BLOB)";
const DELETE:&str="CREATE TRIGGER nero_context_preference_delete_v1 AFTER DELETE ON sessions BEGIN DELETE FROM nero_context_preference_v1 WHERE session_id=OLD.id; END";
const INSERT:&str="CREATE TRIGGER nero_context_preference_insert_v1 AFTER INSERT ON sessions BEGIN DELETE FROM nero_context_preference_v1 WHERE session_id=NEW.id; END";
const UPDATE:&str="CREATE TRIGGER nero_context_preference_identity_v1 AFTER UPDATE OF id,platform,created_at ON sessions WHEN OLD.id IS NOT NEW.id OR OLD.platform IS NOT NEW.platform OR OLD.created_at IS NOT NEW.created_at BEGIN DELETE FROM nero_context_preference_v1 WHERE session_id=OLD.id OR session_id=NEW.id; END";
const SCHEMA: [(&str, &str, &str); 4] = [
    ("nero_context_preference_v1", "table", TABLE),
    ("nero_context_preference_delete_v1", "trigger", DELETE),
    ("nero_context_preference_insert_v1", "trigger", INSERT),
    ("nero_context_preference_identity_v1", "trigger", UPDATE),
];
const MAX_PAYLOAD: usize = 4096;
const TTL: Duration = Duration::from_secs(60);
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    version: u8,
    project: String,
    skill: String,
    project_proof: [u8; 32],
    skill_proof: [u8; 32],
    config_proof: [u8; 32],
}
#[derive(Clone, PartialEq, Eq)]
struct Stored {
    binding: Vec<u8>,
    generation: String,
    selection: Option<Vec<u8>>,
}
#[derive(PartialEq, Eq)]
struct Current {
    binding: [u8; 32],
    stored: Option<Stored>,
}
/// Owner-only status. Stale selections never disclose old private metadata.
#[derive(Clone, PartialEq, Eq)]
pub enum PreferenceStatus {
    Absent,
    Current { project: String, skill: String },
    Stale,
}
/// All private profile/DB/sidecars must be strictly owner-only. No metadata
/// access through the broader compatibility store's permissive read modes.
fn private_identity(home: &Path) -> Result<SessionDbIdentity, ScopeError> {
    let identity = identify(home)?;
    let owner = rustix::process::geteuid().as_raw();
    let dir = std::fs::symlink_metadata(home).map_err(|_| ScopeError::Unavailable)?;
    if dir.uid() != owner || dir.mode() & 0o7777 != 0o700 {
        return Err(ScopeError::Unavailable);
    }
    for (name, required) in [
        ("sessions.db", true),
        ("sessions.db-wal", false),
        ("sessions.db-shm", false),
        ("sessions.db-journal", false),
    ] {
        match std::fs::symlink_metadata(home.join(name)) {
            Ok(meta)
                if meta.is_file()
                    && meta.uid() == owner
                    && meta.nlink() == 1
                    && meta.mode() & 0o7777 == 0o600 => {}
            Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(ScopeError::Unavailable),
        }
    }
    if identify(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    Ok(identity)
}
fn open(home: &Path, writable: bool) -> Result<(Connection, SessionDbIdentity), ScopeError> {
    let before = private_identity(home)?;
    let (conn, identity) = open_existing_http_db(home, writable)?;
    if identity != before || private_identity(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    Ok((conn, identity))
}
fn schema(conn: &Connection) -> Result<bool, ScopeError> {
    let mut count = 0;
    for (name, kind, ddl) in SCHEMA {
        let actual: Option<(String, String)> = conn
            .query_row(
                "SELECT type,sql FROM sqlite_master WHERE name=?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((actual_kind, sql)) = actual {
            if actual_kind != kind || sql != ddl {
                return Err(ScopeError::Unavailable);
            }
            count += 1;
        }
    }
    // The expected PRIMARY KEY autoindex is the ONLY other associated
    // object. An extra trigger/index attached to our table is not harmless:
    // e.g. an INSERT trigger could mutate an independently owned sibling.
    // Check every associated schema object before read/write, not just the
    // four expected object names. No arbitrary SQL is inspected or executed.
    let (associated,expected):(i64,i64)=conn.query_row(
        "SELECT COUNT(*),COALESCE(SUM(CASE WHEN (name='nero_context_preference_v1' AND type='table') OR
            (name='sqlite_autoindex_nero_context_preference_v1_1' AND type='index' AND sql IS NULL)
            THEN 1 ELSE 0 END),0) FROM sqlite_master WHERE tbl_name='nero_context_preference_v1'",
        [],|r|Ok((r.get(0)?,r.get(1)?)))?;
    match (count, associated, expected) {
        (0, 0, 0) => Ok(false),
        (4, 2, 2) => Ok(true),
        _ => Err(ScopeError::Unavailable),
    }
}
fn install_schema(conn: &Connection) -> Result<(), ScopeError> {
    if !schema(conn)? {
        for (_, _, ddl) in SCHEMA {
            conn.execute_batch(ddl)?;
        }
    }
    if !schema(conn)? {
        return Err(ScopeError::Unavailable);
    }
    Ok(())
}
// SQLite's data_version is connection-relative. Compare on the SAME
// retained read-only connection, never on the new writer. This is a
// conservative live review guard even before any preference schema exists.
// It intentionally invalidates pending reviews on unrelated DB commits too.
fn data_version(conn: &Connection) -> Result<i64, ScopeError> {
    Ok(conn.query_row("PRAGMA main.data_version", [], |r| r.get(0))?)
}
fn row_binding(
    conn: &Connection,
    identity: &SessionDbIdentity,
    session: &str,
) -> Result<[u8; 32], ScopeError> {
    require_http_session(conn, session)?;
    let (rowid,created):(i64,String)=conn.query_row(
        "SELECT rowid,created_at FROM sessions WHERE id=?1 AND platform=?2 AND length(created_at)<=128",
        params![session,HTTP_PLATFORM],|r|Ok((r.get(0)?,r.get(1)?)),
    )?;
    if created.is_empty() {
        return Err(ScopeError::Unavailable);
    }
    let encoded = serde_json::to_vec(&(
        &identity.profile,
        identity.root_dev,
        identity.root_ino,
        identity.db_dev,
        identity.db_ino,
        session,
        rowid,
        created,
    ))
    .map_err(|_| ScopeError::Unavailable)?;
    let mut hash = Sha256::new();
    hash.update(b"nero-context-preference-session-v1\0");
    hash.update(encoded);
    Ok(hash.finalize().into())
}
fn current(
    conn: &Connection,
    identity: &SessionDbIdentity,
    session: &str,
) -> Result<Current, ScopeError> {
    let binding = row_binding(conn, identity, session)?;
    let stored = if schema(conn)? {
        // Bound each SQLite value BEFORE materializing it. Invalid data
        // cannot silently be interpreted as a cleared or absent selection.
        conn.query_row("SELECT row_binding,generation,selection FROM nero_context_preference_v1 WHERE session_id=?1",
            [session],|r|{
                use rusqlite::types::ValueRef;
                let binding=match r.get_ref(0)?{ValueRef::Blob(b) if b.len()==32=>b.to_vec(),_=>return Err(rusqlite::Error::InvalidQuery)};
                let generation=match r.get_ref(1)?{ValueRef::Text(b) if b.len()==36=>std::str::from_utf8(b).map_err(|_|rusqlite::Error::InvalidQuery)?.to_owned(),_=>return Err(rusqlite::Error::InvalidQuery)};
                if uuid::Uuid::parse_str(&generation).is_err(){return Err(rusqlite::Error::InvalidQuery);}
                let selection=match r.get_ref(2)?{ValueRef::Null=>None,ValueRef::Blob(b) if b.len()<=MAX_PAYLOAD=>Some(b.to_vec()),_=>return Err(rusqlite::Error::InvalidQuery)};
                Ok(Stored{binding,generation,selection})
            }).optional()?
    } else {
        None
    };
    if stored
        .as_ref()
        .is_some_and(|s| s.binding.as_slice() != binding.as_slice())
    {
        return Err(ScopeError::Conflict);
    }
    Ok(Current { binding, stored })
}
fn selected_config(home: &Path) -> Result<(GatewayConfig, [u8; 32]), ScopeError> {
    let raw = nero_config::private_file::read_private_file(&home.join("config.yaml"))
        .map_err(|_| ScopeError::Unavailable)?
        .ok_or(ScopeError::Unavailable)?;
    let config: GatewayConfig =
        serde_yaml::from_slice(&raw).map_err(|_| ScopeError::Unavailable)?;
    nero_config::reviewed_local::reviewed_local_destination(&config).ok_or(ScopeError::Conflict)?;
    if !config.skills.policy_available {
        return Err(ScopeError::Conflict);
    }
    let proof = nero_config::private_file::selected_context_config_fingerprint(home, &config)
        .ok_or(ScopeError::Conflict)?;
    Ok((config, proof))
}
fn selection_current(home: &Path, s: &Selection) -> bool {
    if s.version != 1
        || s.project.is_empty()
        || s.project.len() > 128
        || s.skill.is_empty()
        || s.skill.len() > 256
    {
        return false;
    }
    let Ok((config, proof)) = selected_config(home) else {
        return false;
    };
    proof == s.config_proof
        && ProjectStore::open(home)
            .and_then(|store| store.selected_project_metadata_fingerprint(&s.project))
            .is_ok_and(|p| p == s.project_proof)
        && selected_skill_metadata_current(home, &config.skills, &s.skill, &s.skill_proof)
        && selected_config(home).is_ok_and(|(_, last)| last == proof)
}
fn decode(stored: &Stored) -> Result<Option<Selection>, ScopeError> {
    stored
        .selection
        .as_ref()
        .map(|raw| {
            let s: Selection = serde_json::from_slice(raw).map_err(|_| ScopeError::Unavailable)?;
            if s.version != 1 {
                return Err(ScopeError::Unavailable);
            }
            Ok(s)
        })
        .transpose()
}
/// Exact held absence of a remembered session project/skill selection.
/// Retains actual row binding and absent/tombstone generation; never
/// enumerates or opens project/skill content. No execution or grant.
pub struct AbsentContextPreference{
    home:PathBuf,session:String,identity:SessionDbIdentity,expected:Current,
    observer:std::sync::Mutex<Option<(Connection,i64)>>,
}
impl AbsentContextPreference{
    pub fn capture(home:&Path,session:&str)->Result<Self,ScopeError>{
        let (mut conn,identity)=open(home,false)?;
        let observed=data_version(&conn)?;
        let tx=conn.transaction()?;
        let expected=current(&tx,&identity,session)?;
        if expected.stored.as_ref().map(decode).transpose()?.flatten().is_some()
            ||private_identity(home)?!=identity{return Err(ScopeError::Conflict);}
        tx.commit()?;
        if data_version(&conn)?!=observed{return Err(ScopeError::Conflict);}
        Ok(Self{home:home.to_owned(),session:session.to_owned(),identity,expected,observer:std::sync::Mutex::new(Some((conn,observed)))})
    }
    pub fn still_current(&self)->bool{
        (||->Result<bool,ScopeError>{
            let (mut conn,identity)=open(&self.home,false)?;
            let tx=conn.transaction()?;
            let same=self.matches_in_transaction(&tx,&self.home,&identity,&self.session)?;
            tx.commit()?;
            Ok(same)
        })().unwrap_or(false)
    }
    /// Pending ticket/review protects against exact same-row ABA using a
    /// single idle observer. No transaction held while waiting for owner.
    pub fn pending_current(&self)->bool{
        let Ok(slot)=self.observer.lock()else{return false;};
        let Some((conn,version))=slot.as_ref()else{return false;};
        data_version(conn).ok()==Some(*version)&&self.still_current()&&data_version(conn).ok()==Some(*version)
    }
    /// Trusted native claim writer only, under its existing IMMEDIATE
    /// transaction before any claim mutation. Check SAME observer generation
    /// and exact selected absence using that writer, not a new DB transaction.
    pub fn verify_pending_claim(&self,conn:&Connection,home:&Path,identity:&SessionDbIdentity,session:&str)->bool{
        let Ok(slot)=self.observer.lock()else{return false;};
        let Some((observer,version))=slot.as_ref()else{return false;};
        data_version(observer).ok()==Some(*version)
            &&self.matches_in_transaction(conn,home,identity,session).unwrap_or(false)
            &&data_version(observer).ok()==Some(*version)
    }
    /// Called only after actual exact native claim publication. Own writer
    /// changes data_version, so drop the pending observer, retain immutable
    /// generation/row identity for active verification. No renewal/rebase.
    pub fn release_pending_after_claim(&self)->bool{self.observer.lock().is_ok_and(|mut p|p.take().is_some())}
    pub(super) fn matches_in_transaction(&self,conn:&Connection,home:&Path,identity:&SessionDbIdentity,session:&str)
        ->Result<bool,ScopeError>{
        if home!=self.home||session!=self.session||identity!=&self.identity||private_identity(home)?!=*identity{return Ok(false);}
        Ok(current(conn,identity,session)?==self.expected)
    }
}
/// Read only selected owner metadata; no schema creation, content read of
/// project/skill, provider connection, or auto-renewal. Unknown/stale/broken
/// state is distinct from absence.
pub fn preference_status(home: &Path, session: &str) -> Result<PreferenceStatus, ScopeError> {
    let (mut conn, identity) = open(home, false)?;
    let tx = conn.transaction()?;
    let selected = current(&tx, &identity, session)?;
    let result = match selected.stored.as_ref().map(decode).transpose()?.flatten() {
        None => PreferenceStatus::Absent,
        Some(s) if selection_current(home, &s) => PreferenceStatus::Current {
            project: s.project,
            skill: s.skill,
        },
        Some(_) => PreferenceStatus::Stale,
    };
    if private_identity(home)? != identity {
        return Err(ScopeError::Conflict);
    }
    tx.commit()?;
    Ok(result)
}
// Trusted synchronous admission guards must not unwind a transaction or
// poison the owner controller. A panic is a refusal, never an approval.
fn checked_guard(guard: &impl Fn() -> bool) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| guard())).unwrap_or(false)
}
// Last precommit boundary: finish all potentially substantial selected
// metadata/filesystem verification BEFORE the loaded-host admission guard.
// Check expiry AFTER that guard, which may itself take time. The successful
// return leads directly to tx.commit(), without further I/O or rechecks.
fn final_commit_gate(
    verify: impl FnOnce() -> Result<bool, ScopeError>,
    guard: &impl Fn() -> bool,
    expires: Instant,
) -> Result<(), ScopeError> {
    if !verify()? || !checked_guard(guard) || expires <= Instant::now() {
        return Err(ScopeError::Conflict);
    }
    Ok(())
}

/// A one-use opaque pending owner review, never a grant. Host must present
/// exact selected metadata and obtain separate affirmative approval. It
/// pins current full selected conversation revision for the mutation only;
/// persisted selection remains independent of later ordinary turns/title.
pub struct PreferenceReview {
    home: PathBuf,
    session: String,
    identity: SessionDbIdentity,
    revision: [u8; 32],
    before: Current,
    // No transaction/cursor is retained while waiting for owner review.
    // Keep one idle read-only observer solely for data_version continuity.
    observer: Connection,
    observed_version: i64,
    selection: Option<Selection>,
    destination: Option<String>,
    expires: Instant,
}
impl PreferenceReview {
    fn base(
        home: &Path,
        session: &str,
        snapshot: &HttpSessionSnapshot,
    ) -> Result<Self, ScopeError> {
        let (mut conn, identity) = open(home, false)?;
        if identity != snapshot.identity {
            return Err(ScopeError::Conflict);
        }
        let observed_version = data_version(&conn)?;
        let tx = conn.transaction()?;
        let observed = read_snapshot(&tx, identity.clone(), session)?;
        if observed.revision != snapshot.revision {
            return Err(ScopeError::Conflict);
        }
        refuse_active_native_turn(&tx, session)?;
        let before = current(&tx, &identity, session)?;
        // Unknown payload/version is not a valid replaceable old selection.
        if let Some(stored) = &before.stored {
            decode(stored)?;
        }
        if private_identity(home)? != identity {
            return Err(ScopeError::Conflict);
        }
        tx.commit()?;
        if data_version(&conn)? != observed_version {
            return Err(ScopeError::Conflict);
        }
        Ok(Self {
            home: home.into(),
            session: session.into(),
            identity,
            revision: snapshot.revision,
            before,
            observer: conn,
            observed_version,
            selection: None,
            destination: None,
            expires: Instant::now() + TTL,
        })
    }
    /// Owner explicitly selects from an already checked local roster. The
    /// roster is not rescanned and the selected document is not opened.
    pub fn prepare_set(
        home: &Path,
        session: &str,
        snapshot: &HttpSessionSnapshot,
        project: &str,
        skill: &str,
        roster: &PortableSkillRoster,
    ) -> Result<Self, ScopeError> {
        let mut review = Self::base(home, session, snapshot)?;
        let (config, config_proof) = selected_config(home)?;
        let project_proof = ProjectStore::open(home)
            .and_then(|s| s.selected_project_metadata_fingerprint(project))
            .map_err(|_| ScopeError::Conflict)?;
        let skill_proof = roster
            .selected_metadata_fingerprint(home, &config.skills, skill)
            .map_err(|_| ScopeError::Conflict)?;
        let selection = Selection {
            version: 1,
            project: project.into(),
            skill: skill.into(),
            project_proof,
            skill_proof,
            config_proof,
        };
        let route = nero_config::reviewed_local::reviewed_local_destination(&config)
            .ok_or(ScopeError::Conflict)?;
        review.destination = Some(format!("{} · {}", route.base, route.route));
        if !selection_current(home, &selection) {
            return Err(ScopeError::Conflict);
        }
        review.selection = Some(selection);
        if !review.still_current() {
            return Err(ScopeError::Conflict);
        }
        Ok(review)
    }
    /// Explicit clear of current or stale metadata; no requirement that
    /// the selected project, skill or provider still exists. Foreign/malformed
    /// storage remains unavailable; never broad-delete an unknown record.
    pub fn prepare_clear(
        home: &Path,
        session: &str,
        snapshot: &HttpSessionSnapshot,
    ) -> Result<Self, ScopeError> {
        let review = Self::base(home, session, snapshot)?;
        if let Some(stored) = &review.before.stored {
            decode(stored)?;
        }
        Ok(review)
    }
    pub fn session(&self) -> &str {
        &self.session
    }
    pub fn proposed(&self) -> Option<(&str, &str, &str)> {
        // No old route/selection projection from an expired/stale review.
        if !self.still_current() {
            return None;
        }
        self.selection
            .as_ref()
            .zip(self.destination.as_deref())
            .map(|(s, d)| (s.project.as_str(), s.skill.as_str(), d))
    }
    pub fn still_current(&self) -> bool {
        if self.expires <= Instant::now()
            || data_version(&self.observer).ok() != Some(self.observed_version)
        {
            return false;
        }
        let result = (|| -> Result<bool, ScopeError> {
            let (mut conn, identity) = open(&self.home, false)?;
            if identity != self.identity {
                return Ok(false);
            }
            let tx = conn.transaction()?;
            let snap = read_snapshot(&tx, identity.clone(), &self.session)?;
            refuse_active_native_turn(&tx, &self.session)?;
            let same = snap.revision == self.revision
                && current(&tx, &identity, &self.session)? == self.before
                && self
                    .selection
                    .as_ref()
                    .is_none_or(|s| selection_current(&self.home, s))
                && private_identity(&self.home)? == identity;
            tx.commit()?;
            Ok(same
                && self.expires > Instant::now()
                && data_version(&self.observer)? == self.observed_version)
        })();
        result.unwrap_or(false)
    }
    /// Trusted owner boundary only. Consumes the review; no other caller
    /// can directly write a selection or invent a stored fingerprint.
    pub fn approve(self) -> Result<(), ScopeError> {
        self.approve_if(|| true)
    }
    /// Optional trusted synchronous admission recheck at the writer
    /// boundary. No await, provider, nested DB transaction or user callback.
    /// The held UI uses this to ensure its exact loaded route/profile is
    /// still current even for a stale-selection Clear.
    pub fn approve_if(self, guard: impl Fn() -> bool) -> Result<(), ScopeError> {
        if !checked_guard(&guard) || !self.still_current() {
            return Err(ScopeError::Conflict);
        }
        let (mut conn, identity) = open(&self.home, true)?;
        if identity != self.identity {
            return Err(ScopeError::Conflict);
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The writer reservation is now acquired but no page has changed.
        // An exact-clone INSERT OR REPLACE after the owner saw an absent
        // preference cannot be hidden by identical row/metadata bytes. A
        // cooperating writer cannot commit between this check and our write.
        if data_version(&self.observer)? != self.observed_version {
            return Err(ScopeError::Conflict);
        }
        let snapshot = read_snapshot(&tx, identity.clone(), &self.session)?;
        refuse_active_native_turn(&tx, &self.session)?;
        if !checked_guard(&guard)
            || snapshot.revision != self.revision
            || current(&tx, &identity, &self.session)? != self.before
            || self.expires <= Instant::now()
        {
            return Err(ScopeError::Conflict);
        }
        if self
            .selection
            .as_ref()
            .is_some_and(|s| !selection_current(&self.home, s))
        {
            return Err(ScopeError::Conflict);
        }
        install_schema(&tx)?;
        let payload = self
            .selection
            .as_ref()
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|_| ScopeError::Unavailable)?;
        if payload.as_ref().is_some_and(|p| p.len() > MAX_PAYLOAD) {
            return Err(ScopeError::Invalid);
        }
        // A cleared selection retains a fresh tombstone generation: absent
        // -> set -> clear cannot authorize an earlier absent-state review.
        tx.execute("INSERT INTO nero_context_preference_v1(session_id,row_binding,generation,selection) VALUES(?1,?2,?3,?4)
            ON CONFLICT(session_id) DO UPDATE SET row_binding=excluded.row_binding,generation=excluded.generation,selection=excluded.selection",
            params![self.session,self.before.binding.as_slice(),uuid::Uuid::new_v4().to_string(),payload])?;
        final_commit_gate(
            || {
                // Pin selected metadata first, then the actual private DB
                // identity. The loaded host guard must be last, even for Clear.
                Ok(self
                    .selection
                    .as_ref()
                    .is_none_or(|s| selection_current(&self.home, s))
                    && private_identity(&self.home)? == identity)
            },
            &guard,
            self.expires,
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
    };
    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        project: PathBuf,
        doc: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let home = root.join("profile");
            let project = root.join("project");
            nero_config::private_file::ensure_private_directory(&home).unwrap();
            fs::create_dir(&project).unwrap();
            fs::set_permissions(&project, fs::Permissions::from_mode(0o700)).unwrap();
            let leaf = home.join("skills/review/alpha");
            for path in [
                home.join("skills"),
                home.join("skills/review"),
                leaf.clone(),
            ] {
                fs::create_dir(&path).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let doc = leaf.join("SKILL.md");
            // Deliberately invalid UTF-8, not a playable prompt. Remembering
            // metadata must not parse/open the body or call the skill loader.
            nero_config::private_file::write_private_file(
                &doc,
                b"invalid UTF8 \xff secret synthetic sentinel",
            )
            .unwrap();
            // A root context file that actual context review refuses.
            symlink(&doc, project.join("AGENTS.md")).unwrap();
            nero_config::private_file::write_private_file(&home.join("config.yaml"),
                br#"{"model":"local:fixture","native_reviewed_agent":true,"llm_providers":{"local":{"base_url":"http://127.0.0.1:9/v1"}}}"#).unwrap();
            initialize_http_db(&home).unwrap();
            create_http_session(&home, "owned", "Owned", None).unwrap();
            create_http_session(&home, "other", "Other", None).unwrap();
            let store = ProjectStore::open(&home).unwrap();
            store
                .register_reviewed(store.review("project-k", "Project K", &project).unwrap())
                .unwrap();
            Self {
                _dir: dir,
                home,
                project,
                doc,
            }
        }
        fn snapshot(&self) -> HttpSessionSnapshot {
            snapshot_http_session(&self.home, "owned").unwrap()
        }
        fn set(&self) -> PreferenceReview {
            let (config, _) = selected_config(&self.home).unwrap();
            let roster = PortableSkillRoster::prepare(&self.home, &config.skills).unwrap();
            PreferenceReview::prepare_set(
                &self.home,
                "owned",
                &self.snapshot(),
                "project-k",
                "review/alpha",
                &roster,
            )
            .unwrap()
        }
        fn clear(&self) -> PreferenceReview {
            PreferenceReview::prepare_clear(&self.home, "owned", &self.snapshot()).unwrap()
        }
        fn status(&self) -> PreferenceStatus {
            preference_status(&self.home, "owned").unwrap()
        }
        fn conn(&self) -> Connection {
            open(&self.home, true).unwrap().0
        }
    }

    #[test]
    fn remembered_context_metadata_survives_fresh_store_and_ordinary_turn_without_reading_bodies() {
        let f = Fixture::new();
        assert!(matches!(f.status(), PreferenceStatus::Absent));
        assert!(!schema(&f.conn()).unwrap());
        let review = f.set();
        assert_eq!(
            review.proposed(),
            Some((
                "project-k",
                "review/alpha",
                "http://127.0.0.1:9/v1 · local:fixture"
            ))
        );
        assert!(review.still_current());
        drop(review); // cancellation leaves no schema or mutation
        assert!(!schema(&f.conn()).unwrap());
        let mut expired = f.set();
        expired.expires = Instant::now();
        assert!(expired.proposed().is_none());
        assert!(expired.approve().is_err());
        assert!(!schema(&f.conn()).unwrap());
        f.set().approve().unwrap();
        assert!(
            matches!(f.status(),PreferenceStatus::Current{project,skill} if project=="project-k"&&skill=="review/alpha")
        );
        assert!(matches!(
            preference_status(&f.home, "other").unwrap(),
            PreferenceStatus::Absent
        ));
        let snap = f.snapshot();
        append_http_turn(
            &f.home,
            "owned",
            &snap.identity,
            &snap.revision,
            "synthetic question",
            "synthetic answer",
            None,
        )
        .unwrap();
        rename_http_session(&f.home, "owned", "Renamed").unwrap();
        clear_http_history(&f.home, "owned").unwrap();
        assert!(matches!(f.status(), PreferenceStatus::Current { .. }));
        let stored: Vec<u8> = f
            .conn()
            .query_row(
                "SELECT selection FROM nero_context_preference_v1 WHERE session_id='owned'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let text = String::from_utf8(stored).unwrap();
        assert!(
            !text.contains("synthetic sentinel")
                && !text.contains("synthetic answer")
                && !text.contains("127.0.0.1")
                && !text.contains(f.project.to_str().unwrap())
        );
        assert!(nero_skills::FileSkillStore::new(f.home.join("skills"))
            .reviewed_prompt_at("review/alpha", &GatewayConfig::default().skills)
            .is_err());
        assert!(ProjectStore::open(&f.home)
            .unwrap()
            .project_context("project-k")
            .is_err());
    }

    #[test]
    fn held_profile_absence_witness_rejects_generation_aba_and_exact_clone(){
        let f=Fixture::new();
        let absent=AbsentContextPreference::capture(&f.home,"owned").unwrap();
        assert!(absent.pending_current());
        f.set().approve().unwrap();
        assert!(AbsentContextPreference::capture(&f.home,"owned").is_err());
        f.clear().approve().unwrap();
        assert!(!absent.pending_current()&&!absent.still_current());
        let cleared=AbsentContextPreference::capture(&f.home,"owned").unwrap();
        assert!(cleared.pending_current());
        // An identical DB row rewrite can leave the exact transcript and
        // tombstone semantically the same. The held pending observer must
        // reject another connection's real write anyway.
        f.conn().execute("UPDATE nero_context_preference_v1 SET generation=generation WHERE session_id='owned'",[]).unwrap();
        // SQLite may optimize a no-op update, so exercise a real two-step
        // transaction rewriting a tombstone generation back to exact bytes.
        let old:String=f.conn().query_row("SELECT generation FROM nero_context_preference_v1 WHERE session_id='owned'",[],|r|r.get(0)).unwrap();
        let mut conn=f.conn();let tx=conn.transaction().unwrap();
        tx.execute("UPDATE nero_context_preference_v1 SET generation=?1 WHERE session_id='owned'",[uuid::Uuid::new_v4().to_string()]).unwrap();
        tx.execute("UPDATE nero_context_preference_v1 SET generation=?1 WHERE session_id='owned'",[old]).unwrap();
        tx.commit().unwrap();
        assert!(cleared.still_current());assert!(!cleared.pending_current());
    }

    #[test]
    fn remembered_context_generation_cas_refuses_absence_aba_stale_snapshot_claim_and_recreated_row(
    ) {
        let f = Fixture::new();
        let absent = f.set();
        f.set().approve().unwrap();
        f.clear().approve().unwrap();
        assert!(matches!(f.status(), PreferenceStatus::Absent));
        assert!(absent.approve().is_err()); // generation tombstone defeats absent -> set -> clear
        let old = f.set();
        rename_http_session(&f.home, "owned", "Changed after review").unwrap();
        assert!(old.approve().is_err());
        let old = f.set();
        let (claim, _) = LegacyHttpTurnClaim::acquire(&f.home, "owned").unwrap();
        assert!(old.approve().is_err());
        assert!(PreferenceReview::prepare_clear(&f.home, "owned", &f.snapshot()).is_err());
        drop(claim);
        f.set().approve().unwrap();
        let old = f.clear();
        delete_http_session(&f.home, "owned").unwrap();
        create_http_session(&f.home, "owned", "New row, same ID", None).unwrap();
        assert!(old.approve().is_err());
        assert!(matches!(f.status(), PreferenceStatus::Absent));
        f.set().approve().unwrap();
        // Even generic INSERT OR REPLACE (SQLite delete trigger behavior
        // varies with recursive_triggers) must clear the previous selection.
        f.conn().execute("INSERT OR REPLACE INTO sessions(id,platform,created_at,updated_at,title,message_count) VALUES('owned','http','replacement','replacement','Replacement',0)",[]).unwrap();
        assert!(matches!(f.status(), PreferenceStatus::Absent));
    }

    #[test]
    fn remembered_context_absent_review_refuses_exact_clone_replacement_with_or_without_schema() {
        for has_schema in [false, true] {
            let f = Fixture::new();
            if has_schema {
                let snap = snapshot_http_session(&f.home, "other").unwrap();
                PreferenceReview::prepare_clear(&f.home, "other", &snap)
                    .unwrap()
                    .approve()
                    .unwrap();
            }
            assert_eq!(schema(&f.conn()).unwrap(), has_schema);
            assert!(matches!(f.status(), PreferenceStatus::Absent));
            let pending = f.set();
            let before = f.snapshot();
            // Explicit identical rowid, created_at, all metadata fields.
            // The full conversation snapshot is deliberately unchanged.
            f.conn().execute("INSERT OR REPLACE INTO sessions(rowid,id,model,platform,created_at,updated_at,title,message_count,system_prompt)
                SELECT rowid,id,model,platform,created_at,updated_at,title,message_count,system_prompt FROM sessions WHERE id='owned'",[]).unwrap();
            assert_eq!(before.revision, f.snapshot().revision);
            assert!(matches!(f.status(), PreferenceStatus::Absent));
            assert!(!pending.still_current());
            assert!(pending.approve().is_err());
            assert!(matches!(f.status(), PreferenceStatus::Absent));
            // Fresh explicit review still works, proving protection isn't a
            // persistent lock or broad refusal after legitimate mutation.
            f.set().approve().unwrap();
            assert!(matches!(f.status(), PreferenceStatus::Current { .. }));
        }
    }

    #[test]
    fn remembered_context_final_gate_orders_filesystem_then_guard_then_expiry() {
        let stage = std::cell::Cell::new(0);
        assert!(final_commit_gate(
            || {
                assert_eq!(stage.get(), 0);
                stage.set(1);
                Ok(true)
            },
            &|| {
                assert_eq!(stage.get(), 1);
                stage.set(2);
                false
            },
            Instant::now() + Duration::from_secs(1)
        )
        .is_err());
        assert_eq!(stage.get(), 2);
        // An expired deadline can never be rescued by a guard which returns
        // true; verify and callback occur in order, then TTL is checked.
        stage.set(0);
        assert!(final_commit_gate(
            || {
                stage.set(1);
                Ok(true)
            },
            &|| {
                assert_eq!(stage.get(), 1);
                stage.set(2);
                true
            },
            Instant::now()
        )
        .is_err());
        assert_eq!(stage.get(), 2);
        // Expiry *during* a legitimate slow final callback also refuses.
        let deadline = Instant::now() + Duration::from_millis(2);
        assert!(final_commit_gate(
            || Ok(true),
            &|| {
                while Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(1));
                }
                true
            },
            deadline
        )
        .is_err());
        stage.set(0);
        assert!(final_commit_gate(
            || Ok(false),
            &|| {
                stage.set(1);
                true
            },
            Instant::now() + Duration::from_secs(1)
        )
        .is_err());
        assert_eq!(stage.get(), 0);
        assert!(final_commit_gate(
            || Ok(true),
            &|| panic!("synthetic admission refusal"),
            Instant::now() + Duration::from_secs(1)
        )
        .is_err());
    }

    #[test]
    fn remembered_context_trusted_final_admission_refusal_rolls_back_even_schema_creation() {
        let f = Fixture::new();
        let sibling_before = snapshot_http_session(&f.home, "other").unwrap();
        let guard_calls = std::cell::Cell::new(0);
        let result = f.set().approve_if(|| {
            let n = guard_calls.get() + 1;
            guard_calls.set(n);
            n < 3
        });
        assert!(result.is_err());
        assert_eq!(guard_calls.get(), 3);
        assert!(!schema(&f.conn()).unwrap());
        assert!(matches!(f.status(), PreferenceStatus::Absent));
        assert_eq!(
            sibling_before.revision,
            snapshot_http_session(&f.home, "other").unwrap().revision
        );
        f.set().approve().unwrap();
        PreferenceReview::prepare_clear(&f.home, "other", &sibling_before)
            .unwrap()
            .approve()
            .unwrap();
        let sibling_preference = {
            let (conn, identity) = open(&f.home, false).unwrap();
            current(&conn, &identity, "other").unwrap()
        };
        // Existing table: a final callback panic is a veto, never a
        // committed Clear or a change to independent session metadata.
        guard_calls.set(0);
        assert!(f
            .clear()
            .approve_if(|| {
                let n = guard_calls.get() + 1;
                guard_calls.set(n);
                if n == 3 {
                    panic!("synthetic final gate panic");
                }
                true
            })
            .is_err());
        assert_eq!(guard_calls.get(), 3);
        assert!(matches!(f.status(), PreferenceStatus::Current { .. }));
        assert_eq!(
            sibling_before.revision,
            snapshot_http_session(&f.home, "other").unwrap().revision
        );
        let (conn, identity) = open(&f.home, false).unwrap();
        assert!(current(&conn, &identity, "other").unwrap() == sibling_preference);
    }

    #[test]
    fn remembered_context_schema_refuses_extra_associated_objects_and_no_sibling_side_effect() {
        let f = Fixture::new();
        f.set().approve().unwrap();
        let before = snapshot_http_session(&f.home, "other").unwrap();
        let pending = f.clear();
        f.conn().execute_batch("CREATE TRIGGER unexpected_context_side_effect AFTER UPDATE ON nero_context_preference_v1
            BEGIN UPDATE sessions SET title='unexpected sibling write' WHERE id='other'; END").unwrap();
        assert!(preference_status(&f.home, "owned").is_err());
        assert!(pending.approve().is_err());
        assert!(PreferenceReview::prepare_clear(&f.home, "owned", &f.snapshot()).is_err());
        assert_eq!(
            before.revision,
            snapshot_http_session(&f.home, "other").unwrap().revision
        );
        f.conn()
            .execute_batch(
                "DROP TRIGGER unexpected_context_side_effect;
            CREATE INDEX unexpected_context_index ON nero_context_preference_v1(generation)",
            )
            .unwrap();
        assert!(preference_status(&f.home, "owned").is_err());
        assert!(PreferenceReview::prepare_clear(&f.home, "owned", &f.snapshot()).is_err());
        f.conn()
            .execute_batch("DROP INDEX unexpected_context_index")
            .unwrap();
        assert!(matches!(f.status(), PreferenceStatus::Current { .. }));
        assert_eq!(
            before.revision,
            snapshot_http_session(&f.home, "other").unwrap().revision
        );
    }

    #[test]
    fn remembered_context_stale_replacement_foreign_same_id_and_private_permission_refusal() {
        let f = Fixture::new();
        let foreign = Fixture::new();
        let stale = f.set();
        // A different private profile with identical IDs is not selectable
        // using the first profile's existing conversation snapshot.
        let (config, _) = selected_config(&foreign.home).unwrap();
        let roster = PortableSkillRoster::prepare(&foreign.home, &config.skills).unwrap();
        assert!(PreferenceReview::prepare_set(
            &foreign.home,
            "owned",
            &f.snapshot(),
            "project-k",
            "review/alpha",
            &roster
        )
        .is_err());
        f.set().approve().unwrap();
        assert!(matches!(foreign.status(), PreferenceStatus::Absent));
        let replacement = f.doc.with_file_name("new");
        fs::copy(&f.doc, &replacement).unwrap();
        fs::rename(replacement, &f.doc).unwrap();
        assert!(matches!(f.status(), PreferenceStatus::Stale));
        assert!(stale.approve().is_err());
        f.clear().approve().unwrap();
        assert!(matches!(f.status(), PreferenceStatus::Absent));
        f.set().approve().unwrap();
        let cfg = f.home.join("config.yaml");
        let same = f.home.join("same-config");
        fs::copy(&cfg, &same).unwrap();
        fs::rename(same, &cfg).unwrap();
        assert!(matches!(f.status(), PreferenceStatus::Stale));
        f.clear().approve().unwrap();
        f.set().approve().unwrap();
        fs::set_permissions(&f.home, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(preference_status(&f.home, "owned").is_err());
        fs::set_permissions(&f.home, fs::Permissions::from_mode(0o700)).unwrap();
        let db = f.home.join("sessions.db");
        fs::set_permissions(&db, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(preference_status(&f.home, "owned").is_err());
        fs::set_permissions(&db, fs::Permissions::from_mode(0o600)).unwrap();
        let same = f.home.join("same-db");
        fs::copy(&db, &same).unwrap();
        fs::rename(same, &db).unwrap();
        assert!(preference_status(&f.home, "owned").is_err());
        // Copying a legitimate DB+row to a sibling profile never transfers
        // the stored physical binding or a remembered context permission.
        fs::copy(&db, foreign.home.join("sessions.db")).unwrap();
        assert!(preference_status(&foreign.home, "owned").is_err());
    }

    #[test]
    fn remembered_context_unknown_or_partial_storage_never_treated_as_absent() {
        let f = Fixture::new();
        f.set().approve().unwrap();
        f.conn()
            .execute(
                "UPDATE nero_context_preference_v1 SET selection=x'FF' WHERE session_id='owned'",
                [],
            )
            .unwrap();
        assert!(preference_status(&f.home, "owned").is_err());
        assert!(PreferenceReview::prepare_clear(&f.home, "owned", &f.snapshot()).is_err());
        let (config, _) = selected_config(&f.home).unwrap();
        let roster = PortableSkillRoster::prepare(&f.home, &config.skills).unwrap();
        assert!(PreferenceReview::prepare_set(
            &f.home,
            "owned",
            &f.snapshot(),
            "project-k",
            "review/alpha",
            &roster
        )
        .is_err());
        f.conn()
            .execute_batch("DROP TRIGGER nero_context_preference_delete_v1")
            .unwrap();
        assert!(preference_status(&f.home, "owned").is_err());
    }
}

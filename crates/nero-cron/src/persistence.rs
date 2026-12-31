//! Job persistence layer for the cron scheduler.
//!
//! Provides a trait for persisting cron jobs and a file-based implementation
//! that stores jobs as JSON files in `~/.nero/cron/`.

use std::path::PathBuf;

use async_trait::async_trait;
#[cfg(test)]
use tokio::fs;
use nero_config::private_file;
const MAX_JOB_BYTES: usize = 1024 * 1024;
const MAX_CRON_ENTRIES: usize = 4096;
const MAX_CRON_TOTAL: usize = 32 * 1024 * 1024;
fn unavailable() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "Private cron state unavailable or invalid; review selected profile manually")
}

use crate::job::CronJob;

// ---------------------------------------------------------------------------
// JobPersistence trait
// ---------------------------------------------------------------------------

/// Trait for persisting cron job state.
#[async_trait]
pub trait JobPersistence: Send + Sync {
    /// Save all jobs (bulk replace).
    async fn save_jobs(&self, jobs: &[CronJob]) -> Result<(), CronPersistenceError>;

    /// Load all persisted jobs.
    async fn load_jobs(&self) -> Result<Vec<CronJob>, CronPersistenceError>;

    /// A noncreating read-only snapshot. Legacy/custom backends must opt in
    /// explicitly; their ordinary load may create a database or schema.
    async fn read_jobs(&self) -> Result<Vec<CronJob>, CronPersistenceError> {
        Err(unavailable().into())
    }

    /// Save or update a single job.
    async fn save_job(&self, job: &CronJob) -> Result<(), CronPersistenceError>;

    /// Delete a single job by ID.
    async fn delete_job(&self, id: &str) -> Result<(), CronPersistenceError>;
}

// ---------------------------------------------------------------------------
// CronPersistenceError
// ---------------------------------------------------------------------------

/// Errors that can occur during persistence operations.
#[derive(Debug, thiserror::Error)]
pub enum CronPersistenceError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("SQLite error: {0}")]
    Sqlite(String),
}

// ---------------------------------------------------------------------------
// FileJobPersistence
// ---------------------------------------------------------------------------

/// File-based job persistence. Stores each job as a JSON file in `data_dir`.
///
/// Directory structure:
/// ```text
/// data_dir/
///   <job-id>.json
///   <job-id>.json
/// ```
#[derive(Debug, Clone)]
pub struct FileJobPersistence {
    data_dir: PathBuf,
}

impl FileJobPersistence {
    /// Create a new file persistence instance using the default data directory.
    ///
    /// The default location is determined by the `directories` crate:
    /// - macOS: `~/Library/Application Support/nero/cron/`
    /// - Linux: `~/.local/share/nero/cron/`
    /// - Windows: `C:\Users\{User}\AppData\Roaming\nero\cron\`
    pub fn new() -> Self {
        Self {
            data_dir: default_data_dir(),
        }
    }

    /// Create a file persistence instance with a custom data directory.
    pub fn with_dir(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    /// Return the data directory path.
    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    /// Ensure the data directory exists.
    async fn ensure_dir(&self) -> Result<(), std::io::Error> {
        private_file::ensure_private_state_directory(&self.data_dir)
            .map_err(|_| unavailable())
    }

    /// Return the file path for a given job ID.
    fn job_path(&self, id: &str) -> Result<PathBuf, CronPersistenceError> {
        if id.is_empty()
            || id.len() > 128
            || id == "."
            || id == ".."
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Invalid cron job identifier",
            )
            .into());
        }
        Ok(self.data_dir.join(format!("{id}.json")))
    }
}

impl Default for FileJobPersistence {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl JobPersistence for FileJobPersistence {
    async fn save_jobs(&self, jobs: &[CronJob]) -> Result<(), CronPersistenceError> {
        self.ensure_dir().await?;
        for job in jobs {
            self.save_job(job).await?;
        }
        Ok(())
    }

    async fn load_jobs(&self) -> Result<Vec<CronJob>, CronPersistenceError> {
        self.read_jobs().await
    }

    async fn read_jobs(&self) -> Result<Vec<CronJob>, CronPersistenceError> {
        let names = private_file::list_private_state_names(&self.data_dir, MAX_CRON_ENTRIES)
            .map_err(|_| unavailable())?;
        let mut jobs = Vec::new();
        let mut total = 0usize;
        for name in names {
            let path = self.data_dir.join(name);
            let bytes = private_file::read_private_state_file(&path, MAX_JOB_BYTES)
                .map_err(|_| unavailable())?.ok_or_else(unavailable)?;
            total = total.checked_add(bytes.len()).ok_or_else(unavailable)?;
            if total > MAX_CRON_TOTAL { return Err(unavailable().into()); }
            let job: CronJob = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
            if self.job_path(&job.id)? != path || job.validate().is_err() {
                return Err(unavailable().into());
            }
            jobs.push(job);
        }
        Ok(jobs)
    }

    async fn save_job(&self, job: &CronJob) -> Result<(), CronPersistenceError> {
        let path = self.job_path(&job.id)?;
        self.ensure_dir().await?;
        if let Some(old) = private_file::read_private_state_file(&path, MAX_JOB_BYTES)
            .map_err(|_| unavailable())? {
            let previous: CronJob = serde_json::from_slice(&old).map_err(|_| unavailable())?;
            if previous.id != job.id || previous.validate().is_err() {
                return Err(unavailable().into());
            }
        }
        let bytes = serde_json::to_vec_pretty(job).map_err(|_| unavailable())?;
        private_file::write_private_state_file(&path, &bytes, MAX_JOB_BYTES)
            .map_err(|_| unavailable())?;
        Ok(())
    }

    async fn delete_job(&self, id: &str) -> Result<(), CronPersistenceError> {
        let path = self.job_path(id)?;
        self.ensure_dir().await?;
        private_file::delete_private_state_file(&path, MAX_JOB_BYTES)
            .map_err(|_| unavailable())?;
        Ok(())
    }
}

/// Return the user's data directory for Nero.
///
/// On macOS: ~/Library/Application Support/nero
/// On Linux: ~/.local/share/nero
/// On Windows: C:\Users\{User}\AppData\Roaming\nero
fn default_data_dir() -> PathBuf {
    directories::ProjectDirs::from("", "nero", "nero")
        .map(|p| p.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
        .join("cron")
}

// ---------------------------------------------------------------------------
// SqliteJobPersistence
// ---------------------------------------------------------------------------

/// SQLite-based job persistence. Stores all jobs in a single `cron_jobs` table.
///
/// This is more robust than file-based persistence for concurrent access
/// and provides atomic operations.
#[derive(Debug)]
pub struct SqliteJobPersistence {
    db_path: PathBuf,
}

impl SqliteJobPersistence {
    /// Create a new SQLite persistence instance using the default data directory.
    pub fn new() -> Self {
        let dir = default_data_dir();
        Self {
            db_path: dir.join("cron_jobs.db"),
        }
    }

    /// Create a SQLite persistence instance with a custom database path.
    pub fn with_path(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    /// Open a connection and ensure the schema exists.
    fn open_connection(&self) -> Result<rusqlite::Connection, CronPersistenceError> {
        // Ensure parent directory exists
        if let Some(parent) = self.db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| CronPersistenceError::Io(e))?;
        }

        let conn = rusqlite::Connection::open(&self.db_path)
            .map_err(|e| CronPersistenceError::Sqlite(e.to_string()))?;

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS cron_jobs (
                id TEXT PRIMARY KEY,
                data TEXT NOT NULL
            );",
        )
        .map_err(|e| CronPersistenceError::Sqlite(e.to_string()))?;

        Ok(conn)
    }
}

impl Default for SqliteJobPersistence {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl JobPersistence for SqliteJobPersistence {
    async fn save_jobs(&self, jobs: &[CronJob]) -> Result<(), CronPersistenceError> {
        let conn = self.open_connection()?;

        let tx = conn
            .unchecked_transaction()
            .map_err(|e| CronPersistenceError::Sqlite(e.to_string()))?;

        // Clear existing and re-insert all
        tx.execute("DELETE FROM cron_jobs", [])
            .map_err(|e| CronPersistenceError::Sqlite(e.to_string()))?;

        for job in jobs {
            let data = serde_json::to_string(job)?;
            tx.execute(
                "INSERT INTO cron_jobs (id, data) VALUES (?1, ?2)",
                rusqlite::params![job.id, data],
            )
            .map_err(|e| CronPersistenceError::Sqlite(e.to_string()))?;
        }

        tx.commit()
            .map_err(|e| CronPersistenceError::Sqlite(e.to_string()))?;

        Ok(())
    }

    async fn load_jobs(&self) -> Result<Vec<CronJob>, CronPersistenceError> {
        let conn = self.open_connection()?;

        let mut stmt = conn
            .prepare("SELECT data FROM cron_jobs")
            .map_err(|e| CronPersistenceError::Sqlite(e.to_string()))?;

        let jobs = stmt
            .query_map([], |row| {
                let data: String = row.get(0)?;
                Ok(data)
            })
            .map_err(|e| CronPersistenceError::Sqlite(e.to_string()))?
            .filter_map(|row| match row {
                Ok(data) => match serde_json::from_str::<CronJob>(&data) {
                    Ok(job) => Some(job),
                    Err(e) => {
                        tracing::warn!("Failed to parse job from SQLite: {}", e);
                        None
                    }
                },
                Err(e) => {
                    tracing::warn!("Failed to read row from SQLite: {}", e);
                    None
                }
            })
            .collect();

        Ok(jobs)
    }

    async fn save_job(&self, job: &CronJob) -> Result<(), CronPersistenceError> {
        let conn = self.open_connection()?;
        let data = serde_json::to_string(job)?;

        conn.execute(
            "INSERT OR REPLACE INTO cron_jobs (id, data) VALUES (?1, ?2)",
            rusqlite::params![job.id, data],
        )
        .map_err(|e| CronPersistenceError::Sqlite(e.to_string()))?;

        Ok(())
    }

    async fn delete_job(&self, id: &str) -> Result<(), CronPersistenceError> {
        let conn = self.open_connection()?;

        conn.execute("DELETE FROM cron_jobs WHERE id = ?1", rusqlite::params![id])
            .map_err(|e| CronPersistenceError::Sqlite(e.to_string()))?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn persisted_job_must_use_own_safe_identifier() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; std::fs::set_permissions(dir.path(),std::fs::Permissions::from_mode(0o700)).unwrap(); }
        let store = FileJobPersistence::with_dir(dir.path().join("cron"));
        let mut job = CronJob::new("0 * * * *", "fixture");
        job.id = "../outside".into();
        assert!(store.save_job(&job).await.is_err());
        assert!(!dir.path().join("outside.json").exists());
        assert!(store.delete_job("../outside").await.is_err());
        job.id = "actual".into();
        store.ensure_dir().await.unwrap();
        fs::write(
            store.data_dir().join("different.json"),
            serde_json::to_vec(&job).unwrap(),
        )
        .await
        .unwrap();
        assert!(store.load_jobs().await.is_err());
        #[cfg(unix)]
        {
            let outside = dir.path().join("outside.json");
            fs::write(&outside, serde_json::to_vec(&job).unwrap())
                .await
                .unwrap();
            std::os::unix::fs::symlink(&outside, store.data_dir().join("actual.json")).unwrap();
            assert!(store.load_jobs().await.is_err());
            assert!(store.save_job(&job).await.is_err());
            let linked_dir = dir.path().join("cron-link");
            std::os::unix::fs::symlink(store.data_dir(), &linked_dir).unwrap();
            let linked_store = FileJobPersistence::with_dir(linked_dir);
            assert!(linked_store.load_jobs().await.is_err());
            assert!(linked_store.save_job(&job).await.is_err());
        }
    }

    #[tokio::test]
    async fn test_save_and_load_job() {
        let dir = tempdir().unwrap();
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; std::fs::set_permissions(dir.path(),std::fs::Permissions::from_mode(0o700)).unwrap(); }
        let persistence = FileJobPersistence::with_dir(dir.path().join("cron"));

        let job = crate::job::CronJob::new("0 9 * * *", "Test job");
        persistence.save_job(&job).await.unwrap();

        let loaded = persistence.load_jobs().await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, job.id);
        assert_eq!(loaded[0].prompt, "Test job");
    }

    #[tokio::test]
    async fn test_delete_job() {
        let dir = tempdir().unwrap();
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; std::fs::set_permissions(dir.path(),std::fs::Permissions::from_mode(0o700)).unwrap(); }
        let persistence = FileJobPersistence::with_dir(dir.path().join("cron"));

        let job = crate::job::CronJob::new("0 9 * * *", "Test job");
        persistence.save_job(&job).await.unwrap();
        persistence.delete_job(&job.id).await.unwrap();

        let loaded = persistence.load_jobs().await.unwrap();
        assert!(loaded.is_empty());
    }

    #[tokio::test]
    async fn test_save_jobs_bulk() {
        let dir = tempdir().unwrap();
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; std::fs::set_permissions(dir.path(),std::fs::Permissions::from_mode(0o700)).unwrap(); }
        let persistence = FileJobPersistence::with_dir(dir.path().join("cron"));

        let job1 = crate::job::CronJob::new("0 9 * * *", "Job 1");
        let job2 = crate::job::CronJob::new("0 10 * * *", "Job 2");
        persistence
            .save_jobs(&[job1.clone(), job2.clone()])
            .await
            .unwrap();

        let loaded = persistence.load_jobs().await.unwrap();
        assert_eq!(loaded.len(), 2);
    }

    #[tokio::test]
    async fn test_delete_nonexistent() {
        let dir = tempdir().unwrap();
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; std::fs::set_permissions(dir.path(),std::fs::Permissions::from_mode(0o700)).unwrap(); }
        let persistence = FileJobPersistence::with_dir(dir.path().join("cron"));
        // Deleting a nonexistent job should not error
        persistence.delete_job("nonexistent-id").await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn private_cron_claim_state_refuses_unsafe_legacy_without_changes() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap().join("profile");
        let dir = home.join("cron");
        let store = FileJobPersistence::with_dir(dir.clone());
        let mut job = CronJob::new("0 * * * *", "Synthetic job only");
        job.status = crate::job::JobStatus::Running;
        let file = store.job_path(&job.id).unwrap();
        store.save_job(&job).await.unwrap();
        let mode = |p: &std::path::Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&home), 0o700);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&file), 0o600);
        assert_eq!(store.load_jobs().await.unwrap()[0].status, crate::job::JobStatus::Running);
        let original = std::fs::read(&file).unwrap();
        let mut replacement = job.clone();
        replacement.status = crate::job::JobStatus::Interrupted;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store.load_jobs().await.is_err());
        assert!(store.save_job(&replacement).await.is_err());
        assert!(store.delete_job(&job.id).await.is_err());
        assert_eq!(mode(&file), 0o644);
        assert_eq!(std::fs::read(&file).unwrap(), original);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let alias = home.join("alias");
        std::fs::hard_link(&file, &alias).unwrap();
        assert!(store.load_jobs().await.is_err());
        assert!(store.save_job(&replacement).await.is_err());
        assert!(store.delete_job(&job.id).await.is_err());
        assert_eq!(std::fs::read(&alias).unwrap(), original);
        std::fs::remove_file(&alias).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(store.load_jobs().await.is_err());
        assert!(store.save_job(&replacement).await.is_err());
        assert!(store.delete_job(&job.id).await.is_err());
        assert_eq!(mode(&dir), 0o755);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(store.load_jobs().await.is_err());
        assert!(store.save_job(&replacement).await.is_err());
        assert!(store.delete_job(&job.id).await.is_err());
        assert_eq!(mode(&home), 0o755);
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::rename(&file, &alias).unwrap();
        symlink(&alias, &file).unwrap();
        assert!(store.load_jobs().await.is_err());
        assert!(store.save_job(&replacement).await.is_err());
        assert!(store.delete_job(&job.id).await.is_err());
        assert_eq!(std::fs::read(&alias).unwrap(), original);
        std::fs::remove_file(&file).unwrap();
        std::fs::rename(&alias, &file).unwrap();
        store.save_job(&replacement).await.unwrap();
        assert_eq!(store.load_jobs().await.unwrap()[0].status, crate::job::JobStatus::Interrupted);
        store.delete_job(&job.id).await.unwrap();
        assert!(store.load_jobs().await.unwrap().is_empty());
        assert!(!file.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn private_cron_oversized_state_refused_without_replacement() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap().join("profile");
        let store = FileJobPersistence::with_dir(home.join("cron"));
        let job = CronJob::new("0 * * * *", "Synthetic job only");
        store.save_job(&job).await.unwrap();
        let path = store.job_path(&job.id).unwrap();
        let oversized = vec![b'x'; MAX_JOB_BYTES + 1];
        std::fs::write(&path, &oversized).unwrap();
        assert!(store.load_jobs().await.is_err());
        assert!(store.save_job(&job).await.is_err());
        assert!(store.delete_job(&job.id).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), oversized);
    }

    // --- SQLite persistence tests ---

    #[tokio::test]
    async fn test_sqlite_save_and_load_job() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test_cron.db");
        let persistence = SqliteJobPersistence::with_path(db_path);

        let job = crate::job::CronJob::new("0 9 * * *", "SQLite test job");
        persistence.save_job(&job).await.unwrap();

        let loaded = persistence.load_jobs().await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, job.id);
        assert_eq!(loaded[0].prompt, "SQLite test job");
    }

    #[tokio::test]
    async fn test_sqlite_delete_job() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test_cron.db");
        let persistence = SqliteJobPersistence::with_path(db_path);

        let job = crate::job::CronJob::new("0 9 * * *", "Delete me");
        persistence.save_job(&job).await.unwrap();
        persistence.delete_job(&job.id).await.unwrap();

        let loaded = persistence.load_jobs().await.unwrap();
        assert!(loaded.is_empty());
    }

    #[tokio::test]
    async fn test_sqlite_save_jobs_bulk() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test_cron.db");
        let persistence = SqliteJobPersistence::with_path(db_path);

        let job1 = crate::job::CronJob::new("0 9 * * *", "Job 1");
        let job2 = crate::job::CronJob::new("0 10 * * *", "Job 2");
        persistence.save_jobs(&[job1, job2]).await.unwrap();

        let loaded = persistence.load_jobs().await.unwrap();
        assert_eq!(loaded.len(), 2);
    }

    #[tokio::test]
    async fn test_sqlite_upsert() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test_cron.db");
        let persistence = SqliteJobPersistence::with_path(db_path);

        let mut job = crate::job::CronJob::new("0 9 * * *", "Original");
        persistence.save_job(&job).await.unwrap();

        job.prompt = "Updated".to_string();
        persistence.save_job(&job).await.unwrap();

        let loaded = persistence.load_jobs().await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].prompt, "Updated");
    }

    #[tokio::test]
    async fn test_sqlite_delete_nonexistent() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test_cron.db");
        let persistence = SqliteJobPersistence::with_path(db_path);
        // Should not error
        persistence.delete_job("nonexistent-id").await.unwrap();
    }
}

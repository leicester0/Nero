//! Cron scheduler engine.
//!
//! The `CronScheduler` manages the lifecycle of cron jobs: creation, listing,
//! updating, pausing, resuming, removal, and execution. It runs a background
//! loop that polls for due jobs (default every 60s, overridable via
//! `NERO_CRON_TICK_SECS`) and dispatches them to the `CronRunner`.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use nero_core::AgentResult;
use tokio::sync::{broadcast, Mutex, Notify};
use tokio::time::{self, Duration};

use crate::completion::CronCompletionEvent;
use crate::job::{CronJob, JobStatus};
use crate::owner_lease::ProfileCronLease;
use crate::persistence::{FileJobPersistence, JobPersistence};
use crate::runner::CronRunner;
use std::path::PathBuf;

/// Background poll interval for due jobs. Default **60** seconds.
///
/// Override with **`NERO_CRON_TICK_SECS`** (integer **1–300**) for integration tests
/// or local debugging; values outside the range are clamped.
fn cron_poll_interval() -> Duration {
    let secs = std::env::var("NERO_CRON_TICK_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(60)
        .clamp(1, 300);
    Duration::from_secs(secs)
}

// ---------------------------------------------------------------------------
// CronError
// ---------------------------------------------------------------------------

/// Errors that can occur during cron scheduler operations.
#[derive(Debug, thiserror::Error)]
pub enum CronError {
    #[error("Job not found: {0}")]
    JobNotFound(String),

    #[error("Invalid job: {0}")]
    InvalidJob(String),

    #[error("Job already exists: {0}")]
    JobAlreadyExists(String),

    #[error("Job is paused: {0}")]
    JobPaused(String),

    #[error("Job is completed: {0}")]
    JobCompleted(String),

    #[error("Job has an in-flight durable claim: {0}")]
    JobRunning(String),

    #[error("Job outcome is uncertain; owner review/recreation required: {0}")]
    JobInterrupted(String),

    #[error("Cron/gateway profile already has an exclusive owner; mutation refused")]
    OwnerBusy,
    #[error("Cron mutation requires a bound private profile owner lease")]
    OwnerRequired,
    #[error("Cron job snapshot changed; read fresh state and review again")]
    JobConflict,
    #[error(
        "Independent cron manual execution unavailable; use a separately configured owned runner"
    )]
    ManualUnavailable,
    #[error("Agent error: {0}")]
    Agent(#[from] nero_core::AgentError),

    #[error("Persistence error: {0}")]
    Persistence(String),

    #[error("Scheduler error: {0}")]
    Scheduler(String),
}

// ---------------------------------------------------------------------------
// CronScheduler
// ---------------------------------------------------------------------------

/// Internal executor boundary permits real dispatch to share the exact claim
/// path with deterministic synthetic runner tests.
#[async_trait::async_trait]
trait JobExecutor: Send + Sync {
    async fn run(&self, job: &CronJob) -> Result<AgentResult, CronError>;
}
#[async_trait::async_trait]
impl JobExecutor for CronRunner {
    async fn run(&self, job: &CronJob) -> Result<AgentResult, CronError> {
        self.run_job(job).await
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FireTrigger {
    Scheduled,
    Manual,
}
impl FireTrigger {
    fn label(self) -> &'static str {
        match self {
            Self::Scheduled => "schedule",
            Self::Manual => "manual",
        }
    }
}
struct FireClaim {
    original: CronJob,
    persisted: CronJob,
    trigger: FireTrigger,
}

enum Authority {
    /// Actual gateway process lease, held for this scheduler's lifetime.
    Gateway(Arc<ProfileCronLease>),
    /// Independent local CRUD only; acquire the exact same lock per operation.
    Independent(PathBuf),
    /// Backward-compatible constructor without a profile cannot mutate.
    Unbound,
    #[cfg(test)]
    Synthetic,
}
struct MutationLease<'a> {
    _serial: tokio::sync::MutexGuard<'a, ()>,
    _lease: Option<ProfileCronLease>,
}
/// One owner-local scheduler and its durable fire claims.
pub struct CronScheduler {
    authority: Authority,
    mutation_gate: Mutex<()>,
    /// In-memory job store.
    jobs: Arc<Mutex<HashMap<String, CronJob>>>,
    /// Persistence backend.
    persistence: Arc<dyn JobPersistence>,
    /// Job runner.
    runner: Arc<dyn JobExecutor>,
    /// Optional broadcast of job completion (e.g. gateway HTTP webhooks).
    completion_tx: Option<broadcast::Sender<CronCompletionEvent>>,
    /// Notification handle to stop the scheduler loop.
    stop_notify: Arc<Notify>,
    /// Whether the scheduler loop is running.
    running: Arc<Mutex<bool>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl CronScheduler {
    /// Compatibility constructor for custom persistence readers. Mutation
    /// requires an explicitly bound private profile; this is not authority.
    pub fn new(persistence: Arc<dyn JobPersistence>, runner: Arc<CronRunner>) -> Self {
        Self::construct(persistence, runner, Authority::Unbound)
    }
    /// Owned worker binds persistence to the exact leased profile.
    pub fn for_gateway(lease: Arc<ProfileCronLease>, runner: Arc<CronRunner>) -> Self {
        let persistence = Arc::new(FileJobPersistence::with_dir(lease.home().join("cron")));
        Self::construct(persistence, runner, Authority::Gateway(lease))
    }
    /// Local independent CRUD and read-only snapshots. No runner execution.
    pub fn for_independent_profile(home: PathBuf, runner: Arc<CronRunner>) -> Self {
        let persistence = Arc::new(FileJobPersistence::with_dir(home.join("cron")));
        Self::construct(persistence, runner, Authority::Independent(home))
    }
    #[cfg(test)]
    fn with_executor(persistence: Arc<dyn JobPersistence>, runner: Arc<dyn JobExecutor>) -> Self {
        Self::construct(persistence, runner, Authority::Synthetic)
    }
    fn construct(
        persistence: Arc<dyn JobPersistence>,
        runner: Arc<dyn JobExecutor>,
        authority: Authority,
    ) -> Self {
        Self {
            authority,
            mutation_gate: Mutex::new(()),
            jobs: Arc::new(Mutex::new(HashMap::new())),
            persistence,
            runner,
            completion_tx: None,
            stop_notify: Arc::new(Notify::new()),
            running: Arc::new(Mutex::new(false)),
            task: Mutex::new(None),
        }
    }

    fn owned_worker(&self) -> Result<Option<Arc<ProfileCronLease>>, CronError> {
        match &self.authority {
            Authority::Gateway(lease) => {
                lease.verify()?;
                Ok(Some(lease.clone()))
            }
            #[cfg(test)]
            Authority::Synthetic => Ok(None),
            _ => Err(CronError::OwnerRequired),
        }
    }
    async fn mutation_lease(&self) -> Result<MutationLease<'_>, CronError> {
        let serial = self.mutation_gate.lock().await;
        let lease = match &self.authority {
            Authority::Gateway(lease) => {
                lease.verify()?;
                None
            }
            Authority::Independent(home) => {
                // Acquiring (not status probing) serializes against gateway
                // and every cooperating independent process. Refresh only
                // after possession, and hold until durable mutation returns.
                let lease = ProfileCronLease::acquire(home)?;
                let records = self
                    .persistence
                    .load_jobs()
                    .await
                    .map_err(|e| CronError::Persistence(e.to_string()))?;
                lease.verify()?;
                *self.jobs.lock().await = records.into_iter().map(|j| (j.id.clone(), j)).collect();
                Some(lease)
            }
            #[cfg(test)]
            Authority::Synthetic => None,
            Authority::Unbound => return Err(CronError::OwnerRequired),
        };
        Ok(MutationLease {
            _serial: serial,
            _lease: lease,
        })
    }
    /// Read a fresh durable snapshot without acquiring mutation authority,
    /// recovering claims, creating profile state, or updating the local cache.
    pub async fn read_jobs(&self) -> Result<Vec<CronJob>, CronError> {
        self.persistence
            .read_jobs()
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))
    }
    pub async fn read_job(&self, id: &str) -> Result<Option<CronJob>, CronError> {
        Ok(self.read_jobs().await?.into_iter().find(|job| job.id == id))
    }

    /// Receive [`CronCompletionEvent`] on every finished run (scheduled or manual).
    pub fn set_completion_broadcast(&mut self, tx: broadcast::Sender<CronCompletionEvent>) {
        self.completion_tx = Some(tx);
    }

    fn emit_completion(
        tx: &Option<broadcast::Sender<CronCompletionEvent>>,
        job: &CronJob,
        trigger: &'static str,
        outcome: Result<&AgentResult, String>,
    ) {
        let Some(sender) = tx else {
            return;
        };
        let ev = CronCompletionEvent::new(job, trigger, outcome);
        if let Err(e) = sender.send(ev) {
            tracing::debug!("cron completion broadcast dropped: {}", e);
        }
    }

    /// Load persisted state only while stopped. A Running claim is retained
    /// as non-due; an arbitrary reader cannot infer another worker is dead.
    pub async fn load_persisted_jobs(&self) -> Result<(), CronError> {
        let _serial = self.mutation_gate.lock().await;
        let running = self.running.lock().await;
        if *running {
            return Err(CronError::Scheduler(
                "Cannot reload active scheduler".into(),
            ));
        }
        let jobs = self
            .persistence
            .read_jobs()
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;
        let mut guard = self.jobs.lock().await;
        *guard = jobs.into_iter().map(|job| (job.id.clone(), job)).collect();
        Ok(())
    }

    /// Call ONLY after acquiring the exclusive native gateway process lease
    /// and before start. Prior durable Running means possible execution;
    /// refuse automatic replay. Plain load does not recover live claims.
    pub async fn recover_interrupted_jobs_after_owner_restart(&self) -> Result<(), CronError> {
        self.owned_worker()?;
        let _authority = self.mutation_lease().await?;
        let running = self.running.lock().await;
        if *running {
            return Err(CronError::Scheduler(
                "Cannot recover active scheduler".into(),
            ));
        }
        Self::interrupt_claims(&self.jobs, self.persistence.as_ref()).await
    }

    async fn interrupt_claims(
        jobs: &Mutex<HashMap<String, CronJob>>,
        persistence: &dyn JobPersistence,
    ) -> Result<(), CronError> {
        let mut guard = jobs.lock().await;
        let mut first_error = None;
        for job in guard
            .values_mut()
            .filter(|job| job.status == JobStatus::Running)
        {
            let mut interrupted = job.clone();
            interrupted.status = JobStatus::Interrupted;
            interrupted.next_run = None;
            if let Err(e) = persistence.save_job(&interrupted).await {
                first_error.get_or_insert(CronError::Persistence(e.to_string()));
            }
            // Even if storage fails, the in-memory Running job cannot rerun.
            // The durable Running record is itself non-due on next load.
            *job = interrupted;
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(())
    }

    fn ensure_idle(job: &CronJob) -> Result<(), CronError> {
        match job.status {
            JobStatus::Running => Err(CronError::JobRunning(job.id.clone())),
            JobStatus::Interrupted => Err(CronError::JobInterrupted(job.id.clone())),
            _ => Ok(()),
        }
    }

    /// Serialize claim with local CRUD, then durably save before invoking the
    /// provider/runner. This is single-owner gateway safety, not distributed
    /// exactly-once; a lost claim is held for explicit review, never replayed.
    async fn claim(
        jobs: &Mutex<HashMap<String, CronJob>>,
        persistence: &dyn JobPersistence,
        id: &str,
        now: DateTime<Utc>,
        trigger: FireTrigger,
    ) -> Result<Option<FireClaim>, CronError> {
        let mut guard = jobs.lock().await;
        let Some(original) = guard.get(id).cloned() else {
            return if trigger == FireTrigger::Scheduled {
                Ok(None)
            } else {
                Err(CronError::JobNotFound(id.into()))
            };
        };
        if trigger == FireTrigger::Scheduled && !original.is_due(now) {
            return Ok(None);
        }
        Self::ensure_idle(&original)?;
        if original.status == JobStatus::Completed {
            return Err(CronError::JobCompleted(id.into()));
        }
        let mut persisted = original.clone();
        persisted.status = JobStatus::Running;
        persistence
            .save_job(&persisted)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;
        guard.insert(id.into(), persisted.clone());
        Ok(Some(FireClaim {
            original,
            persisted,
            trigger,
        }))
    }

    /// Commit completion only against the exact claim and only then report.
    /// Interrupted/uncertain runs remain held; successful recurring runs
    /// preserve repeat counts and compute the next occurrence from completion.
    async fn finish_claim(
        jobs: &Mutex<HashMap<String, CronJob>>,
        persistence: &dyn JobPersistence,
        claim: &FireClaim,
        succeeded: bool,
        now: DateTime<Utc>,
    ) -> Result<(), CronError> {
        let mut guard = jobs.lock().await;
        let id = &claim.original.id;
        if guard.get(id) != Some(&claim.persisted) {
            return Err(CronError::Scheduler(
                "Cron claim changed; completion withheld".into(),
            ));
        }
        let mut updated = claim.original.clone();
        match (claim.trigger, succeeded) {
            (FireTrigger::Scheduled, true) => {
                updated.mark_executed(now);
            }
            (FireTrigger::Scheduled, false) => updated.mark_failed(),
            (FireTrigger::Manual, true) => {
                updated.last_run = Some(now);
                if updated.status == JobStatus::Failed {
                    updated.status = JobStatus::Active;
                    updated.next_run = updated.compute_next_run(now);
                }
            }
            // Preserve manual failure behavior: a known failed manual run does
            // not consume a repeat or alter the previously idle schedule.
            (FireTrigger::Manual, false) => (),
        }
        if let Err(error) = persistence.save_job(&updated).await {
            let mut uncertain = claim.persisted.clone();
            uncertain.status = JobStatus::Interrupted;
            uncertain.next_run = None;
            let _ = persistence.save_job(&uncertain).await;
            guard.insert(id.clone(), uncertain);
            return Err(CronError::Persistence(error.to_string()));
        }
        guard.insert(id.clone(), updated);
        Ok(())
    }

    async fn execute_claim(
        jobs: &Mutex<HashMap<String, CronJob>>,
        persistence: &dyn JobPersistence,
        runner: &dyn JobExecutor,
        completion_tx: &Option<broadcast::Sender<CronCompletionEvent>>,
        claim: FireClaim,
    ) -> Result<AgentResult, CronError> {
        let outcome = runner.run(&claim.original).await;
        Self::finish_claim(jobs, persistence, &claim, outcome.is_ok(), Utc::now()).await?;
        // Only a persisted, current completion may be published. Do not leak
        // raw provider errors through a completion event.
        match &outcome {
            Ok(result) => Self::emit_completion(
                completion_tx,
                &claim.original,
                claim.trigger.label(),
                Ok(result),
            ),
            Err(_) => Self::emit_completion(
                completion_tx,
                &claim.original,
                claim.trigger.label(),
                Err("Cron execution failed".into()),
            ),
        }
        outcome
    }

    /// Start the scheduler loop in the background.
    ///
    /// The loop sleeps (see [`cron_poll_interval`]) then dispatches due jobs.
    /// Returns immediately; the loop runs as a spawned tokio task.
    pub async fn start(&self) {
        let owner = match self.owned_worker() {
            Ok(owner) => owner,
            Err(_) => {
                tracing::warn!("Cron scheduler start refused without owned gateway lease");
                return;
            }
        };
        let mut task = self.task.lock().await;
        let mut running = self.running.lock().await;
        if *running {
            tracing::warn!("Scheduler is already running");
            return;
        }
        *running = true;
        drop(running);

        tracing::info!("Starting cron scheduler");

        let jobs = self.jobs.clone();
        let runner = self.runner.clone();
        let persistence = self.persistence.clone();
        let completion_tx = self.completion_tx.clone();
        let stop_notify = self.stop_notify.clone();
        let running_flag = self.running.clone();

        *task = Some(tokio::spawn(async move {
            loop {
                // Check if we should stop
                if !*running_flag.lock().await {
                    break;
                }

                // Wait for next poll tick or stop signal
                tokio::select! {
                    _ = time::sleep(cron_poll_interval()) => {
                        // Tick: check for due jobs
                    }
                    _ = stop_notify.notified() => {
                        tracing::info!("Scheduler received stop signal");
                        break;
                    }
                }

                let now = Utc::now();
                // Snapshot due IDs. Never retain a jobs mutex guard across
                // execution: the previous drop(&mut guard) was a no-op and
                // deadlocked when the scheduler tried to reacquire it.
                let due_job_ids: Vec<String> = {
                    let guard = jobs.lock().await;
                    guard
                        .iter()
                        .filter(|(_, job)| job.is_due(now))
                        .map(|(id, _)| id.clone())
                        .collect()
                };

                for job_id in due_job_ids {
                    if owner.as_ref().is_some_and(|lease| lease.verify().is_err()) {
                        tracing::warn!("Cron gateway lease identity changed; dispatch stopped");
                        *running_flag.lock().await = false;
                        break;
                    }
                    if !*running_flag.lock().await {
                        break;
                    }
                    match Self::claim(
                        &jobs,
                        persistence.as_ref(),
                        &job_id,
                        now,
                        FireTrigger::Scheduled,
                    )
                    .await
                    {
                        Ok(Some(claim)) => {
                            if !*running_flag.lock().await {
                                let _ = Self::interrupt_claims(&jobs, persistence.as_ref()).await;
                                break;
                            }
                            if Self::execute_claim(
                                &jobs,
                                persistence.as_ref(),
                                runner.as_ref(),
                                &completion_tx,
                                claim,
                            )
                            .await
                            .is_err()
                            {
                                tracing::warn!("Cron execution failed or completion was withheld");
                            }
                        }
                        Ok(None) => (),
                        Err(_) => {
                            tracing::warn!("Cron claim not persisted; runner was not invoked")
                        }
                    }
                }
            }

            tracing::info!("Scheduler loop exited");
        }));
    }

    /// Stop the scheduler loop.
    pub async fn stop(&self) {
        if self.owned_worker().is_err() {
            tracing::warn!("Cron scheduler stop refused without owned gateway lease");
            return;
        }
        let mut task = self.task.lock().await;
        let mut running = self.running.lock().await;
        if !*running {
            tracing::warn!("Scheduler is not running");
            return;
        }
        *running = false;
        drop(running);

        self.stop_notify.notify_waiters();
        if let Some(mut handle) = task.take() {
            if time::timeout(Duration::from_secs(2), &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                let _ = handle.await;
            }
        }
        if Self::interrupt_claims(&self.jobs, self.persistence.as_ref())
            .await
            .is_err()
        {
            tracing::warn!("Could not persist interrupted cron claim; retained non-due claim");
        }
        tracing::info!("Cron scheduler stopped");
    }

    /// Check if the scheduler is currently running.
    pub async fn is_running(&self) -> bool {
        *self.running.lock().await
    }

    /// Create a new cron job.
    ///
    /// Validates the job, generates a UUID if needed, computes the next run
    /// time, persists it, and registers it in memory.
    pub async fn create_job(&self, mut job: CronJob) -> Result<String, CronError> {
        let _authority = self.mutation_lease().await?;
        // Validate
        job.validate().map_err(CronError::InvalidJob)?;

        // New real-profile jobs always get a new identity and future slot.
        // Never reintroduce a removed/uncertain ID or caller-supplied history.
        let fixture = {
            #[cfg(test)]
            {
                matches!(&self.authority, Authority::Synthetic)
            }
            #[cfg(not(test))]
            {
                false
            }
        };
        if !fixture {
            if job.run_count != 0
                || job.last_run.is_some()
                || !matches!(job.status, JobStatus::Active | JobStatus::Paused)
            {
                return Err(CronError::InvalidJob(
                    "New job must not contain prior execution state".into(),
                ));
            }
            job.id = uuid::Uuid::new_v4().to_string();
            job.created_at = Utc::now();
            job.next_run = if job.status == JobStatus::Active {
                job.compute_next_run(job.created_at)
            } else {
                None
            };
        } else if job.id.is_empty() {
            job.id = uuid::Uuid::new_v4().to_string();
        }

        let id = job.id.clone();
        let schedule = job.schedule.clone();

        Self::ensure_idle(&job)?;
        let mut guard = self.jobs.lock().await;
        if guard.contains_key(&id) {
            return Err(CronError::JobAlreadyExists(id));
        }
        if job.next_run.is_none() && job.status == JobStatus::Active {
            job.next_run = job.compute_next_run(Utc::now());
        }
        self.persistence
            .save_job(&job)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;
        guard.insert(id.clone(), job);

        tracing::info!("Created cron job '{}' ({})", id, schedule);
        Ok(id)
    }

    /// List all registered cron jobs.
    pub async fn list_jobs(&self) -> Vec<CronJob> {
        let guard = self.jobs.lock().await;
        guard.values().cloned().collect()
    }

    /// Get a specific job by ID.
    pub async fn get_job(&self, id: &str) -> Option<CronJob> {
        let guard = self.jobs.lock().await;
        guard.get(id).cloned()
    }

    /// Update an existing cron job.
    pub async fn update_job(&self, id: &str, updated: CronJob) -> Result<(), CronError> {
        // Independent full replacements must supply the exact observed record.
        if matches!(&self.authority, Authority::Independent(_)) {
            return Err(CronError::JobConflict);
        }
        self.update_job_inner(id, None, updated).await
    }
    pub async fn update_job_if_current(
        &self,
        id: &str,
        expected: &CronJob,
        updated: CronJob,
    ) -> Result<(), CronError> {
        self.update_job_inner(id, Some(expected), updated).await
    }
    async fn update_job_inner(
        &self,
        id: &str,
        expected: Option<&CronJob>,
        updated: CronJob,
    ) -> Result<(), CronError> {
        let _authority = self.mutation_lease().await?;
        // Validate the updated job
        updated.validate().map_err(CronError::InvalidJob)?;

        let mut guard = self.jobs.lock().await;
        let existing = guard
            .get(id)
            .ok_or_else(|| CronError::JobNotFound(id.to_string()))?;
        Self::ensure_idle(existing)?;
        if expected.is_some_and(|snapshot| snapshot != existing) {
            return Err(CronError::JobConflict);
        }
        Self::ensure_idle(&updated)?;
        if updated.created_at != existing.created_at
            || updated.run_count != existing.run_count
            || updated.last_run != existing.last_run
        {
            return Err(CronError::JobConflict);
        }
        let reschedule = updated.schedule != existing.schedule
            || updated.status != existing.status
            || updated.next_run != existing.next_run;

        // Ensure the ID stays consistent
        let mut job = updated;
        job.id = id.to_string();

        // Recompute next_run if schedule changed
        if job.status == JobStatus::Active && (job.next_run.is_none() || reschedule) {
            job.next_run = job.compute_next_run(Utc::now());
        }

        // Persist
        self.persistence
            .save_job(&job)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;

        guard.insert(id.to_string(), job);
        Ok(())
    }

    /// Pause a cron job.
    pub async fn pause_job(&self, id: &str) -> Result<(), CronError> {
        let _authority = self.mutation_lease().await?;
        let mut guard = self.jobs.lock().await;
        let mut job = guard
            .get(id)
            .cloned()
            .ok_or_else(|| CronError::JobNotFound(id.into()))?;
        Self::ensure_idle(&job)?;
        if job.status == JobStatus::Paused {
            return Err(CronError::JobPaused(id.into()));
        }
        if job.status == JobStatus::Completed {
            return Err(CronError::JobCompleted(id.into()));
        }
        job.status = JobStatus::Paused;
        self.persistence
            .save_job(&job)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;
        guard.insert(id.into(), job);
        Ok(())
    }

    /// Resume a paused (not uncertain) job from the next future occurrence.
    pub async fn resume_job(&self, id: &str) -> Result<(), CronError> {
        let _authority = self.mutation_lease().await?;
        let mut guard = self.jobs.lock().await;
        let mut job = guard
            .get(id)
            .cloned()
            .ok_or_else(|| CronError::JobNotFound(id.into()))?;
        Self::ensure_idle(&job)?;
        if job.status != JobStatus::Paused {
            return Err(CronError::Scheduler("Job is not paused".into()));
        }
        job.status = JobStatus::Active;
        job.next_run = job.compute_next_run(Utc::now());
        self.persistence
            .save_job(&job)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;
        guard.insert(id.into(), job);
        Ok(())
    }

    /// Remove a cron job.
    pub async fn remove_job(&self, id: &str) -> Result<(), CronError> {
        let _authority = self.mutation_lease().await?;
        let mut guard = self.jobs.lock().await;
        let job = guard
            .get(id)
            .ok_or_else(|| CronError::JobNotFound(id.into()))?;
        if job.status == JobStatus::Running {
            return Err(CronError::JobRunning(id.into()));
        }
        // An explicit owner may remove an uncertain record. It cannot be
        // resumed/replayed implicitly. Do not resurrect after failed delete.
        self.persistence
            .delete_job(id)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;
        guard.remove(id);
        Ok(())
    }

    /// Manual trigger keeps repeat counts unchanged but shares the durable
    /// in-flight exclusion. An uncertain prior fire can never be retried via
    /// this path; explicit owner review/recreation is needed.
    pub async fn run_job(&self, id: &str) -> Result<AgentResult, CronError> {
        if matches!(&self.authority, Authority::Independent(_)) {
            return Err(CronError::ManualUnavailable);
        }
        // Keep the owned scheduler/lease borrowed until the caller's
        // executor future has completed or been dropped. A new owner
        // cannot recover while this exact lease remains held.
        self.owned_worker()?;
        let _authority = self.mutation_lease().await?;
        let claim = Self::claim(
            &self.jobs,
            self.persistence.as_ref(),
            id,
            Utc::now(),
            FireTrigger::Manual,
        )
        .await?
        .ok_or_else(|| CronError::Scheduler("Manual claim unavailable".into()))?;
        Self::execute_claim(
            &self.jobs,
            self.persistence.as_ref(),
            self.runner.as_ref(),
            &self.completion_tx,
            claim,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir() -> std::io::Result<tempfile::TempDir> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        builder.tempdir()
    }

    use crate::cli_support::cron_scheduler_for_data_dir;
    use crate::job::CronJob;

    fn make_test_scheduler() -> (CronScheduler, tempfile::TempDir) {
        let dir = tempdir().expect("tempdir");
        let scheduler = cron_scheduler_for_data_dir(dir.path().join("cron"));
        (scheduler, dir)
    }

    #[tokio::test]
    async fn test_create_job_validates() {
        let mut job = CronJob::new("", "");
        job.prompt = "".to_string();
        // Validation should fail for empty schedule
        assert!(job.validate().is_err());
    }

    #[tokio::test]
    async fn test_job_status_active_by_default() {
        let job = CronJob::new("* * * * *", "test");
        assert_eq!(job.status, JobStatus::Active);
    }

    #[tokio::test]
    async fn test_scheduler_create_job_roundtrip() {
        let (sched, _dir) = make_test_scheduler();
        let job = CronJob::new("0 * * * *", "hello");
        let id = sched.create_job(job).await.expect("create");
        let loaded = sched.get_job(&id).await.expect("get");
        assert_eq!(loaded.prompt, "hello");
        assert_eq!(sched.list_jobs().await.len(), 1);
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn read_only_scheduler_does_not_create_absent_profile_cron_or_lock() {
        use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
        let tmp = tempdir().unwrap();
        let profile = tmp.path().canonicalize().unwrap().join("profile");
        let cron = profile.join("cron");
        let scheduler = cron_scheduler_for_data_dir(cron.clone());
        assert!(scheduler.read_jobs().await.unwrap().is_empty());
        assert!(scheduler.read_job("missing").await.unwrap().is_none());
        scheduler.load_persisted_jobs().await.unwrap();
        assert!(!profile.exists());
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);

        // Missing beneath an invalid alias or traversal is not safe absence.
        symlink(tmp.path().join("missing-target"), &profile).unwrap();
        assert!(scheduler.read_jobs().await.is_err());
        assert!(std::fs::symlink_metadata(&profile).unwrap().file_type().is_symlink());
        std::fs::remove_file(&profile).unwrap();
        let traversal = cron_scheduler_for_data_dir(profile.join("..").join("cron"));
        assert!(traversal.read_jobs().await.is_err());

        std::fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        assert!(scheduler.read_jobs().await.unwrap().is_empty());
        assert_eq!(std::fs::read_dir(&profile).unwrap().count(), 0);

        for mode in [0o755, 0o500] {
            std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(scheduler.read_jobs().await.is_err());
            assert!(scheduler.read_job("missing").await.is_err());
            assert!(scheduler.load_persisted_jobs().await.is_err());
            assert!(!cron.exists());
            assert_eq!(std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777, mode);
        }
        std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o700)).unwrap();
        symlink(profile.join("does-not-exist"), &cron).unwrap();
        assert!(scheduler.read_jobs().await.is_err());
        assert!(std::fs::symlink_metadata(&cron).unwrap().file_type().is_symlink());
        std::fs::remove_file(&cron).unwrap();
        std::fs::DirBuilder::new().mode(0o755).create(&cron).unwrap();
        assert!(scheduler.read_jobs().await.is_err());
        assert_eq!(std::fs::metadata(&cron).unwrap().permissions().mode() & 0o777, 0o755);
        std::fs::set_permissions(&cron, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(scheduler.read_jobs().await.unwrap().is_empty());

        let corrupt = cron.join("corrupt.json");
        std::fs::write(&corrupt, b"invalid fixture").unwrap();
        std::fs::set_permissions(&corrupt, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(scheduler.read_jobs().await.is_err());
        assert_eq!(std::fs::read(&corrupt).unwrap(), b"invalid fixture");
        assert_eq!(std::fs::read_dir(&cron).unwrap().count(), 1);
        assert!(!profile.join("gateway.lock").exists());
        assert!(!cron.join(".credential-write.lock").exists());
    }

    #[tokio::test]
    async fn legacy_sqlite_scheduler_read_refuses_without_creating_database() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("missing").join("cron.db");
        let persistence: Arc<dyn JobPersistence> = Arc::new(crate::SqliteJobPersistence::with_path(path.clone()));
        let runner = Arc::new(FakeExecutor::new(persistence.clone(), false));
        let scheduler = CronScheduler::construct(persistence, runner, Authority::Unbound);
        assert!(scheduler.read_jobs().await.is_err());
        assert!(scheduler.load_persisted_jobs().await.is_err());
        assert!(!path.parent().unwrap().exists());
    }

    // Synthetic runner: no LLM, provider, tool, network or messaging adapter.
    struct FakeExecutor {
        persistence: Arc<dyn JobPersistence>,
        calls: std::sync::atomic::AtomicUsize,
        active: Arc<std::sync::atomic::AtomicUsize>,
        block: bool,
        started: Notify,
    }
    impl FakeExecutor {
        fn new(persistence: Arc<dyn JobPersistence>, block: bool) -> Self {
            Self {
                persistence,
                calls: Default::default(),
                active: Default::default(),
                block,
                started: Notify::new(),
            }
        }
    }
    #[async_trait::async_trait]
    impl JobExecutor for FakeExecutor {
        async fn run(&self, job: &CronJob) -> Result<AgentResult, CronError> {
            use std::sync::atomic::Ordering;
            struct Active(Arc<std::sync::atomic::AtomicUsize>);
            impl Drop for Active {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.active.fetch_add(1, Ordering::SeqCst);
            let _active = Active(self.active.clone());
            let persisted = self
                .persistence
                .load_jobs()
                .await
                .unwrap()
                .into_iter()
                .find(|p| p.id == job.id)
                .unwrap();
            assert_eq!(
                persisted.status,
                JobStatus::Running,
                "claim must be durable before executor"
            );
            assert_eq!(persisted.run_count, job.run_count);
            self.started.notify_one();
            if self.block {
                std::future::pending::<()>().await;
            }
            Ok(AgentResult {
                finished_naturally: true,
                ..Default::default()
            })
        }
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        persistence: Arc<dyn JobPersistence>,
        executor: Arc<FakeExecutor>,
        scheduler: CronScheduler,
    }
    impl Fixture {
        fn new(block: bool) -> Self {
            let tmp = tempdir().unwrap();
            let persistence: Arc<dyn JobPersistence> =
                Arc::new(crate::FileJobPersistence::with_dir(tmp.path().join("cron")));
            let executor = Arc::new(FakeExecutor::new(persistence.clone(), block));
            let scheduler = CronScheduler::with_executor(persistence.clone(), executor.clone());
            Self {
                _tmp: tmp,
                persistence,
                executor,
                scheduler,
            }
        }
        fn reopened(&self) -> CronScheduler {
            CronScheduler::with_executor(self.persistence.clone(), self.executor.clone())
        }
        async fn create_due(&self) -> String {
            let mut job = CronJob::new("* * * * *", "synthetic fixture");
            job.next_run = Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap());
            job.repeat = Some(2);
            self.scheduler.create_job(job).await.unwrap()
        }
    }
    #[tokio::test]
    async fn scheduled_claim_is_durable_before_runner_and_repeat_has_future_next_run() {
        use std::sync::atomic::Ordering;
        let f = Fixture::new(false);
        let id = f.create_due().await;
        let now = DateTime::from_timestamp(1_700_000_001, 0).unwrap();
        let claim = CronScheduler::claim(
            &f.scheduler.jobs,
            f.persistence.as_ref(),
            &id,
            now,
            FireTrigger::Scheduled,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(CronScheduler::claim(
            &f.scheduler.jobs,
            f.persistence.as_ref(),
            &id,
            now,
            FireTrigger::Scheduled
        )
        .await
        .unwrap()
        .is_none());
        assert!(matches!(
            f.scheduler.run_job(&id).await,
            Err(CronError::JobRunning(_))
        ));
        assert!(f.scheduler.pause_job(&id).await.is_err());
        assert!(f.scheduler.remove_job(&id).await.is_err());
        let (tx, mut rx) = broadcast::channel(4);
        CronScheduler::execute_claim(
            &f.scheduler.jobs,
            f.persistence.as_ref(),
            f.executor.as_ref(),
            &Some(tx.clone()),
            claim,
        )
        .await
        .unwrap();
        let after = f.scheduler.get_job(&id).await.unwrap();
        assert_eq!(after.status, JobStatus::Active);
        assert_eq!(after.run_count, 1);
        assert!(after.next_run.unwrap() > after.last_run.unwrap());
        assert_eq!(f.persistence.load_jobs().await.unwrap()[0], after);
        assert!(rx.try_recv().is_ok());
        assert!(CronScheduler::claim(
            &f.scheduler.jobs,
            f.persistence.as_ref(),
            &id,
            after.last_run.unwrap(),
            FireTrigger::Scheduled
        )
        .await
        .unwrap()
        .is_none());
        let claim = CronScheduler::claim(
            &f.scheduler.jobs,
            f.persistence.as_ref(),
            &id,
            after.next_run.unwrap(),
            FireTrigger::Scheduled,
        )
        .await
        .unwrap()
        .unwrap();
        CronScheduler::execute_claim(
            &f.scheduler.jobs,
            f.persistence.as_ref(),
            f.executor.as_ref(),
            &Some(tx),
            claim,
        )
        .await
        .unwrap();
        let after = f.scheduler.get_job(&id).await.unwrap();
        assert_eq!(after.status, JobStatus::Completed);
        assert_eq!(after.next_run, None);
        assert_eq!(after.run_count, 2);
        assert_eq!(f.executor.calls.load(Ordering::SeqCst), 2);
        assert!(rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn persisted_running_is_never_due_and_owner_restart_holds_uncertain_job() {
        use std::sync::atomic::Ordering;
        let f = Fixture::new(false);
        let id = f.create_due().await;
        let now = DateTime::from_timestamp(1_700_000_001, 0).unwrap();
        // Simulate process losing its claim before any known completion; no
        // runner result is available to the replacement process.
        let _claim = CronScheduler::claim(
            &f.scheduler.jobs,
            f.persistence.as_ref(),
            &id,
            now,
            FireTrigger::Scheduled,
        )
        .await
        .unwrap()
        .unwrap();
        let reopened = f.reopened();
        reopened.load_persisted_jobs().await.unwrap();
        assert_eq!(
            reopened.get_job(&id).await.unwrap().status,
            JobStatus::Running
        );
        assert!(CronScheduler::claim(
            &reopened.jobs,
            f.persistence.as_ref(),
            &id,
            now,
            FireTrigger::Scheduled
        )
        .await
        .unwrap()
        .is_none());
        assert!(matches!(
            reopened.run_job(&id).await,
            Err(CronError::JobRunning(_))
        ));
        // Host gateway only invokes this after acquiring its exclusive lease.
        reopened
            .recover_interrupted_jobs_after_owner_restart()
            .await
            .unwrap();
        let interrupted = reopened.get_job(&id).await.unwrap();
        assert_eq!(interrupted.status, JobStatus::Interrupted);
        assert!(interrupted.next_run.is_none());
        assert_eq!(interrupted.run_count, 0);
        assert_eq!(f.persistence.load_jobs().await.unwrap()[0], interrupted);
        assert!(matches!(
            reopened.run_job(&id).await,
            Err(CronError::JobInterrupted(_))
        ));
        assert!(reopened.resume_job(&id).await.is_err());
        assert!(reopened.pause_job(&id).await.is_err());
        let mut change = interrupted.clone();
        change.status = JobStatus::Active;
        assert!(reopened.update_job(&id, change).await.is_err());
        let second_restart = f.reopened();
        second_restart.load_persisted_jobs().await.unwrap();
        assert!(!second_restart
            .get_job(&id)
            .await
            .unwrap()
            .is_due(Utc::now()));
        assert_eq!(f.executor.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn stopped_inflight_synthetic_execution_is_interrupted_without_completion_or_replay() {
        use std::sync::atomic::Ordering;
        let f = Fixture::new(true);
        let id = f.create_due().await;
        let claim = CronScheduler::claim(
            &f.scheduler.jobs,
            f.persistence.as_ref(),
            &id,
            Utc::now(),
            FireTrigger::Scheduled,
        )
        .await
        .unwrap()
        .unwrap();
        let (tx, mut rx) = broadcast::channel(4);
        let jobs = f.scheduler.jobs.clone();
        let persistence = f.persistence.clone();
        let executor = f.executor.clone();
        let handle = tokio::spawn(async move {
            let _ = CronScheduler::execute_claim(
                &jobs,
                persistence.as_ref(),
                executor.as_ref(),
                &Some(tx),
                claim,
            )
            .await;
        });
        // Install the same owned scheduler task/stop boundary, avoiding any
        // environment-dependent sleep interval or real provider.
        *f.scheduler.task.lock().await = Some(handle);
        *f.scheduler.running.lock().await = true;
        tokio::time::timeout(Duration::from_secs(1), f.executor.started.notified())
            .await
            .unwrap();
        assert_eq!(f.executor.active.load(Ordering::SeqCst), 1);
        f.scheduler.stop().await;
        assert_eq!(f.executor.active.load(Ordering::SeqCst), 0);
        assert_eq!(f.executor.calls.load(Ordering::SeqCst), 1);
        assert!(rx.try_recv().is_err());
        let reopened = f.reopened();
        reopened.load_persisted_jobs().await.unwrap();
        assert_eq!(
            reopened.get_job(&id).await.unwrap().status,
            JobStatus::Interrupted
        );
        assert!(CronScheduler::claim(
            &reopened.jobs,
            f.persistence.as_ref(),
            &id,
            Utc::now(),
            FireTrigger::Scheduled
        )
        .await
        .unwrap()
        .is_none());
        assert!(reopened.run_job(&id).await.is_err());
        assert_eq!(f.executor.calls.load(Ordering::SeqCst), 1);
    }

    struct FailingPersistence {
        inner: crate::FileJobPersistence,
        fail_running: bool,
        fail_completion: bool,
        fail_pause: bool,
    }
    #[async_trait::async_trait]
    impl JobPersistence for FailingPersistence {
        async fn save_jobs(
            &self,
            jobs: &[CronJob],
        ) -> Result<(), crate::persistence::CronPersistenceError> {
            self.inner.save_jobs(jobs).await
        }
        async fn load_jobs(
            &self,
        ) -> Result<Vec<CronJob>, crate::persistence::CronPersistenceError> {
            self.inner.load_jobs().await
        }
        async fn read_jobs(&self) -> Result<Vec<CronJob>, crate::persistence::CronPersistenceError> {
            self.inner.read_jobs().await
        }
        async fn delete_job(
            &self,
            id: &str,
        ) -> Result<(), crate::persistence::CronPersistenceError> {
            self.inner.delete_job(id).await
        }
        async fn save_job(
            &self,
            job: &CronJob,
        ) -> Result<(), crate::persistence::CronPersistenceError> {
            if (self.fail_running && job.status == JobStatus::Running)
                || (self.fail_completion && job.run_count > 0)
                || (self.fail_pause && job.status == JobStatus::Paused)
            {
                return Err(std::io::Error::other("synthetic persistence failure").into());
            }
            self.inner.save_job(job).await
        }
    }
    #[tokio::test]
    async fn failed_claim_save_never_dispatches_and_failed_pause_preserves_idle_state() {
        use std::sync::atomic::Ordering;
        let tmp = tempdir().unwrap();
        let p: Arc<dyn JobPersistence> = Arc::new(FailingPersistence {
            inner: crate::FileJobPersistence::with_dir(tmp.path().join("cron")),
            fail_running: true,
            fail_completion: false,
            fail_pause: true,
        });
        let executor = Arc::new(FakeExecutor::new(p.clone(), false));
        let scheduler = CronScheduler::with_executor(p.clone(), executor.clone());
        let mut job = CronJob::new("* * * * *", "synthetic");
        job.next_run = Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap());
        let id = scheduler.create_job(job.clone()).await.unwrap();
        assert!(CronScheduler::claim(
            &scheduler.jobs,
            p.as_ref(),
            &id,
            Utc::now(),
            FireTrigger::Scheduled
        )
        .await
        .is_err());
        assert!(scheduler.run_job(&id).await.is_err());
        assert!(scheduler.pause_job(&id).await.is_err());
        assert_eq!(scheduler.get_job(&id).await.unwrap(), job);
        assert_eq!(p.load_jobs().await.unwrap()[0], job);
        assert_eq!(executor.calls.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn failed_completion_persistence_withholds_event_and_holds_claim() {
        use std::sync::atomic::Ordering;
        let tmp = tempdir().unwrap();
        let p: Arc<dyn JobPersistence> = Arc::new(FailingPersistence {
            inner: crate::FileJobPersistence::with_dir(tmp.path().join("cron")),
            fail_running: false,
            fail_completion: true,
            fail_pause: false,
        });
        let executor = Arc::new(FakeExecutor::new(p.clone(), false));
        let scheduler = CronScheduler::with_executor(p.clone(), executor.clone());
        let mut job = CronJob::new("* * * * *", "synthetic");
        job.next_run = Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap());
        let id = scheduler.create_job(job).await.unwrap();
        let claim = CronScheduler::claim(
            &scheduler.jobs,
            p.as_ref(),
            &id,
            Utc::now(),
            FireTrigger::Scheduled,
        )
        .await
        .unwrap()
        .unwrap();
        let (tx, mut rx) = broadcast::channel(4);
        assert!(CronScheduler::execute_claim(
            &scheduler.jobs,
            p.as_ref(),
            executor.as_ref(),
            &Some(tx),
            claim
        )
        .await
        .is_err());
        assert!(rx.try_recv().is_err());
        let stored = p.load_jobs().await.unwrap().remove(0);
        assert_eq!(stored.status, JobStatus::Interrupted);
        assert_eq!(scheduler.get_job(&id).await.unwrap(), stored);
        assert!(scheduler.run_job(&id).await.is_err());
        assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn idle_pause_resume_remove_and_manual_repeat_count_survive_reload() {
        let f = Fixture::new(false);
        let id = f.create_due().await;
        f.scheduler.pause_job(&id).await.unwrap();
        let reopened = f.reopened();
        reopened.load_persisted_jobs().await.unwrap();
        assert_eq!(
            reopened.get_job(&id).await.unwrap().status,
            JobStatus::Paused
        );
        reopened.run_job(&id).await.unwrap(); // explicit manual smoke
        let paused = reopened.get_job(&id).await.unwrap();
        assert_eq!(paused.status, JobStatus::Paused);
        assert_eq!(paused.run_count, 0);
        assert!(paused.last_run.is_some());
        reopened.resume_job(&id).await.unwrap();
        let resumed = reopened.get_job(&id).await.unwrap();
        assert_eq!(resumed.status, JobStatus::Active);
        assert!(resumed.next_run.unwrap() > resumed.last_run.unwrap());
        reopened.remove_job(&id).await.unwrap();
        assert!(f.persistence.load_jobs().await.unwrap().is_empty());
    }
    #[tokio::test]
    async fn shared_profile_lease_refuses_stale_independent_mutations_and_recovers_only_after_release(
    ) {
        use std::sync::atomic::Ordering;
        let tmp = tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let cron = home.join("cron");
        let independent = cron_scheduler_for_data_dir(cron.clone());
        let mut job = CronJob::new("* * * * *", "synthetic fixture");
        job.next_run = Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap());
        let id = independent.create_job(job).await.unwrap();
        let stale = independent.read_job(&id).await.unwrap().unwrap();
        // The independent scheduler cached its old Active record. The owner
        // takes the actual same profile lock and records a durable claim.
        let lease = Arc::new(ProfileCronLease::acquire(&home).unwrap());
        let persistence: Arc<dyn JobPersistence> =
            Arc::new(crate::FileJobPersistence::with_dir(cron.clone()));
        let executor = Arc::new(FakeExecutor::new(persistence.clone(), false));
        let owner = CronScheduler::construct(
            persistence.clone(),
            executor.clone(),
            Authority::Gateway(lease.clone()),
        );
        owner.load_persisted_jobs().await.unwrap();
        let _claim = CronScheduler::claim(
            &owner.jobs,
            persistence.as_ref(),
            &id,
            stale.next_run.unwrap(),
            FireTrigger::Scheduled,
        )
        .await
        .unwrap()
        .unwrap();
        let stored_path = cron.join(format!("{id}.json"));
        let before = std::fs::read(&stored_path).unwrap();
        assert_eq!(
            independent.read_job(&id).await.unwrap().unwrap().status,
            JobStatus::Running
        );
        assert_eq!(std::fs::read(&stored_path).unwrap(), before);
        assert!(matches!(
            independent.pause_job(&id).await,
            Err(CronError::OwnerBusy)
        ));
        assert!(matches!(
            independent.resume_job(&id).await,
            Err(CronError::OwnerBusy)
        ));
        assert!(matches!(
            independent.remove_job(&id).await,
            Err(CronError::OwnerBusy)
        ));
        assert!(matches!(
            independent
                .update_job_if_current(&id, &stale, stale.clone())
                .await,
            Err(CronError::OwnerBusy)
        ));
        assert!(matches!(
            independent
                .create_job(CronJob::new("* * * * *", "other"))
                .await,
            Err(CronError::OwnerBusy)
        ));
        assert!(matches!(
            independent.run_job(&id).await,
            Err(CronError::ManualUnavailable)
        ));
        assert!(independent
            .recover_interrupted_jobs_after_owner_restart()
            .await
            .is_err());
        independent.stop().await;
        assert_eq!(std::fs::read(&stored_path).unwrap(), before);
        assert_eq!(executor.calls.load(Ordering::SeqCst), 0);
        // Distinct profile is independent; same-profile second owner refused.
        let other = tempdir().unwrap();
        let other_scheduler = cron_scheduler_for_data_dir(other.path().join("cron"));
        assert!(other_scheduler
            .create_job(CronJob::new("* * * * *", "different profile"))
            .await
            .is_ok());
        assert!(matches!(
            ProfileCronLease::acquire(&home),
            Err(CronError::OwnerBusy)
        ));
        drop(owner);
        drop(lease);
        let next_lease = Arc::new(ProfileCronLease::acquire(&home).unwrap());
        let recovered = CronScheduler::construct(
            persistence.clone(),
            executor.clone(),
            Authority::Gateway(next_lease.clone()),
        );
        recovered.load_persisted_jobs().await.unwrap();
        recovered
            .recover_interrupted_jobs_after_owner_restart()
            .await
            .unwrap();
        let held = independent.read_job(&id).await.unwrap().unwrap();
        assert_eq!(held.status, JobStatus::Interrupted);
        assert_eq!(held.run_count, stale.run_count);
        assert_eq!(held.last_run, stale.last_run);
        assert!(held.next_run.is_none());
        assert!(independent.remove_job(&id).await.is_err());
        drop(recovered);
        drop(next_lease);
        // Fresh independent owner can explicitly remove held job; stale
        // exact snapshot cannot resurrect it or reactivate uncertainty.
        assert!(independent.resume_job(&id).await.is_err());
        independent.remove_job(&id).await.unwrap();
        assert!(independent.read_job(&id).await.unwrap().is_none());
        assert!(independent
            .update_job_if_current(&id, &stale, stale.clone())
            .await
            .is_err());
        let replacement = independent
            .create_job(CronJob::new("* * * * *", "new reviewed fixture"))
            .await
            .unwrap();
        assert_ne!(replacement, id);
        let replacement_job = independent.read_job(&replacement).await.unwrap().unwrap();
        assert!(replacement_job.next_run.unwrap() > replacement_job.created_at);
        assert_eq!(executor.calls.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn manual_executor_retains_exact_owner_lease_until_cancelled_future_ends() {
        use std::sync::atomic::Ordering;
        let tmp = tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let persistence: Arc<dyn JobPersistence> =
            Arc::new(crate::FileJobPersistence::with_dir(home.join("cron")));
        let executor = Arc::new(FakeExecutor::new(persistence.clone(), true));
        let lease = Arc::new(ProfileCronLease::acquire(&home).unwrap());
        let mut owner = CronScheduler::construct(
            persistence.clone(),
            executor.clone(),
            Authority::Gateway(lease.clone()),
        );
        let (tx, mut rx) = broadcast::channel(4);
        owner.set_completion_broadcast(tx);
        let owner = Arc::new(owner);
        let id = owner
            .create_job(CronJob::new("* * * * *", "synthetic manual"))
            .await
            .unwrap();
        let task_owner = owner.clone();
        let task_id = id.clone();
        let handle = tokio::spawn(async move { task_owner.run_job(&task_id).await });
        tokio::time::timeout(Duration::from_secs(1), executor.started.notified())
            .await
            .unwrap();
        let stored = owner.read_job(&id).await.unwrap().unwrap();
        assert_eq!(stored.status, JobStatus::Running);
        assert_eq!(stored.run_count, 0);
        // Caller-visible owner released; in-flight manual future's owner Arc
        // is still alive and keeps the real lock until abort/join.
        drop(owner);
        drop(lease);
        assert!(matches!(
            ProfileCronLease::acquire(&home),
            Err(CronError::OwnerBusy)
        ));
        handle.abort();
        assert!(handle.await.is_err());
        assert_eq!(executor.active.load(Ordering::SeqCst), 0);
        assert!(rx.try_recv().is_err());
        let next_lease = Arc::new(ProfileCronLease::acquire(&home).unwrap());
        let recovered = CronScheduler::construct(
            persistence,
            executor.clone(),
            Authority::Gateway(next_lease),
        );
        recovered.load_persisted_jobs().await.unwrap();
        recovered
            .recover_interrupted_jobs_after_owner_restart()
            .await
            .unwrap();
        let held = recovered.read_job(&id).await.unwrap().unwrap();
        assert_eq!(held.status, JobStatus::Interrupted);
        assert!(held.next_run.is_none());
        assert_eq!(held.run_count, 0);
        assert_eq!(held.last_run, None);
        assert!(recovered.run_job(&id).await.is_err());
        assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
    }
}

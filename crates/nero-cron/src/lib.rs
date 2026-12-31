#![allow(
    clippy::len_zero,
    clippy::redundant_closure,
    clippy::trim_split_whitespace,
    clippy::unnecessary_map_or,
    dropping_references
)]
//! # nero-cron
//!
//! Cron job scheduler for Nero Agent (Requirement 13).
//!
//! Provides a cron-based scheduler that can create, manage, persist, and
//! execute recurring agent tasks. Jobs are defined by a cron expression
//! schedule, an agent prompt, and optional skill/model/deliver configurations.
//!
//! A durable `running` record is a pre-dispatch claim, not a result. The
//! exclusive native gateway owner marks surviving claims `interrupted` at
//! restart without replaying them. An interrupted job requires explicit
//! owner review/recreation; it cannot be resumed or manually triggered.
//! This protects the single owned scheduler, not distributed exactly-once
//! execution or external delivery guarantees.

pub mod backend;
pub mod cli_support;
pub mod completion;
pub mod job;
pub mod owner_lease;
pub mod persistence;
pub use owner_lease::ProfileCronLease;
pub mod runner;
pub mod scheduler;

// Re-export primary types
pub use backend::ScheduledCronjobBackend;
pub use cli_support::{cron_scheduler_for_data_dir, MinimalCronLlm};
pub use completion::CronCompletionEvent;
pub use job::{CronJob, DeliverConfig, DeliverTarget, JobStatus, ModelConfig};
pub use persistence::{FileJobPersistence, JobPersistence, SqliteJobPersistence};
pub use runner::CronRunner;
pub use scheduler::{CronError, CronScheduler};

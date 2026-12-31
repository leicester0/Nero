//! Cron job management endpoints.

use axum::extract::{Path, State};
use axum::Json;

use super::types::*;
use crate::{HttpError, HttpServerState};

fn no_scheduler() -> HttpError {
    HttpError {
        status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
        message: "cron scheduler not configured".to_string(),
    }
}

fn cron_error(error: nero_cron::CronError) -> HttpError {
    use axum::http::StatusCode;
    use nero_cron::CronError;
    let status = match &error {
        CronError::JobNotFound(_) => StatusCode::NOT_FOUND,
        CronError::InvalidJob(_) => StatusCode::BAD_REQUEST,
        CronError::OwnerBusy
        | CronError::JobRunning(_)
        | CronError::JobInterrupted(_)
        | CronError::JobConflict
        | CronError::JobAlreadyExists(_) => StatusCode::CONFLICT,
        CronError::ManualUnavailable | CronError::OwnerRequired => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    HttpError {
        status,
        message: error.to_string(),
    }
}

/// GET /api/cron/jobs
pub async fn list_jobs(
    State(state): State<HttpServerState>,
) -> Result<Json<Vec<CronJobResponse>>, HttpError> {
    let sched = state.cron_scheduler.as_ref().ok_or_else(no_scheduler)?;
    let jobs = sched.read_jobs().await.map_err(cron_error)?;
    Ok(Json(jobs.into_iter().map(into_cron_response).collect()))
}

/// POST /api/cron/jobs
pub async fn create_job(
    State(state): State<HttpServerState>,
    Json(body): Json<CronJobCreate>,
) -> Result<Json<CronJobResponse>, HttpError> {
    let sched = state.cron_scheduler.as_ref().ok_or_else(no_scheduler)?;
    let mut job = nero_cron::CronJob::new(&body.schedule, &body.prompt);
    job.name = body.name;
    if let Some(deliver) = body.deliver {
        let target = match deliver.as_str() {
            "local" => nero_cron::DeliverTarget::Local,
            "telegram" => nero_cron::DeliverTarget::Telegram,
            "discord" => nero_cron::DeliverTarget::Discord,
            "slack" => nero_cron::DeliverTarget::Slack,
            "email" => nero_cron::DeliverTarget::Email,
            _ => nero_cron::DeliverTarget::Local,
        };
        job.deliver = Some(nero_cron::DeliverConfig {
            target,
            platform: None,
        });
    }
    let id = sched.create_job(job).await.map_err(cron_error)?;
    let created = sched
        .read_job(&id)
        .await
        .map_err(cron_error)?
        .ok_or_else(|| cron_error(nero_cron::CronError::JobConflict))?;
    Ok(Json(into_cron_response(created)))
}

/// POST /api/cron/jobs/{job_id}/pause
pub async fn pause_job(
    State(state): State<HttpServerState>,
    Path(job_id): Path<String>,
) -> Result<Json<OkResponse>, HttpError> {
    let sched = state.cron_scheduler.as_ref().ok_or_else(no_scheduler)?;
    sched.pause_job(&job_id).await.map_err(cron_error)?;
    Ok(Json(OkResponse { ok: true }))
}

/// POST /api/cron/jobs/{job_id}/resume
pub async fn resume_job(
    State(state): State<HttpServerState>,
    Path(job_id): Path<String>,
) -> Result<Json<OkResponse>, HttpError> {
    let sched = state.cron_scheduler.as_ref().ok_or_else(no_scheduler)?;
    sched.resume_job(&job_id).await.map_err(cron_error)?;
    Ok(Json(OkResponse { ok: true }))
}

/// POST /api/cron/jobs/{job_id}/trigger
pub async fn trigger_job(
    State(state): State<HttpServerState>,
    Path(job_id): Path<String>,
) -> Result<Json<OkResponse>, HttpError> {
    let sched = state.cron_scheduler.as_ref().ok_or_else(no_scheduler)?;
    sched.run_job(&job_id).await.map_err(cron_error)?;
    Ok(Json(OkResponse { ok: true }))
}

/// DELETE /api/cron/jobs/{job_id}
pub async fn delete_job(
    State(state): State<HttpServerState>,
    Path(job_id): Path<String>,
) -> Result<Json<OkResponse>, HttpError> {
    let sched = state.cron_scheduler.as_ref().ok_or_else(no_scheduler)?;
    sched.remove_job(&job_id).await.map_err(cron_error)?;
    Ok(Json(OkResponse { ok: true }))
}

fn into_cron_response(job: nero_cron::CronJob) -> CronJobResponse {
    let deliver_str = job
        .deliver
        .as_ref()
        .map(|d| format!("{:?}", d.target).to_lowercase());

    CronJobResponse {
        id: job.id.clone(),
        name: job.name.clone(),
        prompt: job.prompt.clone(),
        schedule: CronScheduleInfo {
            kind: "cron".to_string(),
            expr: job.schedule.clone(),
            display: job.schedule.clone(),
        },
        schedule_display: job.schedule.clone(),
        enabled: job.status == nero_cron::JobStatus::Active,
        state: job.status.to_string(),
        deliver: deliver_str,
        last_run_at: job.last_run.map(|t| t.to_rfc3339()),
        next_run_at: job.next_run.map(|t| t.to_rfc3339()),
        last_error: None,
    }
}

//! Owner-terminal source staging only. Two distinct exact reviews of the same
//! typed plan/manifest in one process. No worker runtime, engine, export path,
//! arbitrary command, deserialized grant, or noninteractive confirmation.
use nero_config::project_registry::{ProjectStore, SourceStageReceipt};
use nero_core::AgentError;
use serde_json::{json, Value};
use std::io::{BufRead, IsTerminal, Read, Write};

const MAX_CONFIRMATION_BYTES: u64 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewStep {
    Plan,
    Source,
}
fn refusal(message: &str) -> AgentError {
    AgentError::Io(message.into())
}
fn preview_error() -> AgentError {
    refusal("Source staging review unavailable; no authorization granted")
}

/// Fail closed on EOF, oversized input, wrong phase/plan/digest, extra spaces,
/// or invalid UTF-8. A TTY gate precedes this function in the only host route.
fn exact_line(input: impl BufRead, expected: &str) -> Result<bool, AgentError> {
    let mut input = input.take(MAX_CONFIRMATION_BYTES);
    let mut line = String::new();
    let count = input
        .read_line(&mut line)
        .map_err(|_| refusal("Confirmation input unavailable"))?;
    if count == 0 || count as u64 >= MAX_CONFIRMATION_BYTES || !line.ends_with('\n') {
        return Ok(false);
    }
    let line = line.strip_suffix('\n').unwrap_or("");
    let line = line.strip_suffix('\r').unwrap_or(line);
    Ok(line == expected)
}
fn digest(value: &Value) -> Result<&str, AgentError> {
    value
        .as_str()
        .filter(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .ok_or_else(preview_error)
}
fn fields(value: &Value, keys: &[&str]) -> Result<Value, AgentError> {
    let mut output = serde_json::Map::new();
    for key in keys {
        output.insert(
            (*key).into(),
            value.get(*key).ok_or_else(preview_error)?.clone(),
        );
    }
    Ok(Value::Object(output))
}

/// Manifest metadata displayed only as digest/count/bytes. The typed proposal
/// binds every relative entry and revalidates every hash; none of the source
/// names/content, task description, host paths or provider credentials are
/// printed. Whitelist stable requirement fields instead of dumping internals.
fn safe_plan_preview(value: &Value) -> Result<Value, AgentError> {
    let mut preview = fields(
        value,
        &[
            "plan_id",
            "project_id",
            "task_id",
            "task_revision",
            "role",
            "commit",
            "image",
            "owner_reviewed_plan",
            "engine_attested",
            "image_verified",
            "runtime_isolation_verified",
            "execution_authorized",
        ],
    )?;
    for flag in [
        "owner_reviewed_plan",
        "engine_attested",
        "image_verified",
        "runtime_isolation_verified",
        "execution_authorized",
    ] {
        if value.get(flag).and_then(Value::as_bool) != Some(false) {
            return Err(preview_error());
        }
    }
    let manifest = value.get("export_manifest").ok_or_else(preview_error)?;
    let hash = digest(&manifest["manifest_sha256"])?;
    let count = manifest["entries"]
        .as_array()
        .ok_or_else(preview_error)?
        .len();
    let bytes = manifest["bytes"].as_u64().ok_or_else(preview_error)?;
    if manifest["export_created"].as_bool() != Some(false)
        || manifest["secret_scan_completed"].as_bool() != Some(false)
    {
        return Err(preview_error());
    }
    let requirements = value.get("requirements").ok_or_else(preview_error)?;
    for empty in ["host_bind_mounts", "host_environment", "device_passthrough"] {
        if !requirements[empty].as_array().is_some_and(Vec::is_empty) {
            return Err(preview_error());
        }
    }
    let selected = fields(
        requirements,
        &[
            "image_pull_policy",
            "network",
            "pid_namespace",
            "ipc_namespace",
            "uts_namespace",
            "security_profile",
            "uid",
            "gid",
            "read_only_root",
            "privileged",
            "drop_all_capabilities",
            "no_new_privileges",
            "host_bind_mounts",
            "host_environment",
            "device_passthrough",
            "source_transfer",
            "scratch",
            "scratch_identity",
            "scratch_created",
            "cpu_millis",
            "memory_bytes",
            "pids_limit",
            "tmpfs_bytes",
            "tmpfs_options",
            "scratch_bytes_limit",
            "output_bytes_limit",
            "timeout_seconds",
            "cleanup",
            "entrypoint",
            "failure_policy",
        ],
    )?;
    preview["manifest"] = json!({"sha256":hash,"file_count":count,"bytes":bytes,
        "relative_paths_and_content_omitted":true,"screening_pending":true});
    preview["requirements"] = selected;
    Ok(preview)
}

fn safe_export_preview(value: &Value, plan: &Value) -> Result<Value, AgentError> {
    for key in [
        "plan_id",
        "project_id",
        "task_id",
        "task_revision",
        "commit",
    ] {
        if value.get(key).is_none() || value.get(key) != plan.get(key) {
            return Err(preview_error());
        }
    }
    if digest(&value["manifest_sha256"])? != digest(&plan["manifest"]["sha256"])?
        || value["file_count"] != plan["manifest"]["file_count"]
        || value["bytes"] != plan["manifest"]["bytes"]
        || value["screening_passed"].as_bool() != Some(true)
        || value["export_created"].as_bool() != Some(false)
        || value["execution_authorized"].as_bool() != Some(false)
    {
        return Err(preview_error());
    }
    fields(
        value,
        &[
            "plan_id",
            "project_id",
            "task_id",
            "task_revision",
            "commit",
            "manifest_sha256",
            "file_count",
            "bytes",
            "screening_policy",
            "screening_passed",
            "export_created",
            "execution_authorized",
        ],
    )
}

/// Internal host flow, not a model tool. The only production caller supplies
/// an exact terminal reader after checking both terminal handles.
fn stage_workflow(
    store: &ProjectStore,
    project_id: &str,
    task_id: &str,
    revision: u64,
    image: &str,
    mut confirm: impl FnMut(ReviewStep, &Value, &str) -> Result<bool, AgentError>,
) -> Result<Option<SourceStageReceipt>, AgentError> {
    let proposal = store
        .review_container_plan(project_id, task_id, revision, image)
        .map_err(|_| refusal("Container plan review refused; no source staged"))?;
    let plan_id = proposal.preview().plan_id().to_owned();
    let preview =
        safe_plan_preview(&serde_json::to_value(proposal.preview()).map_err(|_| preview_error())?)?;
    let manifest = digest(&preview["manifest"]["sha256"])?.to_owned();
    let expected = format!("review-plan {plan_id} {manifest}");
    if !confirm(ReviewStep::Plan, &preview, &expected)? {
        return Ok(None);
    }
    let plan = store
        .confirm_container_plan(proposal)
        .map_err(|_| refusal("Container plan confirmation refused; no source staged"))?;
    let export = store
        .review_source_export(plan)
        .map_err(|_| refusal("Source screening or exact scope review refused; no source staged"))?;
    let export_preview = safe_export_preview(
        &serde_json::to_value(export.preview()).map_err(|_| preview_error())?,
        &preview,
    )?;
    let expected = format!("stage-source {plan_id} {manifest}");
    if !confirm(ReviewStep::Source, &export_preview, &expected)? {
        return Ok(None);
    }
    let receipt = store.confirm_source_export(export).map_err(|_| refusal(
        "Source staging failed; no successful receipt. Incomplete private staging may remain; no execution authorized."
    ))?;
    Ok(Some(receipt))
}

pub(crate) fn run(
    store: &ProjectStore,
    project_id: &str,
    task_id: &str,
    revision: u64,
    image: &str,
) -> Result<(), AgentError> {
    // No plan generation, source inspection or mutation on piped input/output.
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(refusal(
            "Source staging requires two interactive owner reviews",
        ));
    }
    let receipt = stage_workflow(
        store,
        project_id,
        task_id,
        revision,
        image,
        |step, preview, expected| {
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                return Err(refusal(
                    "Interactive owner terminal unavailable; source staging refused",
                ));
            }
            let label = match step {
            ReviewStep::Plan => "Review 1 of 2: pinned container plan and exact manifest digest. No image, engine or execution verified.",
            ReviewStep::Source => "Review 2 of 2: stage exact bounded, screened text source locally. Screening is not a secret-free guarantee. No launch, mount or execution authorization.",
        };
            println!("{label}");
            println!(
                "{}",
                serde_json::to_string_pretty(preview).map_err(|_| preview_error())?
            );
            print!("Type '{expected}' exactly to continue: ");
            std::io::stdout()
                .flush()
                .map_err(|_| refusal("Confirmation output unavailable"))?;
            exact_line(std::io::stdin().lock(), expected)
        },
    )?;
    match receipt {
        Some(receipt) => println!(
            "{}",
            serde_json::to_string_pretty(&receipt).map_err(|_| refusal(
                "Source receipt could not be displayed; no execution authorized"
            ))?
        ),
        None => println!(
            "{}",
            json!({"status":"not_staged","export_created":false,"execution_authorized":false})
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nero_config::project_registry::{TaskChange, TaskPlan, TaskRole};
    use std::{
        io::Cursor,
        path::{Path, PathBuf},
        process::Command,
    };

    #[test]
    fn exact_confirmations_refuse_prefix_whitespace_eof_and_oversize() {
        let expected = format!("stage-source fixture {}", "a".repeat(64));
        assert!(exact_line(Cursor::new(format!("{expected}\n")), &expected).unwrap());
        assert!(exact_line(Cursor::new(format!("{expected}\r\n")), &expected).unwrap());
        for invalid in [
            format!(" {expected}\n"),
            format!("{expected} \n"),
            expected.clone(),
            format!("{}\n", expected.replace("stage-source", "review-plan")),
            "yes\n".into(),
            format!("{}\n", "a".repeat(300)),
            String::new(),
        ] {
            assert!(!exact_line(Cursor::new(invalid), &expected).unwrap());
        }
        assert!(exact_line(Cursor::new(vec![0xff, b'\n']), &expected).is_err());
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("/usr/bin/git")
            .current_dir(dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/nonexistent")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "synthetic fixture failed");
        String::from_utf8(out.stdout).unwrap().trim().into()
    }
    struct Fixture {
        _tmp: tempfile::TempDir,
        profile: PathBuf,
        project: PathBuf,
        worker: PathBuf,
        image: String,
    }
    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let base = tmp.path().canonicalize().unwrap();
            let profile = base.join("profile");
            let project = base.join("project");
            let worker = base.join("worker");
            std::fs::create_dir(&profile).unwrap();
            std::fs::create_dir(&project).unwrap();
            git(&project, &["init", "-q"]);
            std::fs::write(
                project.join("local-fixture-name.rs"),
                "fn fixture_content() {}\n",
            )
            .unwrap();
            git(&project, &["add", "."]);
            git(&project, &["commit", "-qm", "fixture"]);
            let commit = git(&project, &["rev-parse", "HEAD"]);
            git(
                &project,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    worker.to_str().unwrap(),
                    &commit,
                ],
            );
            let store = ProjectStore::open(&profile).unwrap();
            store
                .register_reviewed(store.review("project", "Fixture", &project).unwrap())
                .unwrap();
            let task = TaskPlan {
                id: "dev".into(),
                project_id: "project".into(),
                role: TaskRole::Developer,
                title: "Fixture".into(),
                description: "private fixture task description".into(),
                worker_directory: worker.clone(),
                commit,
                dependencies: vec![],
            };
            store
                .apply_reviewed_task(store.review_task_proposal(task).unwrap())
                .unwrap();
            store
                .apply_reviewed_task(
                    store
                        .review_task_change("project", "dev", 1, TaskChange::ReviewPlan)
                        .unwrap(),
                )
                .unwrap();
            Self {
                _tmp: tmp,
                profile,
                project,
                worker,
                image: format!(
                    "registry.example.invalid/nero/worker@sha256:{}",
                    "a".repeat(64)
                ),
            }
        }
        fn store(&self) -> ProjectStore {
            ProjectStore::open(&self.profile).unwrap()
        }
        fn inspect_preview(&self, preview: &Value) {
            let printed = serde_json::to_string(preview).unwrap();
            for private in [
                self.profile.to_str().unwrap(),
                self.project.to_str().unwrap(),
                self.worker.to_str().unwrap(),
                "local-fixture-name.rs",
                "fixture_content",
                "private fixture task description",
            ] {
                assert!(!printed.contains(private));
            }
            assert_eq!(preview["execution_authorized"], false);
        }
    }
    #[test]
    fn first_or_second_decline_never_creates_stage() {
        let f = Fixture::new();
        let store = f.store();
        let before = std::fs::read(f.profile.join("project.tasks.json")).unwrap();
        let mut phases = Vec::new();
        let result = stage_workflow(
            &store,
            "project",
            "dev",
            2,
            &f.image,
            |phase, preview, phrase| {
                phases.push(phase);
                f.inspect_preview(preview);
                assert!(phrase.starts_with("review-plan "));
                Ok(false)
            },
        )
        .unwrap();
        assert!(result.is_none());
        assert_eq!(phases, vec![ReviewStep::Plan]);
        assert!(!f.profile.join("source-staging").exists());
        let mut phases = Vec::new();
        let result = stage_workflow(
            &store,
            "project",
            "dev",
            2,
            &f.image,
            |phase, preview, phrase| {
                phases.push(phase);
                f.inspect_preview(preview);
                assert!(phrase.starts_with(if phase == ReviewStep::Plan {
                    "review-plan "
                } else {
                    "stage-source "
                }));
                Ok(phase == ReviewStep::Plan)
            },
        )
        .unwrap();
        assert!(result.is_none());
        assert_eq!(phases, vec![ReviewStep::Plan, ReviewStep::Source]);
        assert!(!f.profile.join("source-staging").exists());
        assert_eq!(
            std::fs::read(f.profile.join("project.tasks.json")).unwrap(),
            before
        );
    }
    #[test]
    fn synthetic_two_exact_reviews_stage_only_and_preserve_manifest_binding() {
        let f = Fixture::new();
        let store = f.store();
        let mut first = None;
        let result = stage_workflow(
            &store,
            "project",
            "dev",
            2,
            &f.image,
            |step, preview, phrase| {
                f.inspect_preview(preview);
                assert!(!f.profile.join("source-staging").exists());
                match step {
                    ReviewStep::Plan => {
                        assert_eq!(preview["manifest"]["screening_pending"], true);
                        first = Some(phrase.strip_prefix("review-plan ").unwrap().to_owned());
                    }
                    ReviewStep::Source => {
                        assert_eq!(preview["screening_passed"], true);
                        assert_eq!(phrase.strip_prefix("stage-source "), first.as_deref());
                    }
                }
                // Synthetic trusted callback; production route instead reads exact TTY line.
                exact_line(Cursor::new(format!("{phrase}\n")), phrase)
            },
        )
        .unwrap()
        .unwrap();
        let value = serde_json::to_value(result).unwrap();
        assert_eq!(value["export_created"], true);
        assert_eq!(value["execution_authorized"], false);
        assert_eq!(value["runtime_isolation_verified"], false);
        let staged = f.profile.join(value["staged_source"].as_str().unwrap());
        assert_eq!(
            std::fs::read(staged.join("local-fixture-name.rs")).unwrap(),
            b"fn fixture_content() {}\n"
        );
        assert!(!staged.join(".git").exists());
    }
}

#![cfg(unix)]
use nero_config::project_registry::ProjectStore;
use std::{path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("/usr/bin/git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/nonexistent")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "fixture Git failed");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

#[test]
fn owner_worker_verify_reports_only_readiness_and_refuses_dirty() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let profile = base.join("profile");
    let project = base.join("project");
    let worker = base.join("worker");
    std::fs::create_dir(&profile).unwrap();
    std::fs::create_dir(&project).unwrap();
    git(&project, &["init", "-q"]);
    std::fs::write(project.join("test.txt"), "fixture").unwrap();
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
    let cli = || {
        Command::new(env!("CARGO_BIN_EXE_nero"))
            .env_clear()
            .env("HOME", &profile)
            .env("NERO_HOME", &profile)
            .args([
                "-C",
                profile.to_str().unwrap(),
                "project",
                "worker-verify",
                "project",
                worker.to_str().unwrap(),
                &commit,
            ])
            .output()
            .unwrap()
    };
    let result = cli();
    assert!(
        result.status.success(),
        "{:?}",
        String::from_utf8_lossy(&result.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["project_id"], "project");
    assert_eq!(json["commit"], commit);
    assert_eq!(json["detached_clean_linked_worktree"], true);
    assert_eq!(json["runtime_isolation_verified"], false);
    assert_eq!(json["execution_authorized"], false);
    std::fs::write(worker.join("unexpected"), "fixture").unwrap();
    assert!(!cli().status.success());
}

#[test]
fn project_task_board_cli_lists_and_refuses_noninteractive_mutation() {
    use nero_config::project_registry::{TaskPlan, TaskRole};
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let profile = base.join("profile");
    let project = base.join("project");
    let worker = base.join("worker");
    std::fs::create_dir(&profile).unwrap();
    std::fs::create_dir(&project).unwrap();
    git(&project, &["init", "-q"]);
    std::fs::write(project.join("test.txt"), "fixture").unwrap();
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
    let plan = TaskPlan {
        id: "dev".into(),
        project_id: "project".into(),
        role: TaskRole::Developer,
        title: "Fixture".into(),
        description: "Planning only".into(),
        worker_directory: worker,
        commit,
        dependencies: vec![],
    };
    store
        .apply_reviewed_task(store.review_task_proposal(plan).unwrap())
        .unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_nero"))
            .env_clear()
            .env("HOME", &profile)
            .env("NERO_HOME", &profile)
            .args(["-C", profile.to_str().unwrap(), "project"])
            .args(args)
            .output()
            .unwrap()
    };
    let before = std::fs::read(profile.join("project.tasks.json")).unwrap();
    let response = cli(&["task-list", "project"]);
    assert!(response.status.success());
    let json: serde_json::Value = serde_json::from_slice(&response.stdout).unwrap();
    assert_eq!(json[0]["state"], "proposed");
    assert_eq!(json[0]["execution_authorized"], false);
    let report = cli(&["task-candidate-evidence", "project", "dev", "1"]);
    assert!(report.status.success());
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(report["developer_state"], "proposed");
    assert_eq!(report["owner_recorded_evidence_complete"], false);
    assert_eq!(report["tester"]["missing_required_evidence"], true);
    assert_eq!(report["reviewer"]["missing_required_evidence"], true);
    assert_eq!(report["release_ready"], false);
    assert_eq!(report["merge_authorized"], false);
    assert_eq!(report["execution_authorized"], false);
    assert!(!cli(&["task-candidate-evidence", "project", "dev", "2"]).status.success());
    assert!(!cli(&["task-review", "project", "dev", "1"])
        .status
        .success());
    assert!(!cli(&["task-review", "project", "dev", "1", "--yes"])
        .status
        .success());
    assert!(!cli(&["task-cancel", "project", "dev", "1"])
        .status
        .success());
    assert_eq!(
        std::fs::read(profile.join("project.tasks.json")).unwrap(),
        before
    );
    use nero_config::project_registry::TaskChange;
    store
        .apply_reviewed_task(
            store
                .review_task_change("project", "dev", 1, TaskChange::ReviewPlan)
                .unwrap(),
        )
        .unwrap();
    let before_plan = std::fs::read(profile.join("project.tasks.json")).unwrap();
    let image = format!(
        "registry.example.invalid/nero/worker@sha256:{}",
        "a".repeat(64)
    );
    assert!(!cli(&["container-plan", "project", "dev", "2", &image])
        .status
        .success());
    assert!(
        !cli(&["container-plan", "project", "dev", "2", &image, "--yes"])
            .status
            .success()
    );
    // An approved planning task is still not export authorization; source
    // staging must refuse pipes and all shortcut/destination/command flags.
    for args in [
        vec!["source-stage", "project", "dev", "2", &image],
        vec!["source-stage", "project", "dev", "2", &image, "--yes"],
        vec![
            "source-stage",
            "project",
            "dev",
            "2",
            &image,
            "--destination",
            "/arbitrary",
        ],
        vec![
            "source-stage",
            "project",
            "dev",
            "2",
            &image,
            "--command",
            "fixture",
        ],
        vec![
            "source-stage",
            "project",
            "dev",
            "2",
            &image,
            "--model",
            "fixture",
        ],
    ] {
        let result = cli(&args);
        assert!(!result.status.success());
        assert!(!String::from_utf8_lossy(&result.stdout).contains("export_created"));
    }
    assert!(!profile.join("source-staging").exists());
    assert_eq!(
        std::fs::read(profile.join("project.tasks.json")).unwrap(),
        before_plan
    );
}

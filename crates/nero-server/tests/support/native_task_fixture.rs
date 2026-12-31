//! Synthetic owner-board fixture shared by the web and native paint tests.
//! All repositories and worktrees are fresh local tempdirs, no network or
//! ambient user Git configuration. Only fixture writes under authorized test.
use nero_config::project_registry::{ProjectStore, TaskChange, TaskPlan, TaskRole};
use std::path::Path;
fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("/usr/bin/git")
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
    assert!(output.status.success(), "isolated board fixture Git failed");
    String::from_utf8(output.stdout).unwrap().trim().into()
}
pub fn create_board(home: &Path) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let store = ProjectStore::open(home).unwrap();
    for (project_id, name, items) in [
        (
            "project-k",
            "Project K",
            vec![
                ("planned", "Planned <fixture>", TaskRole::Developer, 0),
                ("reviewed", "Reviewed fixture", TaskRole::Tester, 1),
                ("evidence", "Evidence fixture", TaskRole::Reviewer, 2),
                ("cancelled", "Cancelled fixture", TaskRole::Developer, 3),
            ],
        ),
        (
            "other-project",
            "Other project",
            vec![("other-task", "FOREIGN_TASK_PRIVATE", TaskRole::Developer, 0)],
        ),
    ] {
        let project = base.join(project_id);
        std::fs::create_dir(&project).unwrap();
        git(&project, &["init", "-q"]);
        std::fs::write(
            project.join("project-private.txt"),
            "PROJECT_FILE_CONTENT_PRIVATE",
        )
        .unwrap();
        git(&project, &["add", "."]);
        git(&project, &["commit", "-qm", "fixture"]);
        let commit = git(&project, &["rev-parse", "HEAD"]);
        store
            .register_reviewed(store.review(project_id, name, &project).unwrap())
            .unwrap();
        for (id, title, role, transition) in items {
            let worker = base.join(format!("worker-{id}"));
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
            store
                .apply_reviewed_task(
                    store
                        .review_task_proposal(TaskPlan {
                            id: id.into(),
                            project_id: project_id.into(),
                            role,
                            title: title.into(),
                            description: "PRIVATE_DESCRIPTION_NOT_DISPLAYED".into(),
                            worker_directory: worker,
                            commit: commit.clone(),
                            dependencies: vec![],
                        })
                        .unwrap(),
                )
                .unwrap();
            if transition == 1 || transition == 2 {
                store
                    .apply_reviewed_task(
                        store
                            .review_task_change(project_id, id, 1, TaskChange::ReviewPlan)
                            .unwrap(),
                    )
                    .unwrap();
            }
            if transition == 2 {
                store
                    .apply_reviewed_task(
                        store
                            .review_task_change(
                                project_id,
                                id,
                                2,
                                TaskChange::RecordOwnerEvidence {
                                    sha256: "a".repeat(64),
                                },
                            )
                            .unwrap(),
                    )
                    .unwrap();
            } else if transition == 3 {
                store
                    .apply_reviewed_task(
                        store
                            .review_task_change(project_id, id, 1, TaskChange::Cancel)
                            .unwrap(),
                    )
                    .unwrap();
            }
        }
    }
    temp
}

/// Add one exact owner-recorded candidate and three specialist handoffs to the
/// legacy planning fixture. Only local synthetic detached worktrees are used;
/// none of the UI projection operations runs a developer, tester or reviewer.
pub fn create_candidate_board(home: &Path) -> (tempfile::TempDir, String, String) {
    let temp = create_board(home);
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("project-k");
    let base = git(&project, &["rev-parse", "HEAD"]);
    let store = ProjectStore::open(home).unwrap();
    let developer = root.join("worker-candidate-dev");
    git(&project, &["worktree", "add", "--detach", developer.to_str().unwrap(), &base]);
    store.apply_reviewed_task(store.review_task_proposal(TaskPlan {
        id: "candidate-dev".into(),
        project_id: "project-k".into(),
        role: TaskRole::Developer,
        title: "Developer candidate fixture".into(),
        description: "PRIVATE_DESCRIPTION_NOT_DISPLAYED".into(),
        worker_directory: developer.clone(),
        commit: base.clone(),
        dependencies: vec![],
    }).unwrap()).unwrap();
    store.apply_reviewed_task(store.review_task_change(
        "project-k", "candidate-dev", 1, TaskChange::ReviewPlan,
    ).unwrap()).unwrap();
    std::fs::write(developer.join("candidate.txt"), "CANDIDATE_CONTENT_NOT_DISPLAYED").unwrap();
    git(&developer, &["add", "candidate.txt"]);
    git(&developer, &["commit", "-qm", "candidate fixture"]);
    let candidate = git(&developer, &["rev-parse", "HEAD"]);
    assert_ne!(candidate, base);
    store.apply_reviewed_task(store.review_task_change(
        "project-k", "candidate-dev", 2, TaskChange::RecordDeveloperCandidate {
            sha256: "b".repeat(64),
            commit: candidate.clone(),
        },
    ).unwrap()).unwrap();
    for (id, role, state) in [
        ("candidate-test", TaskRole::Tester, "evidence"),
        ("candidate-review", TaskRole::Reviewer, "reviewed"),
        ("candidate-cancelled", TaskRole::Reviewer, "cancelled"),
        ("unreviewed-old-input", TaskRole::Tester, "planned"),
    ] {
        let input = if state == "planned" { &base } else { &candidate };
        let worker = root.join(format!("worker-{id}"));
        git(&project, &["worktree", "add", "--detach", worker.to_str().unwrap(), input]);
        let mut dependencies = vec!["candidate-dev".into()];
        if id == "candidate-review" { dependencies.push("candidate-test".into()); }
        store.apply_reviewed_task(store.review_task_proposal(TaskPlan {
            id: id.into(),
            project_id: "project-k".into(),
            role,
            title: format!("{} fixture", id),
            description: "PRIVATE_DESCRIPTION_NOT_DISPLAYED".into(),
            worker_directory: worker,
            commit: input.to_owned(),
            dependencies,
        }).unwrap()).unwrap();
        if state == "planned" { continue; }
        store.apply_reviewed_task(store.review_task_change(
            "project-k", id, 1, TaskChange::ReviewCandidate {
                developer_task_id: "candidate-dev".into(),
            },
        ).unwrap()).unwrap();
        if state == "evidence" {
            store.apply_reviewed_task(store.review_task_change(
                "project-k", id, 2, TaskChange::RecordOwnerEvidence { sha256: "c".repeat(64) },
            ).unwrap()).unwrap();
        } else if state == "cancelled" {
            store.apply_reviewed_task(store.review_task_change(
                "project-k", id, 2, TaskChange::Cancel,
            ).unwrap()).unwrap();
        }
    }
    (temp, base, candidate)
}

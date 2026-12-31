//! E2E：短生命周期真实 `nero gateway start` 子进程（无聊天适配器，仅 cron + webhook 侧车）。
//!
//! - 等待 `gateway.pid` 出现即视为就绪；
//! - `nero gateway status` 应报告 running；
//! - 对子进程发 `SIGINT`，与交互式 Ctrl+C 一致，触发清理并删除 PID 文件。
//!
//! Windows 上信号语义与 `kill` 不同，测试仅在 Unix 注册。

#[cfg(unix)]
mod unix {
    use assert_cmd::cargo::cargo_bin;
    use assert_cmd::Command;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Command as SysCommand, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    fn private_tempdir() -> std::io::Result<tempfile::TempDir> {
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
    }

    const READY_TIMEOUT: Duration = Duration::from_secs(60);
    const EXIT_TIMEOUT: Duration = Duration::from_secs(30);

    fn wait_gateway_ready(pid_path: &Path, child: &mut std::process::Child) -> u32 {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!(
                    "timeout waiting for {}; child id {:?}",
                    pid_path.display(),
                    child.id()
                );
            }
            if let Ok(Some(status)) = child.try_wait() {
                panic!(
                    "gateway exited before ready (status={status}); expected {}",
                    pid_path.display()
                );
            }
            if let Ok(raw) = fs::read_to_string(pid_path) {
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    return pid;
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn wait_child_exit(
        child: &mut std::process::Child,
        deadline: Instant,
    ) -> std::process::ExitStatus {
        loop {
            if let Ok(Some(s)) = child.try_wait() {
                return s;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timeout waiting for gateway child to exit");
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn e2e_gateway_subprocess_lifecycle_start_status_sigint() {
        let dir = private_tempdir().expect("tempdir");
        let home = dir.path();
        let pid_path = home.join("gateway.pid");

        let mut child = SysCommand::new(cargo_bin("nero"))
            .env_clear()
            .env("HOME", home)
            .env("NERO_HOME", home)
            .args(["gateway", "start"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn nero gateway start");

        let file_pid = wait_gateway_ready(&pid_path, &mut child);
        assert_eq!(
            file_pid,
            child.id(),
            "gateway PID must match the spawned worker"
        );

        let mut status = Command::cargo_bin("nero").expect("nero binary");
        status.env("NERO_HOME", home).args(["gateway", "status"]);
        let out = status.assert().success().get_output().stdout.clone();
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("running"),
            "expected 'running' in gateway status, got: {text:?}"
        );

        let kill_st = SysCommand::new("kill")
            .args(["-INT", &file_pid.to_string()])
            .status()
            .expect("kill -INT");
        assert!(kill_st.success(), "kill -INT failed: {kill_st:?}");

        let status = wait_child_exit(&mut child, Instant::now() + EXIT_TIMEOUT);
        assert!(
            status.success(),
            "gateway should exit 0 after SIGINT shutdown, got {status:?}"
        );

        assert!(
            !pid_path.exists(),
            "gateway.pid should be removed after graceful shutdown"
        );
    }

    #[test]
    fn gateway_stop_is_cooperative_and_cannot_signal_an_unrelated_pid() {
        let dir = private_tempdir().unwrap();
        let home = dir.path();
        let pid_path = home.join("gateway.pid");
        // This test process is alive. An arbitrary PID file without the
        // worker's lease must not authorize any signal or state removal.
        let unrelated_pid = std::process::id().to_string();
        fs::write(&pid_path, &unrelated_pid).unwrap();
        fs::set_permissions(&pid_path, fs::Permissions::from_mode(0o600)).unwrap();
        let output = SysCommand::new(cargo_bin("nero"))
            .env_clear()
            .env("HOME", home)
            .env("NERO_HOME", home)
            .args(["gateway", "stop"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(fs::read_to_string(&pid_path).unwrap(), unrelated_pid);
        fs::remove_file(&pid_path).unwrap();

        struct Guard(std::process::Child);
        impl Drop for Guard {
            fn drop(&mut self) {
                if self.0.try_wait().ok().flatten().is_none() {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
        }
        let mut child = Guard(
            SysCommand::new(cargo_bin("nero"))
                .env_clear()
                .env("HOME", home)
                .env("NERO_HOME", home)
                .args(["gateway", "start"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        );
        let file_pid = wait_gateway_ready(&pid_path, &mut child.0);
        assert_eq!(file_pid, child.0.id());
        // A second worker may not take over the same live lease.
        let duplicate = SysCommand::new(cargo_bin("nero"))
            .env_clear()
            .env("HOME", home)
            .env("NERO_HOME", home)
            .args(["gateway", "start"])
            .output()
            .unwrap();
        assert!(!duplicate.status.success());
        assert_eq!(
            fs::read_to_string(&pid_path).unwrap().trim(),
            file_pid.to_string()
        );
        let stop = SysCommand::new(cargo_bin("nero"))
            .env_clear()
            .env("HOME", home)
            .env("NERO_HOME", home)
            .args(["gateway", "stop"])
            .output()
            .unwrap();
        assert!(stop.status.success());
        let status = wait_child_exit(&mut child.0, Instant::now() + EXIT_TIMEOUT);
        assert!(status.success());
        assert!(!pid_path.exists());
        assert!(!home.join("gateway.control").exists());
    }
    #[test]
    fn gateway_owner_restart_holds_persisted_running_claim_without_replay() {
        let dir = private_tempdir().unwrap();
        let home = dir.path();
        let cron = home.join("cron");
        fs::create_dir(&cron).unwrap();
        fs::set_permissions(&cron, fs::Permissions::from_mode(0o700)).unwrap();
        let mut job = nero_cron::CronJob::new("* * * * *", "synthetic claim fixture");
        job.status = nero_cron::JobStatus::Running;
        job.next_run = Some(chrono::Utc::now() - chrono::Duration::minutes(1));
        let path = cron.join(format!("{}.json", job.id));
        fs::write(&path, serde_json::to_vec_pretty(&job).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        struct Guard(std::process::Child);
        impl Drop for Guard {
            fn drop(&mut self) {
                if self.0.try_wait().ok().flatten().is_none() {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
        }
        for _ in 0..2 {
            // No keys, external endpoint, registered webhook, or live model.
            let mut child = Guard(
                SysCommand::new(cargo_bin("nero"))
                    .env_clear()
                    .env("HOME", home)
                    .env("NERO_HOME", home)
                    .env("NERO_CRON_TICK_SECS", "1")
                    .args(["gateway", "start"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            let pid = wait_gateway_ready(&home.join("gateway.pid"), &mut child.0);
            assert_eq!(pid, child.0.id());
            // Recovery occurs before readiness, and subsequent poll must not
            // turn uncertain work into a fresh StubProvider run.
            let held: nero_cron::CronJob =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(held.status, nero_cron::JobStatus::Interrupted);
            assert_eq!(held.run_count, 0);
            assert!(held.next_run.is_none());
            thread::sleep(Duration::from_millis(1250));
            let after: nero_cron::CronJob =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(after, held);
            let stop = SysCommand::new(cargo_bin("nero"))
                .env_clear()
                .env("HOME", home)
                .env("NERO_HOME", home)
                .args(["gateway", "stop"])
                .output()
                .unwrap();
            assert!(stop.status.success());
            assert!(wait_child_exit(&mut child.0, Instant::now() + EXIT_TIMEOUT).success());
            assert!(!home.join("gateway.pid").exists());
        }
    }
    #[test]
    fn actual_cross_process_cli_cannot_erase_claim_while_same_gateway_lease_owned() {
        let dir = private_tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let cron = home.join("cron");
        fs::create_dir(&cron).unwrap();
        fs::set_permissions(&cron, fs::Permissions::from_mode(0o700)).unwrap();
        // A synthetic previous running owner; no engine/provider/network.
        let owner_a = nero_cron::ProfileCronLease::acquire(&home).unwrap();
        let mut job = nero_cron::CronJob::new("* * * * *", "synthetic owned claim");
        job.status = nero_cron::JobStatus::Running;
        job.next_run = Some(chrono::Utc::now() - chrono::Duration::minutes(1));
        let path = cron.join(format!("{}.json", job.id));
        fs::write(&path, serde_json::to_vec_pretty(&job).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let before = fs::read(&path).unwrap();
        let cli = |args: &[&str]| {
            SysCommand::new(cargo_bin("nero"))
                .env_clear()
                .env("HOME", &home)
                .env("NERO_HOME", &home)
                .args(args)
                .output()
                .unwrap()
        };
        let list = cli(&["cron", "list"]);
        assert!(list.status.success());
        assert!(String::from_utf8_lossy(&list.stdout).contains("Running"));
        let history = cli(&["cron", "history", "--id", &job.id]);
        assert!(history.status.success());
        assert_eq!(
            serde_json::from_slice::<nero_cron::CronJob>(&history.stdout).unwrap(),
            job
        );
        for action in ["pause", "resume", "delete", "run"] {
            assert!(
                !cli(&["cron", action, "--id", &job.id]).status.success(),
                "{action} unexpectedly accepted"
            );
            assert_eq!(fs::read(&path).unwrap(), before);
        }
        assert!(!cli(&[
            "cron",
            "create",
            "--schedule",
            "* * * * *",
            "--prompt",
            "unrelated"
        ])
        .status
        .success());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read_dir(&cron).unwrap().count(), 1);
        drop(owner_a);
        // Actual existing local gateway entrypoint is owner C. The private
        // lease must be relinquished before restart recovery.
        struct Guard(std::process::Child);
        impl Drop for Guard {
            fn drop(&mut self) {
                if self.0.try_wait().ok().flatten().is_none() {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
        }
        let mut child = Guard(
            SysCommand::new(cargo_bin("nero"))
                .env_clear()
                .env("HOME", &home)
                .env("NERO_HOME", &home)
                .env("NERO_CRON_TICK_SECS", "1")
                .args(["gateway", "start"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        assert_eq!(
            wait_gateway_ready(&home.join("gateway.pid"), &mut child.0),
            child.0.id()
        );
        let held: nero_cron::CronJob = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(held.status, nero_cron::JobStatus::Interrupted);
        assert!(held.next_run.is_none());
        assert_eq!(held.run_count, 0);
        assert!(!cli(&["cron", "delete", "--id", &job.id]).status.success());
        assert_eq!(
            serde_json::from_slice::<nero_cron::CronJob>(&fs::read(&path).unwrap()).unwrap(),
            held
        );
        assert!(cli(&["gateway", "stop"]).status.success());
        assert!(wait_child_exit(&mut child.0, Instant::now() + EXIT_TIMEOUT).success());
        // Only after release can explicit idle CRUD remove the uncertain
        // job and create fresh future-schedule work (never manual stub run).
        assert!(!cli(&["cron", "resume", "--id", &job.id]).status.success());
        assert!(!cli(&["cron", "run", "--id", &job.id]).status.success());
        assert!(cli(&["cron", "delete", "--id", &job.id]).status.success());
        assert!(!path.exists());
        assert!(cli(&[
            "cron",
            "create",
            "--schedule",
            "* * * * *",
            "--prompt",
            "new fixture"
        ])
        .status
        .success());
        assert!(!path.exists());
    }
}

//! Exact binary regression for the source-only experimental hold. No real
//! server, provider, network, credentials, or user profile should be opened.
use std::process::Command;

#[test]
fn executable_holds_runtime_before_any_data_creation() {
    let tmp = tempfile::tempdir().unwrap();
    for (index, args) in [
        vec![],
        vec!["--engine", "script"],
        vec!["--engine", "claude", "--listen", "0.0.0.0:7420"],
        vec!["--engine", "script", "--allow-host", "synthetic.invalid"],
    ].into_iter().enumerate() {
        let data = tmp.path().join(format!("not-created-{index}"));
        let out = Command::new(env!("CARGO_BIN_EXE_nero-platform-server"))
            .env_clear().env("HOME", tmp.path())
            .arg("--data-dir").arg(&data).args(args)
            .output().unwrap();
        assert!(!out.status.success());
        assert!(!data.exists());
        assert!(String::from_utf8_lossy(&out.stderr).contains(
            "Experimental platform runtime is held pending safety acceptance."
        ));
    }
}

#[test]
fn help_and_version_do_not_create_a_data_root() {
    let tmp = tempfile::tempdir().unwrap();
    for arg in ["--help", "--version"] {
        let out = Command::new(env!("CARGO_BIN_EXE_nero-platform-server"))
            .env_clear().env("HOME", tmp.path()).current_dir(tmp.path())
            .arg(arg).output().unwrap();
        assert!(out.status.success());
        assert!(!tmp.path().join("data").exists());
        assert!(!tmp.path().join(".nero-platform-experiment").exists());
    }
}

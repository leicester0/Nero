use assert_cmd::Command;
use std::fs;

#[cfg(unix)]
fn private_profile_fixture() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .expect("private profile fixture")
}

#[test]
fn e2e_cli_model_command_prints_current_model() {
    let mut cmd = Command::cargo_bin("nero").expect("binary exists");
    cmd.arg("model");
    cmd.assert().success();
}

#[test]
fn e2e_cli_gateway_status_command_runs() {
    let mut cmd = Command::cargo_bin("nero").expect("binary exists");
    cmd.args(["gateway", "status"]);
    cmd.assert().success();
}

#[cfg(unix)]
#[test]
fn e2e_cli_config_set_persists_model_to_yaml() {
    let dir = private_profile_fixture();
    let mut cmd = Command::cargo_bin("nero").expect("binary exists");
    cmd.env("NERO_HOME", dir.path());
    cmd.args(["config", "set", "model", "openai:gpt-4o-mini"]);
    cmd.assert().success();
    let cfg = dir.path().join("config.yaml");
    assert!(cfg.exists(), "config.yaml should be created");
    let raw = fs::read_to_string(&cfg).expect("read config");
    assert!(
        raw.contains("gpt-4o-mini"),
        "expected model in yaml: {}",
        raw
    );
}

#[cfg(unix)]
#[test]
fn e2e_cli_config_set_dotted_llm_and_get_masks_key() {
    let dir = private_profile_fixture();
    let home = dir.path();
    let mut set = Command::cargo_bin("nero").expect("binary exists");
    set.env("NERO_HOME", home);
    set.args(["config", "set", "llm.openai.api_key", "sk-testkey123456"]);
    set.assert().success();

    let mut get = Command::cargo_bin("nero").expect("binary exists");
    get.env("NERO_HOME", home);
    get.args(["config", "get", "llm.openai.api_key"]);
    let out = get.assert().success().get_output().stdout.clone();
    let text = std::str::from_utf8(&out).expect("utf8");
    assert!(
        text.contains("***"),
        "expected masked api key, got: {text:?}"
    );
}

#[cfg(unix)]
#[test]
fn e2e_cli_config_set_creates_private_profile_and_refuses_unsafe_existing_config() {
    use std::os::unix::fs::PermissionsExt;
    let root = private_profile_fixture();
    let home = root.path().join("fresh-profile");
    let cfg = home.join("config.yaml");
    assert!(!home.exists());
    let mut fresh = Command::cargo_bin("nero").expect("binary exists");
    fresh.env("NERO_HOME", &home);
    fresh.args(["config", "set", "model", "openai:gpt-4o-mini"]);
    fresh.assert().success();
    assert_eq!(fs::metadata(&home).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&cfg).unwrap().permissions().mode() & 0o777, 0o600);
    let original = fs::read(&cfg).unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o644)).unwrap();
    let mut unsafe_set = Command::cargo_bin("nero").expect("binary exists");
    unsafe_set.env("NERO_HOME", &home);
    unsafe_set.args(["config", "set", "model", "openai:another-model"]);
    unsafe_set.assert().failure();
    assert_eq!(fs::read(&cfg).unwrap(), original);
    assert_eq!(fs::metadata(&cfg).unwrap().permissions().mode() & 0o777, 0o644);
}

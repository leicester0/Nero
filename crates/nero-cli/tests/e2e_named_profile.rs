//! Actual executable acceptance, only disposable owner-private profiles.
#![cfg(unix)]
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
    process::{Command, Output},
};

fn profile(root: &Path, model: &str, id: &str) {
    nero_config::private_file::ensure_private_directory(root).unwrap();
    nero_config::private_file::write_private_file(&root.join("config.yaml"),
        format!("model: {model}\npersonality: fixture-persona\nmax_turns: 7\nllm_providers:\n  fixture:\n    api_key: fixture-secret-not-real\n").as_bytes()).unwrap();
    nero_agent::session_scope::initialize_http_db(root).unwrap();
    let (conn, _) = nero_agent::session_scope::open_existing_http_db(root, true).unwrap();
    conn.execute("INSERT INTO sessions(id,platform,created_at,updated_at,title) VALUES(?1,'cli','fixture','fixture','private title fixture')",[id]).unwrap();
    conn.execute("INSERT INTO sessions(id,platform,created_at,updated_at,title) VALUES('foreign-http','http','fixture','fixture','private title fixture')",[]).unwrap();
}
fn run(root: &Path, ambient: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nero"))
        .env_clear()
        .env("NERO_HOME", ambient)
        .env("NERO_MODEL", "ambient-model")
        .env("OPENAI_API_KEY", "fixture-ambient-key")
        .args(["--config-dir", root.to_str().unwrap()])
        .args(args)
        .output()
        .unwrap()
}
fn success(out: Output) -> String {
    assert!(out.status.success(), "selected command refused");
    assert!(out.stderr.is_empty());
    String::from_utf8(out.stdout).unwrap()
}
fn refusal(out: Output) {
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(!err.contains("fixture-secret") && !err.contains("ambient-key"));
}
#[test]
fn actual_named_profile_read_only_selects_exact_private_config_and_cli_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("base");
    profile(&root, "default-model", "default-id");
    let a = root.join("profiles/alpha");
    let b = root.join("profiles/beta");
    profile(&a, "alpha-model", "alpha-id");
    profile(&b, "beta-model", "beta-id");
    let paths = [
        root.join("config.yaml"),
        a.join("config.yaml"),
        b.join("config.yaml"),
        root.join("sessions.db"),
        a.join("sessions.db"),
        b.join("sessions.db"),
    ];
    let before: Vec<_> = paths
        .iter()
        .map(fs::read)
        .collect::<Result<_, _>>()
        .unwrap();

    assert_eq!(
        success(run(
            &root,
            &b,
            &["--profile", "alpha", "config", "get", "model"]
        ))
        .trim(),
        "alpha-model"
    );
    assert_eq!(
        success(run(&root, &a, &["--profile", "beta", "model"])).trim(),
        "Current model: beta-model"
    );
    assert_eq!(
        success(run(
            &root,
            &b,
            &["--profile", "default", "config", "get", "model"]
        ))
        .trim(),
        "default-model"
    );
    assert_eq!(
        success(run(
            &root,
            &b,
            &["--profile", "alpha", "config", "get", "personality"]
        ))
        .trim(),
        "fixture-persona"
    );
    assert_eq!(
        success(run(
            &root,
            &a,
            &["--profile", "beta", "config", "get", "max_turns"]
        ))
        .trim(),
        "7"
    );
    assert_eq!(
        success(run(
            &root,
            &b,
            &["--profile", "alpha", "profile", "current"]
        ))
        .trim(),
        "Current selected profile: alpha"
    );
    for (name, id, other) in [
        ("alpha", "alpha-id", "beta-id"),
        ("beta", "beta-id", "alpha-id"),
        ("default", "default-id", "beta-id"),
    ] {
        let result = success(run(&root, &b, &["--profile", name, "sessions", "list"]));
        assert!(
            result.contains(id)
                && !result.contains(other)
                && !result.contains("foreign-http")
                && !result.contains("private title")
        );
    }
    for name in ["missing", "../beta", "/absolute", "Alpha", ".", "a/b"] {
        refusal(run(
            &root,
            &b,
            &["--profile", name, "config", "get", "model"],
        ));
    }
    // The explicit reviewed subset must never fall into legacy raw reveal,
    // provider dispatch, or profile/session mutation.
    for tail in [
        vec!["--profile", "alpha", "config", "get", "llm.fixture.api_key"],
        vec!["--profile", "alpha", "config", "show"],
        vec!["--profile", "alpha", "config", "set", "model", "new"],
        vec!["--profile", "alpha", "chat", "--query", "do not dispatch"],
        vec![
            "--profile",
            "alpha",
            "sessions",
            "delete",
            "--id",
            "alpha-id",
        ],
        vec!["--profile", "alpha", "sessions", "list", "--id", "beta-id"],
        vec!["--profile", "alpha", "--personality", "other", "model"],
    ] {
        refusal(run(&root, &b, &tail));
    }
    symlink(&b, root.join("profiles/link")).unwrap();
    refusal(run(
        &root,
        &b,
        &["--profile", "link", "config", "get", "model"],
    ));
    let unsafe_profile = root.join("profiles/public");
    profile(&unsafe_profile, "public-model", "public-id");
    fs::set_permissions(&unsafe_profile, fs::Permissions::from_mode(0o755)).unwrap();
    refusal(run(
        &root,
        &b,
        &["--profile", "public", "config", "get", "model"],
    ));
    let linked_config = root.join("profiles/linked-config");
    nero_config::private_file::ensure_private_directory(&linked_config).unwrap();
    symlink(a.join("config.yaml"), linked_config.join("config.yaml")).unwrap();
    refusal(run(
        &root,
        &b,
        &["--profile", "linked-config", "config", "get", "model"],
    ));
    let linked_db = root.join("profiles/linked-db");
    nero_config::private_file::ensure_private_directory(&linked_db).unwrap();
    nero_config::private_file::write_private_file(
        &linked_db.join("config.yaml"),
        b"model: fixture",
    )
    .unwrap();
    symlink(a.join("sessions.db"), linked_db.join("sessions.db")).unwrap();
    refusal(run(
        &root,
        &b,
        &["--profile", "linked-db", "sessions", "list"],
    ));
    let no_db = root.join("profiles/no-db");
    nero_config::private_file::ensure_private_directory(&no_db).unwrap();
    nero_config::private_file::write_private_file(&no_db.join("config.yaml"), b"model: fixture")
        .unwrap();
    refusal(run(&root, &b, &["--profile", "no-db", "sessions", "list"]));
    assert!(!no_db.join("sessions.db").exists());
    let broad_db = root.join("profiles/public-db");
    profile(&broad_db, "public-db-model", "public-db-id");
    fs::set_permissions(
        broad_db.join("sessions.db"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    refusal(run(
        &root,
        &b,
        &["--profile", "public-db", "sessions", "list"],
    ));
    let bad_secret = root.join("profiles/bad-secret");
    nero_config::private_file::ensure_private_directory(&bad_secret).unwrap();
    nero_config::private_file::write_private_file(
        &bad_secret.join("config.yaml"),
        format!("model: ghp_{}", "A".repeat(36)).as_bytes(),
    )
    .unwrap();
    refusal(run(&root, &b, &["--profile", "bad-secret", "model"]));
    let wal = root.join("profiles/wal");
    profile(&wal, "wal-model", "wal-id");
    let (conn, _) = nero_agent::session_scope::open_existing_http_db(&wal, true).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    drop(conn);
    refusal(run(&root, &b, &["--profile", "wal", "sessions", "list"]));
    let linked_root = tmp.path().join("linked-root");
    symlink(&root, &linked_root).unwrap();
    refusal(run(
        &linked_root,
        &b,
        &["--profile", "alpha", "config", "get", "model"],
    ));
    let after: Vec<_> = paths
        .iter()
        .map(fs::read)
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(after, before);
    assert!(!root.join("active_profile").exists());
    for dir in [&root, &a, &b] {
        for suffix in ["sessions.db-wal", "sessions.db-shm", "sessions.db-journal"] {
            assert!(!dir.join(suffix).exists());
        }
    }
}

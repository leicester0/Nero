//! Actual native HTTP process, not direct GatewayConfig construction.
//! All endpoints, data and overrides below are disposable local fixtures.
#![cfg(unix)]
use reqwest::{
    blocking::{Client, Response},
    redirect::Policy,
    StatusCode,
};
use std::{
    fs,
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        // The child is exclusively our isolated synthetic server. No other
        // processes, existing profiles or actual providers are involved.
        if self.0.try_wait().ok().flatten().is_none() {
            unsafe {
                libc::kill(self.0.id() as i32, libc::SIGTERM);
            }
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                if self.0.try_wait().ok().flatten().is_some() {
                    return;
                }
                thread::sleep(Duration::from_millis(25));
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
fn start(root: &Path, home: &Path, port: u16, client: &Client, override_env: bool) -> Running {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nero"));
    command
        .env_clear()
        .env("HOME", root)
        .env("NERO_HOME", home)
        .env("TMPDIR", root)
        .env("PATH", "/usr/bin:/bin")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "127.0.0.1")
        .current_dir(root)
        .args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--no-gateway",
            "--no-cron",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if override_env {
        command.env("WEIXIN_ACCOUNT_ID", "synthetic-override");
    }
    let mut running = Running(command.spawn().unwrap());
    let until = Instant::now() + Duration::from_secs(15);
    let url = format!("http://127.0.0.1:{port}/health");
    while Instant::now() < until {
        assert!(
            running.0.try_wait().unwrap().is_none(),
            "isolated listener exited early"
        );
        if client
            .get(&url)
            .send()
            .is_ok_and(|r| r.status() == StatusCode::OK)
        {
            return running;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("isolated listener did not bind");
}
fn post(client: &Client, origin: &str, path: &str, form: &[(&str, &str)]) -> Response {
    client
        .post(format!("{origin}{path}"))
        .header("Origin", origin)
        .form(form)
        .send()
        .unwrap()
}
fn markup(response: Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    response.text().unwrap()
}
fn token(html: &str, name: &str) -> String {
    regex::Regex::new(&format!(
        r#"name="{}" value="([^"]+)""#,
        regex::escape(name)
    ))
    .unwrap()
    .captures(html)
    .expect("actual reviewed form token missing")[1]
        .to_owned()
}

#[test]
fn actual_serve_reopens_reviewed_agent_default_and_timing_without_phantom_platforms() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let home = root.join("profile");
    nero_config::private_file::ensure_private_directory(&home).unwrap();
    // The provider is a real bound local socket with no response handler.
    // No network dispatch whatsoever is permitted in this metadata test.
    let model = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    model.set_nonblocking(true).unwrap();
    let endpoint = format!("http://127.0.0.1:{}/v1", model.local_addr().unwrap().port());
    nero_config::private_file::write_private_file(
        &home.join("config.yaml"),
        serde_json::to_string(&serde_json::json!({
            "model":"local:local-fixture","streaming":{"enabled":false},
            "native_reviewed_agent":true,"llm_providers":{"local":{"base_url":endpoint}},
            // Existing explicit configured platform is not removed by the
            // absent-env fix. Keep disabled; gateway sidecar is not started.
            "platforms":{"weixin":{"enabled":false,"home_channel":"synthetic"}}
        }))
        .unwrap()
        .as_bytes(),
    )
    .unwrap();
    let reserved = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    let origin = format!("http://127.0.0.1:{port}");
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let process = start(&root, &home, port, &client, false);
    let created = post(
        &client,
        &origin,
        "/native/chat/new",
        &[("title", "Isolated synthetic timing conversation")],
    );
    assert_eq!(created.status(), StatusCode::SEE_OTHER);
    let chat = created
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(chat.starts_with("/native/chat/"));
    let get = |path: &str| markup(client.get(format!("{origin}{path}")).send().unwrap());
    let settings = get("/native/settings/model");
    let selected = markup(post(
        &client,
        &origin,
        "/native/settings/model/conversation-review",
        &[
            (
                "conversation_intent",
                &token(&settings, "conversation_intent"),
            ),
            ("conversation_choice", "agent_default"),
        ],
    ));
    assert!(selected.contains("Review exact conversation default"));
    let saved = markup(post(
        &client,
        &origin,
        "/native/settings/model/save",
        &[("model_save_token", &token(&selected, "model_save_token"))],
    ));
    assert!(saved.contains("Conversation default saved"));
    drop(process);
    let process = start(&root, &home, port, &client, false);
    let main = get(&chat);
    assert!(
        main.contains("/agent/default-send") && !main.contains("/agent/prepare"),
        "actual CLI restarted default composer absent"
    );
    let settings = get("/native/settings/model");
    assert!(settings.contains("Saved preference: Standard."));
    let selected = markup(post(
        &client,
        &origin,
        "/native/settings/model/timing-review",
        &[
            ("timing_intent", &token(&settings, "timing_intent")),
            ("timing_choice", "read_only_slow"),
        ],
    ));
    assert!(selected.contains("Review exact Agent response timing"));
    let saved = markup(post(
        &client,
        &origin,
        "/native/settings/model/save",
        &[("model_save_token", &token(&selected, "model_save_token"))],
    ));
    assert!(saved.contains("Agent response timing saved"));
    assert!(
        !get(&chat).contains("/agent/default-send"),
        "old process must not rebind timing"
    );
    drop(process);
    let process = start(&root, &home, port, &client, false);
    assert!(
        get(&chat).contains("/agent/default-send"),
        "actual CLI restarted slow composer absent"
    );
    assert!(get("/native/settings/model").contains("Saved preference: Read-only slower."));
    drop(process);
    // An actual nonempty env overlay is not silently normalized away.
    let process = start(&root, &home, port, &client, true);
    assert!(
        !get(&chat).contains("/agent/default-send"),
        "loaded config with real platform override must refuse"
    );
    assert!(
        !get(&chat).contains("/agent/prepare"),
        "must not fallback to legacy agent"
    );
    drop(process);
    assert_eq!(
        model.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

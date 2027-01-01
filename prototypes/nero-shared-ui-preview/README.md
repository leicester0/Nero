# Held Nero shared UI preview
This is a separate, source-only prototype. Existing desktop/CLI remain unchanged.
The shell loads the actual identical native browser renderer and reviewed Rust
routes, not copied HTML, a mock, Electron, Python, or a hosted site. No Mac
build or runtime acceptance has been performed.

## Dependency plan (official tagged source reviewed)
- Wry 0.58.1, MIT OR Apache-2.0, upstream rust-version 1.92, raw-window-handle
  0.6; macOS objc2 0.6.4 and objc2-web-kit 0.3.2 with system WKWebView.
  https://github.com/tauri-apps/wry/blob/wry-v0.58.1/Cargo.toml
  https://github.com/tauri-apps/wry/blob/wry-v0.58.1/examples/simple.rs
  https://docs.rs/wry/0.58.1/wry/struct.WebViewBuilder.html
  https://github.com/tauri-apps/wry/blob/wry-v0.58.1/src/wkwebview/mod.rs
  The upstream WKWebView implementation selects a nonpersistent data store in
  incognito mode. Verify actual cookie bootstrap, Origin headers, permissions
  and navigation behavior on supported macOS before trusting it.
- Tao 0.38.0, Apache-2.0, upstream rust-version 1.92 and rwh_06.
  https://github.com/tauri-apps/tao/blob/tao-v0.38.0/Cargo.toml
  Compatible in principle with the installed Rust 1.101 compiler and Wry's
  own upstream example dependency. MSRV is not a completed build proof.

Both are exact version pins and macOS-only target dependencies of this
standalone workspace. Neither is in Nero's current Cargo.lock; the root
workspace lock and existing egui dependencies remain unchanged. Do **not**
build or fetch yet. First root approves isolated standalone lock resolution
and transitive license/security review. Generate a fresh prototype lock,
inspect transitive dependencies, license notices, relevant advisory/release
notes and architecture/macOS SDK support; retain that exact lock. No broad
upgrade of existing Nero workspace, no Tauri application framework, Node,
Electron or system package install. If a revised patched upstream version is
chosen, repeat source/APIs/lock review. After approved resolution, build only
the isolated macOS target with --locked --offline, then sign a separate bundle.

## Actual architecture and current limits
nero-server::shared_shell_preview provides the held native-only Axum listener
using the existing native_web router and HttpServerState::build_for_listener.
It atomically binds port 0 on literal IPv4 loopback, uses one-use random
bootstrap header -> host-bound unique HttpOnly/SameSite=Strict cookie, retains
the existing route Host/Origin/fetch-site/approval gates, applies a close
admission guard, and never mounts generic command, dashboard or SPA routes.
The bootstrap/cookie must not appear in logs, DOM, URLs or debug IPC.
No HTTPS on local preview; cookie is not port-bound by browser design, hence
isolated nonpersistent WebView plus exact navigation, native-only prefix and
strict existing CSP. This is not a defense against a compromised same-UID
process. No privileged JS bridge, script, external navigation/download,
autofill or remote resource access. The trusted UI webview is not the
arbitrary browser agent dock.

The first constructor creates a brand-new synthetic private temporary profile
and exact AgentDefault setup from an explicit local model tag and port. It
never opens or migrates an existing profile, requests inference during setup,
or reads real account credentials. Actual explicit user Send may call only
the configured local provider (which may itself relay; use synthetic fixture
for acceptance). No existing app install or replacement. Normal Close refuses
while request/worker/UTC/SQLite claim or typed skill/memory receipt remains;
user must finish/cancel/acknowledge through the actual UI. Forced exit can
lose app-session receipt evidence. Synthetic profile persists for inspection;
test removes only its own fixture after actual close. Existing real-profile
exclusive lifecycle/duplicate server lease, authenticated browser attachment,
same-profile restart/reload preserving drafts and in-process receipt handling,
native quit/menu/OS termination interception, and durable app packaging remain
required before real profile support. In particular current Settings
"restart required" is truthful: this fresh-preview shell does not yet offer
same-profile restart. Do not advise production use. Existing ordinary
browser and egui remain independent, verified workflows; this doesn't
replace or remove them.

## Verification sequence
1. Root tests backend held guard and actual native HTTP smoke:
   cargo test -p nero-server --lib shared_shell_preview --locked --offline
   (actual synthetic local listener, zero model requests). Check wrong Host,
   Origin, duplicate cookie/header, wrong/replayed bootstrap, wrong route,
   blocked close active lease and receipt; exact local routes remain identical.
2. Root coordinates separately approved dependency lock and standalone
   macOS build. Example isolated launch after actual verification:
   nero-shared-ui-preview --isolated-local-model local-fixture 12345
   Use exact synthetic test endpoint, not a live credential/cloud service.
3. Actual WKWebView window and same revision browser with synthetic data;
   measure light/dark screenshot content and layout at same CSS viewport,
   model pill, circular Send, both separate right panels, keyboard focus,
   exact owner scope approve/deny/cancel, no remote/new window/download,
   no cookie leakage, real auth form Origin, native Quit/Close active refusal.
   Verify same-profile restart/draft separately before announcing parity.
4. Only after real acceptance, real provider manager backend and secure
   profile lifecycle, propose replacing current user's app. No production
   claim from source or synthetic guard tests.

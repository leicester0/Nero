# Native Mac and browser acceptance (pending, not run)

This is a first local acceptance plan for the verified development source,
not a release or installation recipe. The cloud regression demonstrates
specific Rust behavior; it does not demonstrate Mac rendering, compatibility
with installed extensions, or pixel-perfect desktop/web parity. The current
agent installation and active projects must remain untouched. Begin only in an
owner-authorized session, after agreeing the exact public commit and test scope.

## Gate A: disposable local profile and build

- Use a fresh checkout of the agreed `leicester0/Nero` development commit in
  a new disposable directory, never a working project or existing agent home.
  Verify `git rev-parse HEAD`, clean status, host architecture, installed Rust
  toolchain and available disk/memory before building. No update, installer,
  global config, shell profile, existing credentials or Docker changes.
- Create a fresh directory with `mktemp -d` and mode `0700`, with separate
  `HOME`, `NERO_HOME` and `TMPDIR` directories. Build artifacts belong in the
  disposable checkout, not the existing agent's target directory. For runtime,
  use an allowlisted environment, not inherited provider/API/telemetry keys,
  and keep the profile private. Do not import user sessions or skills yet.
- Compile both Rust executables from the exact source using the already
  available toolchain and dependencies:

  ```sh
  cargo build --locked --offline --all-features -p nero-cli -p nero-desktop --bin nero --bin nero-desktop
  cargo test --locked --offline --workspace --all-features --no-fail-fast
  ```

  If the Mac lacks a required toolchain/dependency or available resources,
  stop and report; do not silently download, install, or change toolchains.
  Capture test totals, failed/ignored cases and the build exit status. Compare
  the two binaries' hashes and exact source commit (not only screenshots).

## Gate B: local-only UI, with synthetic data and no external model

- Verify the intended port is free first. In the isolated allowlisted runtime
  environment, launch `nero serve --no-gateway --no-cron --host 127.0.0.1
  --port <unused-port>` using the locally built binary. This disables gateway
  adapters and scheduler; no live model or channel is configured. Never bind
  remotely or expose the local server through a tunnel. Launch the locally
  built `nero-desktop` from the same test profile, in an actual Mac desktop
  session; use synthetic content only. Start no other services.
- Open the exact same loopback origin in a dedicated browser tab. For each
  UI, verify an empty new chat, sidebar toggle/search, profile and model
  controls, saved synthetic session display, composer state, keyboard focus,
  right preview and Activity/Files/Customize independently open/close,
  resizing and narrow widths. Confirm interaction has the same intent and
  tone in both native interfaces, while documenting legitimate platform
  differences. Do not call a non-model fixture a live answer or claim the
  saved-response preview is an embedded remote browser.
- Compare screenshots at agreed reference widths, title bar, sidebar icon
  style, spacing, typography, selected state and panel separation. Test light
  and dark appearance, narrow size and keyboard navigation. Exclude synthetic
  fixture values and OS chrome from similarity scoring; record precise
  differences, not a subjective pixel-perfect claim. Capture no personal
  session, credential, browser history, third-party account or private window.
- Verify session labels/history survive restart; a reviewed rename preserves
  the selected synthetic conversation. Preview changes cannot change the wrong
  saved session or draft. Open/close one right panel without mutating the other
  where width allows. File metadata and activity are read-only until their
  explicit owner review paths; do not infer execution from a planning record.
- Verify strict local HTTP boundary with an intentionally wrong Host/Origin and
  non-loopback bind rejection; do not attempt remote connections. Confirm raw
  legacy credentials cannot be read without an explicit selected local key.
  Use only synthetic values, fingerprints or counts in evidence.

## Gate C: optional separately approved real integrations

Only after A and B pass, choose one test model and one portable skill, then
measure cold/warm framework latency separately from inference. Native
text mode requires the selected verified private config. A `${NAME}`
credential reference must resolve from a unique matching selected private
`.env` entry; ambiguous or stale ambient values are refused. Restart or
reload the native context explicitly after changing provider settings.
Optional SSE is buffered to a complete turn, not incremental rendering.
Do not copy
existing agent credentials or execute private extension scripts by default.
For actual worker isolation, use the separate [worker engine acceptance
plan](MAC_WORKER_ENGINE_ACCEPTANCE.md); no real execution is granted by A/B.
Channel, voice, plugin, remote TLS and signed package checks remain separate.

## Stop and evidence rules

Stop only the exact processes started for the fixture, verify they exited,
and remove no existing user folders, containers, tools or configs. A failed
fixture is evidence, not permission to weaken controls. Keep the exact test
logs, UI screenshots containing synthetic data only, and commit ID. The Mac
fixture may be retained for comparison; any cleanup must be restricted to
its explicitly identified disposable paths. A production go/no-go must be
separately reviewed after the remaining parity and operational acceptance.

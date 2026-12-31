# Nero parity and acceptance matrix

**As of 1 January 2027, approximately 04:01 NZ time.** Source matrix initially
reviewed at native `91cecf4c262068af43ee0b05ec6f40d6b7032205` and updated against
latest internal `9345923a598b21f8756a41bd8c44e9d08888e7c4`; behavioral reference pinned to `fc21b1988dfb20325014cc473c25430d595da5c1` (see
[`PROVENANCE.md`](../PROVENANCE.md) for upstream attribution). This is a
source-grounded gap review, not a declaration of full conversion. A Rust
module, feature flag, stub, copied UI file or passing fixture is not evidence
of complete upstream behavior. No percentage or count of converted migration
units is asserted.

**Evidence labels:** Native-tested = specific native behavior exercised by
recorded tests/fixtures. Partial = native implementation exists but materially
narrower or incomplete. Reference = retained JS/TS/other files, not the native
runtime. Unknown = real provider/device behavior not independently validated.
Local acceptance = actual isolated Mac/platform testing still required.

## Current verified baseline

- **Held pre-boundary checkpoint, not the published seventh:** 1,694 passed,
  0 failed, 5 ignored, full locked regression. That code was held for the
  local HTTP boundary correction.
- **Published seventh `75a3194`: 1,695 passed, 0 failed, 5 ignored** (82 result
  rows including zero-test rows), successful build and fresh owner-private
  setup. Actual executable TCP HTTP and WebSocket smoke passed: nonloopback
  startup refused even with a key; local keyed/unkeyed HTTP and both actual
  WebSocket handshakes worked; wrong Host/Origin/forwarding refused. This was
  local socket verification, not a model request or WebSocket message test.
- **Published eighth `2b07637`: 1,710 passed, 0 failed, 5 ignored**
  (82 result rows), both native builds passed. Actual local TCP HTTP/WS
  boundary and fresh owner-private setup smoke passed again. Five standalone
  synthetic Mac acceptance-policy tests passed; no actual Mac engine/image/
  worker/sentinel isolation was exercised. The reviewed skill compatibility
  summary, non-destructive title rename, reversible supporting-file quarantine,
  and legacy active native-turn guard are included. Focused earlier fixture
  failures were corrected before the exact full run.
- The reviewed internal source `60a5304` is represented by the sanitized
  published eighth snapshot. Compatibility metadata is not execution of
  installed extensions. The exact eighth native server was also built and
  passed the synthetic HTTP fixture markup/security checks. The cloud has no
  verified installed browser executable; browser rendering and pixel-level
  plus native Mac visual acceptance remain pending.

- **Published ninth `6589673`: 1,732 passed, 0 failed, 5 ignored**
  (82 result rows), both native builds, four executable smoke checks,
  three fresh-profile setup checks, and actual loopback HTTP/WebSocket
  boundary smoke passed. Independent audit verified all 623 tracked files
  against the source-only manifest. Scheduled work now holds a stable
  owner-private gateway lease; independent CLI and dashboard mutations
  acquire the same lease and re-read durable state before changing it.
  The actual cross-process synthetic CLI test proved a second process
  could not erase an owned claim, and restart held uncertain work without
  replay. This does not establish distributed exactly-once execution or
  real external delivery. The ninth also includes reviewed text-only skill
  import and scoped compatibility metadata, plus an explicit local bearer
  gate on raw configuration and recognized selected-profile secret reveal.

- **Published tenth `74bba39`: 1,740 passed, 0 failed, 5 ignored** (82
  result rows), both native executable builds and the actual executable,
  fresh-profile and loopback HTTP/WebSocket smoke checks passed. Independent
  publication review verified all 625 tracked files. The tenth adds approved
  exact partial memory edits, preserving independently stored sibling entries
  even on collision; noncreating read-only schedule snapshots; and an
  independent close control on the native workspace overlay. The actual
  standalone native server build and synthetic HTTP fixture also passed.
  Browser rendering remains unverified: the available cloud browser could
  not reach the loopback-only fixture, and no browser installation or remote
  exposure was attempted. The isolated [Mac native acceptance plan](MAC_NATIVE_ACCEPTANCE.md)
  is prepared but not run.

- **Published eleventh `f1c81d9`: 1,745 passed, 0 failed, 5 ignored**,
  both native builds and actual loopback, setup and executable smoke passed.
  Actual CLI interactive synthetic Git fixture verified a developer's exact
  recorded candidate and separate tester/reviewer worktree planning. Both
  native Activity projections show candidate identity and reviewed source
  revision, not live execution. Reviewed skill lint tool returns fixed counts
  and advisory rule identifiers only. No real isolated container was run.
- **Published twelfth `330ba59`: 1,751 passed, 0 failed, 5 ignored**
  (82 result rows), both native builds and actual bound HTTP/WS, setup and
  CLI smoke passed. The actual interactive candidate evidence fixture shows
  pending, partial and both-role owner-recorded evidence with all runtime,
  test-execution, release and merge flags false. Bounded exact reviewed
  memory batches are atomic within one private store; native skill advisory
  UI only shows known labels and bounded counts after reviewed selection.
  Independent audit verified all 628 tracked files against the export
  manifest. These are tested development features, not full upstream parity.

- **Published thirteenth `210f08c`: 1,759 passed, 0 failed, 5 ignored**
  (82 result rows), both native builds and all exact executable, setup,
  loopback, candidate evidence, and actual CLI-server native text synthetic
  SSE checks passed. The actual process listener sends to a selected
  configured loopback synthetic provider, commits a complete two-message
  turn, rejects a truncated stream without writing it, and does not pass
  tool calls. Configuration, exact selected destination and captured private
  credential provenance are bound to the immutable native context; stale or
  ambiguous settings refuse requests until reload. Native text mode remains
  tool-free and buffered until completion, not live incremental rendering.
  Both Activity UIs display historical owner-recorded candidate evidence
  counts from a single validated selected-project snapshot. A bounded
  numeric learning graph primitive has 64 pinned pure comparison cases;
  it is library-only, not Graphify or an installed graph plugin. Independent
  audit verified all 630 tracked files; no live model, actual worker, browser
  visual or Mac acceptance is asserted.

- **Published fourteenth `ab6f58c`: 1,767 passed, 0 failed, 5 ignored**
  (82 result rows), both native builds and all exact executable, setup,
  loopback, candidate-evidence and synthetic native text SSE smoke checks
  passed. Both native composers display the validated single/streamed mode
  as complete-only, not live token rendering. Explicit reviewed skill
  description changes require a single safe existing scalar, full raw
  revision, exact old/new description and host review; the body and other
  metadata remain byte-preserved. A held native reviewed-turn planning
  primitive passes private synthetic claim/cancellation/expiry/scope tests
  but is not connected to an HTTP route, UI, model or execution system.
  Independent audit verified all 633 tracked files. Ordinary native text
  mode remains tool-free; no live external integration or Mac acceptance.

- **Published fifteenth `54d3aad`: 1,782 passed, 0 failed, 5 ignored**
  (82 result rows); both native builds and actual setup, loopback, candidate
  and SSE executable smoke passed. Portable skills may contain explicitly
  reviewed bounded supplied reference-only text bundles (up to eight
  references), with atomic no-clobber publication and owned stage cancellation
  cleanup. Crash/private scratch recovery remains separate. Both native UIs
  can separately review only an admitted selected skill's exact description.
  A default-off strict local UTC controller was tested against synthetic
  loopback proposals, owner approval and real UTC reads but had no route.
- **Published sixteenth `d6d710a`: 1,789 passed, 0 failed, 5 ignored** (83
  result rows), both native builds and actual executable/setup/loopback/
  candidate/SSE tests passed. The actual CLI server was also tested with the
  local UTC pilot OFF (no requests) and explicitly ON (one fixed synthetic
  loopback question, exact one-use owner confirmation, actual UTC clock read,
  no forwarding or history mutation, replay and cross-origin refusal).
  Dedicated web link is only eligible under strict verified selected local
  configuration. Desktop UTC interaction and general native agent tools are
  not yet enabled. Actual browser disconnect timing and live provider/worker
  isolation are not established; bounded request/review expiry and explicit
  cancellation are verified. Source-only audit verified all 637 files.

- **Published seventeenth `ef55dc7`: 1,798 passed, 0 failed, 5 ignored**
  (84 result rows), both native executable builds and all exact executable,
  setup, loopback, candidate evidence, SSE and actual CLI restricted UTC
  smoke checks passed. Both native web and desktop now have a matching
  separate default-off local UTC pilot. The native egui fixture exercises
  actual synthetic HTTP proposals, exact local owner approval and host clock
  capture, cancellation/expiry/profile changes and persistent owned worker
  cleanup before ordinary text or rename re-enables. The independent dock
  and floating panel geometry remains verified within one logical point of
  normal rendering rounding, not a screenshot-level Mac visual match.
  Marked-stale configurations remove the desktop card/ephemeral result.
  A reviewed description preview reports fixed advisory before/after lint
  counts only, never writes/authorizes a patch or echoes raw skill content.
  Independent source audit verified 640 files. No general native tools,
  tool-result forwarding, live provider, real Mac or isolated worker proof.

## Capability matrix

| User goal / upstream reference anchor | Native evidence at 91cecf4, updated through internal 9345923 | Remaining limitation / acceptance gate |
|---|---|---|
| **Persistent memory and personal context** — upstream `agent/memory_manager.py`, `agent/memory_provider.py`, `tools/memory_tool_store.py` | **Native-tested (bounded local subset):** `nero-config/src/curated_memory.rs`, `nero-tools/src/backends/memory.rs`, agent prompt/session/lineage code implement curated memory reads, edits, persistence and recognized-secret refusal; recorded config/prompt/snapshot/tool/child tests. | **Partial:** several `nero-agent/src/memory_plugins/*` implementations explicitly contain placeholders for real external calls. Full upstream background learning, retrieval, multi-provider synchronization and compatibility with the existing operator's installed memory extensions are not established. Verify restart, profile isolation, removal and durable updates on Mac; separately approve any real remote memory provider. |
| **Reusable skills, evolving reports and plugins** — upstream `tools/skill_manager_tool.py`, `tools/skills_guard.py`, `tools/skills_hub_install.py` and plugin lifecycle | **Native-tested subset:** `nero-skills/src/{guard,store,patch,support_path}.rs` and agent skill policy; selected-profile admission/settings, exact approved body revisions, scoped supporting text read/create/update/quarantine and safety regression. Native skills suite 60 passes in the earlier focused run; internal 60a5304 adds reviewed, redacted compatibility metadata (63 skills + 7 approval tests passed). | **Partial/unknown:** reviewed compatibility summaries report requirements/metadata without executing scripts or revealing secrets. Generic plugin interfaces and skill management are not proof that existing custom memory/reporting/coding extensions or upstream automatic skill evolution install and behave identically. Test a portable skill and each required local extension on an isolated profile, including restart, permission denial, upgrade and reproducible reports; external plugin calls need their own security acceptance. |
| **Employee bots, independent workspaces and repeatable developer/tester/reviewer flow** — upstream `bots/`, `tools/delegate_task_tool.py`, `tools/kanban_tools.py`, `tools/environments/` | **Native-tested planning/safety subset:** `nero-config/src/project_registry/{worker_verify,task_board,container_plan}.rs` and owner CLI establish registered identity, clean detached exact commit, 2 GiB disk floor, task role/dependency/CAS review, exact owner-recorded candidate and separate specialist worktree identity, both-role historical evidence report, typed image plan, two-owner-review source staging, and strict synthetic engine metadata. `nero-agent/src/sub_agent_orchestrator.rs` now uses bounded text-only delegation, no inherited host tools, no detached child; local-agent backend deliberately refuses unverified nonlocal execution. | **Not actual execution:** no verified Docker/remote backend for isolated worker agents, no independent live employee process/team handoff, no parallel task executor or real resource isolation/cleanup. Worktrees share Git metadata; neither task plan, staged source, nor synthetic preflight grants execution. Before launch, independently verify actual local image/engine/entrypoint, enforce per-worker volume quota and all isolation limits, prove synthetic separate sentinels and exact-owned cleanup; use [Mac acceptance](MAC_WORKER_ENGINE_ACCEPTANCE.md) in the latest internal tree. No current evidence of real parallel worker completion. |
| **Scheduled recurring work and delivery** — upstream `cron/jobs.py`, `cron/executions.py`, `cron/delivery_queue.py` | **Native-tested subset:** `nero-cron/src/{scheduler,runner,persistence}.rs`, `nero-cli/src/gateway_worker.rs`, webhook delivery; real local gateway process lifecycle and synthetic loopback cron completion webhook passed; native cron-focused tests; ninth includes durable Running/Interrupted state, bounded owner-private persistence, exact shared gateway lease and actual cross-process refusal. Empty-tool background cron avoids implicit execution. | **Partial:** serial local scheduler is not a durable multi-worker workflow dispatcher or complete delivery queue; no proof of distributed exactly-once restart/retry, full upstream scheduled job/live delivery behavior, or channel-connected production scheduling. Exercise restart, cancellation, concurrency and live provider only after isolation approval. |
| **Browser/computer-use and visual preview** — upstream `browser/{session,supervisor,session_sandbox}.py`, `tools/browser_tool.py`, `tools/computer_use/` | **Native-tested browser protocol/safety subset:** `nero-tools/src/backends/browser.rs`, central approval policy; recorded actual synthetic CDP protocol checks for navigation failure/literals/discovery and no implicit browser/terminal authority. Native workspace offers a saved-answer preview. | **Partial/unknown:** CDP fixtures do not establish real browser profile isolation, real browsing, supervised desktop computer-use, cloud browser providers or all upstream browser lifecycle features. The native desktop dependency configuration explicitly excludes embedded remote browser/JS runtime; the preview is a saved-answer pane, not full agent-controlled browser. Mac actual browser and separate preview-panel acceptance remain. |
| **Voice/audio and live channels** — upstream `agent/voice_turn_route.py`, `gateway/platforms/`, `tools/tts_tool.py`, desktop voice-composer components | **Native source/fixture partial:** `nero-tools/src/backends/{tts,audio_gen}.rs` contain HTTP media adapter paths; `nero-gateway/src/platforms/` provides many feature-gated channel adapters and local loopback tests. Gateway lifecycle regression is local cron/webhook, not proof of live connector operation. | **Unknown for live transport:** no verified real speech input/output, microphone permission, call/voice session parity, live SMS/channel account sends and receives, credential onboarding, reconnect/backoff, delivery/pairing and platform-specific acceptance. No implication from adapter code; separately test one user-authorized test channel/model at a time. Some formerly Python-backed audio options are explicitly unsupported/future in native source. |
| **Independent model/provider and tool interoperability** — upstream `agent/provider_registry.py`, `agent/credential_pool/`, `tools/mcp/` | **Native-tested synthetic behavior:** `nero-agent/src/{agent_builder,agent_loop,provider}.rs`, `nero-config/src/retired_provider.rs`, `nero-mcp`, central exact approval and fail-closed no-provider paths; native loop/stream/fallback/provider protocol and approval fixtures. The retired optional inference integration is intentionally removed, not an outstanding conversion goal. | **Partial/unknown:** real provider authentication/model selection/streaming/tool calls/rate limits, local-model compatibility, ACP and MCP server integrations, usage/accounting and model-specific capabilities need actual acceptance. Native builder explicitly marks AWS Bedrock as unsupported and returns a real error when no provider configured. Existing test pass or earlier benchmark does not prove end-to-end model speed or parity. |
| **Session history, profiles, review, activity and files UI** — upstream `apps/desktop/`, `gateway/platforms/api_server_*.py` | **Native-tested scoped subset:** `nero-server/src/native_{web,workspace,chat,files,tasks,settings,search,rename}.rs`, `nero-desktop/src/`, session-scope and owner-private profile logic; scoped native chat, title search/rename, owner-review settings, saved-response preview, planning/activity and reviewed folder-metadata inventory. Actual local socket HTTP/WebSocket boundary passed at published 75a3194; internal 60a5304 additionally includes distinct send/rename review tokens and refusal of legacy rename during an active native turn. | **Partial:** file inventory is reviewed metadata, not unrestricted editor/agent file browser; activity shows planning records, not independently running employees. No complete parity with upstream multi-room/device/session routing, notifications, browser media/voice and full desktop/browser pixel-match. Native window/rendering on Mac, browser layout/mobile narrow-screen, keyboard and accessibility checks, separate preview vs activity/files pane usability still need user acceptance. |
| **Transport/server and security** — upstream `gateway/platforms/api_server_authority_runs.py`, `approval/` | **Native-tested scope:** `nero-server`, `nero-agent/src/approval_policy.rs`, native profile, credential/secret handling, bounded profile-lock and scoped review/revision APIs. Current plain HTTP server restricts direct loopback, canonical local Host and same-origin requests; actual published 75a3194 TCP HTTP + WebSocket boundary smoke passed without model traffic. | **Intentional fail-closed limits:** no verified remote TLS/remote UI access, no implicit external authority, no real isolated-worker authorization. Must verify cross-platform filesystem/permissions, network transport, independent security review and crash/restart/upgrade boundaries before production. |
| **Native desktop/web plus platform packaging** — upstream `apps/desktop/`, `apps/bootstrap-installer/` | **Native core and partial native UI:** Rust crates compile and targeted native web/desktop tests pass. `apps/dashboard`, `apps/mobile-app`, `apps/web-app` and `sdk/typescript` retain JS/TS/reference implementations; they are not proof these UI/SDK behaviors have been converted to Rust or are the native runtime. Legacy installer and Homebrew formula references exist in the internal reconstruction; unverified release scripts are omitted from the public development export. | **Reference/unknown/local acceptance:** no verified signed/notarized Mac installer, upgrade/uninstaller, Windows/Linux distributable compatibility or production release. Need clean Mac ARM build/install, permission and resource checks, actual native desktop/browser visual comparison, UI behavior, local persistence and rollback. Decide reference UI/SDK scope explicitly; do not silently count retained JS/TS as native conversion. |

## Recommended next acceptance milestones (ordered)

1. **Freeze exact regression evidence** for the integrated baseline, then
   build/run the native desktop and web on a clean temporary Mac profile.
   Compare the two UIs and both right-hand panels; preserve the existing
   agent installation and data.
2. **Confirm one real model and one portable skill flow** on that profile,
   with bounded reviewed data and no production credentials or implicit tool
   grants. Measure cold/warm framework overhead separately from inference.
3. **Worker engine acceptance:** use synthetic source/markers only and the
   local engine/image/confinement/quota stop gates. Require two isolated
   worker sentinel and cleanup proofs before a separately reviewed project
   worker pilot. No fallback to shared host execution.
4. **Persistent-memory/extension and scheduling parity:** inventory actual
   required skill/plugin behavior, verify restart/isolation/export and
   independently review any compatibility adapters; prove durable task
   lifecycle/cancellation/concurrency before real employee bots.
5. **Per-channel and provider acceptance, packaging and release review:** on
   isolated fixtures, one authorized external integration at a time; then
   signed installers/reversible upgrades, broad security review and exact
   full regression. Production release remains a distinct human decision.

**Conclusion:** substantial native reconstruction and specific verified local
behaviors; full upstream parity, real isolated employee workers, Mac visual
and installer acceptance, and production readiness remain unproven.

### Current reviewed reply and memory work

The eighteenth verified development checkpoint ran 1,808 passing tests, zero
failed and five ignored. The native web optional UTC reply was exercised with
an actual local listener and a synthetic model: both configuration flags must
be explicitly enabled; two distinct approvals admit the fixed clock read and
then the exact clock result to the same local provider. Nothing is saved to
conversation history, and no generic tool is enabled. The portable memory
preview validates supplied text only; a separately reviewed batch is required
to save entries. Native desktop continuation is now also covered by focused
wrapper and egui interaction fixtures, with ordinary capture-only mode retained.
No real provider or actual Mac graphical acceptance has been completed.

The cloud worker environment has no verified container engine, usable engine
socket, KVM, or writable cgroup hierarchy. It cannot attest the required
per-worker scratch/resource limits. The reviewed candidate planning and staged
source remain useful, but independent employee-bot runtime is not verified and
must not silently fall back to shared host execution. Text-only delegate
orchestration is not an independent worker engine; dispatch is currently
sequential. The separate Mac acceptance plan remains the next environment gate.

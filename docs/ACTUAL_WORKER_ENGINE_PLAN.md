# Actual isolated employee workers: engine acceptance and native implementation

**Status: design only. No engine was contacted, no image was pulled, no
container was created, and no project or model was accessed.** Cloud lacks
a usable Docker/OCI engine; real Mac acceptance requires a separately
authorized local test. The existing Linux synthetic process fixture proves
concurrent process supervision, not container isolation. Nothing in this
document supplies an execution grant or changes the active Hermes/Nero setup.

## 1. Preserve the original behavior, not the unsafe environment defaults

Pinned upstream source: `fc21b1988dfb20325014cc473c25430d595da5c1`.

| Original capability / source | Native work required |
| --- | --- |
| `tools/delegate_task_tool.py`, `agent/subagents/spawn.py`, `batch.py`, `child_run.py`, `background.py`: multiple children, independent conversation/terminal/toolset, joined or grouped completion, stop and steering | Actual native per-role child sessions and bounded parallel dispatcher. Existing `nero-agent/src/sub_agent_orchestrator.rs` is one text-only provider completion with no tools; `AgentLoop::execute_tool_calls` awaits delegated calls inline. Merely changing the max count is not enough. |
| `agent/subagents/worktree.py`, `dispatch_receipts.py`, `worker_ledger.py`, `effect_fence.py`: separate Git worktrees, exact dispatch identity, recoverable results and uncertain external effects | Reuse native `ProjectStore` profile/project/task identity, revision-CAS task board, reviewed source export and candidate handoff. Git worktrees share Git metadata; they are not a security sandbox. Add durable, owner-bound execution receipts with interrupted/unknown outcomes rather than blind retry. |
| `terminal_backends/docker.py`: session container creation/exec, resource flags, network mode, reuse; `docker_mount_guard.py`, `docker_ownership.py`, `docker_egress.py`: guarded mounts, ownership and egress | Build a new restricted native OCI adapter. Do **not** copy optional host binds, environment forwarding, mutable image tags, resource-limit omissions, container reuse, root/sudo compatibility modes or arbitrary extra arguments. Native owner security policy is stricter. |
| Original child file/search/patch/process tools and provider/plugin routing | Scope each worker tool to the same verified runtime; always refuse unimplemented tools, remote providers/extensions and host fallback. Persistent selected skills and reporting remain controller-owned until individual compatibility and data authority are reviewed. |

The dormant `crates/nero-environments/src/docker.rs` is **not** that
adapter: it launches by tag using ambient Docker CLI context/environment,
has no mandatory limits, mount or network attestation, accepts an arbitrary
container ID, executes shell commands/heredocs, collects unbounded output
before truncation, and does not stop an engine container on command timeout
or provide exact-owned volume cleanup. Its `ensure_container(&mut self)`
is not called by `execute_command(&self)`. Do not expose it through the
agent. Keep `manager::local_agent_backend` rejecting nonlocal configurations
because the current builtin registry can still contain host file/process
tools. Do not silently fall back to local host execution.

Actual reusable native control-plane sources:

- `nero-config/src/project_registry/{worker_verify,task_board}.rs`:
  canonical selected project, distinct clean detached exact candidate
  worktree, task roles, task revision and owner-recorded candidate evidence.
- `container_plan.rs`: selected role, exact commit, canonical manifest,
  pinned image reference and fixed required runtime policy.
- `container_plan/source_export.rs`: two-step reviewed bounded screened source
  staging, typed one-use receipt. No host bind. No `.git` metadata export.
- `container_plan/engine_preflight.rs`: pure normalized metadata consistency
  check, not an observed engine or security attestation.
- `scripts/cloud-worker-lifecycle-fixture.rs`:
  actual fixed-process barrier, output limits and exact child kill/wait;
  do not reuse same-UID workspace separation as an isolation claim.

## 2. Preconditions on the Mac (read-only, after owner authorization)

Do not restart Docker, change Docker Desktop settings, create a remote
context, enable Kubernetes, install an engine/plugin, prune images, stop
existing containers or touch any user workspace. First select the actual
local Unix socket and trusted installed Docker client **by owner-approved
absolute identity**. On macOS the socket can be a Docker Desktop local VM
proxy; a socket pathname alone cannot attest the ultimate engine. Verify
that provenance and its exact server identity. Do not infer from default
context/name, Docker environment variables or a symlink.

Example owner-operated shell, with placeholders deliberately requiring
the actual approved values. None are assumed to exist now:

```sh
# All inputs must be explicitly verified; no automatic path discovery.
DOCKER='<approved absolute trusted client executable>'
SOCKET='<approved canonical local Unix socket>'
CLIENT_DIR='<new owner-private disposable empty directory>'
IMAGE='<approved fully qualified registry/name@sha256:manifest-digest>'
test -x "$DOCKER" && test -S "$SOCKET" || exit 1
# Verify real paths, owner, inode, mode and socket origin via local metadata;
# reject symlinks/changed identity and unverified Docker Desktop VM routing.
mkdir -m 700 "$CLIENT_DIR/config" "$CLIENT_DIR/home" || exit 1
d() {
  /usr/bin/env -i PATH=/usr/bin:/bin HOME="$CLIENT_DIR/home" \
    DOCKER_CONFIG="$CLIENT_DIR/config" "$DOCKER" \
    --config "$CLIENT_DIR/config" --host "unix://$SOCKET" "$@"
}
d version --format '{{json .Server.Version}}'
d info --format '{{json .ID}} {{json .OSType}} {{json .Architecture}} {{json .Driver}} {{json .CgroupDriver}} {{json .CgroupVersion}}'
d info --format '{{json .SecurityOptions}} {{json .MemoryLimit}} {{json .SwapLimit}} {{json .CpuCfsQuota}} {{json .PidsLimit}}'
# Exact local image only; this command never pulls:
d image inspect "$IMAGE" --format '{{json .Id}} {{json .RepoDigests}} {{json .Os}} {{json .Architecture}} {{json .Variant}} {{json .Config.User}} {{json .Config.Entrypoint}} {{json .Config.Cmd}} {{len .Config.Env}} {{len .Config.Volumes}}'
```

Stop if a required field is absent, contradictory, unsupported or the selected
endpoint/image identity changes. Validate server platform Linux/arm64/v8
(or explicitly selected Linux/amd64 without implicit emulation), exact
manifest digest and config digest, local-only availability and the expected
trusted worker entrypoint. A local tag, image config ID alone or claimed
digest string is not a verified manifest. Do not pull an image to make this
test pass. A future acceptance image should contain only a reviewed static
Linux Rust fixture binary, architecture and build hash pinned, preferably
a scratch image with no inherited `ENV`, `VOLUME`, default `ENTRYPOINT` or
`CMD`. A locally built/imported OCI image is acceptable only if the selected
engine can actually resolve and attest the approved immutable manifest
reference; do not substitute a tag/config digest. Build/import/publish
requires separate authorization and cannot be verified here.

Actual client metadata queries need bounded stdout/stderr, deadline, exact
socket/client revalidation and redaction in the native adapter. The shell
above is read-only owner preflight, not a production adapter or sufficient
attestation. Do not collect raw Docker config, inherited host env, all image
labels, account details or unrelated container inventory.

## 3. Actual isolated runtime acceptance, only after Gate 2 passes

Use the exact two-role synthetic acceptance image, no source or project
data and no live provider. Keep the existing reviewed native plan:
2 CPU cores / 1 GiB hard memory / 64 PIDs / 128 MiB bounded tmpfs /
2 GiB maximum per-worker scratch / 1 MiB bounded total output / 300 s
wall-clock timeout. Confirm host capacity for both workers plus headroom
without interfering with existing workloads. No host mounts, host env,
devices, engine socket or network; numeric unprivileged UID/GID 65532,
read-only root, all caps dropped, no-new-privileges, restrictive seccomp
and platform confinement, private PID/IPC/UTS and verified network isolation.

**Scratch is a mandatory stop gate.** Docker Desktop default local volumes
do not establish a 2 GiB per-volume quota; `--storage-opt size=...` on a
writable image layer cannot establish that quota. Do not modify Desktop
storage or existing containers to try to pass. A possible *volatile* local
driver alternative is a fresh engine-owned named volume backed by a
size-limited tmpfs with no host path. This is an unverified candidate, not a
Mac capability assertion. Test only under explicit authorization. Example
command shape (one unique, preselected name per role):

```sh
# RUN and role determined by the trusted supervisor, never model input;
# create only when those exact fresh names are confirmed absent.
# Optional volatile driver candidate; no retry with weaker options.
d volume create --driver local \
  --label "nero.acceptance.run=$RUN" --label "nero.acceptance.role=$ROLE" \
  --opt type=tmpfs --opt device=tmpfs \
  --opt 'o=size=2147483648,nosuid,nodev,mode=0700,uid=65532,gid=65532' \
  "$VOLUME"
d volume inspect "$VOLUME" --format '{{json .Name}} {{json .Driver}} {{json .Options}} {{json .Labels}}'
```

Do not count this as success from driver options. In the running guest,
verify actual mount type, owner/mode, separate identity and effective
`statvfs` size exactly 2 GiB plus memory accounting/cgroup limits. It is an
upper bound; 1 GiB memory limit means a worker cannot necessarily use
2 GiB and may hit memory first. Do not exhaust memory/disk to prove it.
Volatile data disappears at unmount/stop: stream bounded candidate/evidence
artifacts while the guest is alive; no durable workspace claim. If that
driver or proof fails, stop. A durable quota driver would be a separate
reviewed backend, not an automatic mount or plugin workaround.

Example **native adapter command shape**, not a runnable permission/grant. Do not run the following create/start commands manually; they require the implemented bounded native supervisor and verified guest fixture as well as the separate approval.
The trusted supervisor must generate unique role/container/volume names,
confirm absence, bind returned full immutable container ID and volume
creation identity, and inspect before executing the fixed entrypoint.
Never pass arbitrary model-supplied flags, shell command or image:

```sh
# Requires separately verified confinement policy, actual image/entrypoint,
# fresh owned quota volume, and owner-reviewed acceptance run identity.
# Default security profile is not accepted by name alone: verify actual
# restrictive filter and platform confinement in the selected engine/guest.
d create --pull=never --platform "$PLATFORM" \
  --name "$CONTAINER" \
  --label "nero.acceptance.run=$RUN" --label "nero.acceptance.role=$ROLE" \
  --network none --ipc private --read-only --user 65532:65532 \
  --cap-drop ALL --security-opt no-new-privileges:true \
  --cpus 2 --memory 1073741824 --memory-swap 1073741824 \
  --pids-limit 64 --shm-size 16777216 \
  --tmpfs '/tmp:rw,nosuid,nodev,noexec,size=134217728,mode=0700,uid=65532,gid=65532' \
  --mount "type=volume,src=$VOLUME,dst=/workspace,volume-nocopy" \
  --workdir /workspace --entrypoint /nero-fixture/worker-acceptance \
  --interactive "$IMAGE" sentinel-only "$ROLE"
# Capture exact full ID from create; do not infer it from a label search.
d container inspect "$ID" --format '{{json .Id}} {{json .Image}} {{json .Path}} {{json .Args}} {{json .HostConfig}} {{json .Mounts}}'
# Validate the exact structured results against the reviewed policy before
# start; production must capture only required fields, not raw dump/logs.
# Supervisor invokes attached, bounded streams for the exact owned ID only:
d start --attach --interactive "$ID"
```

Default private PID/UTS must be explicitly checked in inspect and in guest;
never accept host/container namespace joins. Verify default/certified restrictive
seccomp/LSM policy (no unconfined fallback); if needed an explicitly reviewed
local seccomp profile hash is selected as a trusted host-side policy input,
never mounted into guest. Verify no inherited host env, and distinguish
only expected engine-generated HOME/PATH/HOSTNAME from host-forwarded values.
Trusted guest reports fixed field names and pass/fail, not raw environment
or file data. No additional volume, tmpfs, device, host network, port
publication or Docker socket. Inspect exact image User/Env/Volumes/Entrypoint/
Cmd and launch override. The sample assumes exact flag support; absence of any
flag/control is failure, never silently remove it.

## 4. Actual observations, not intended metadata

A native supervisor eventually controls two attached guests concurrently.
Each fixed guest must report ready and remain alive before either is
released, proving overlap. Both receive the same harmless filename in
their distinct volumes, with different fixed role values. The following
are separate PASS/FAIL/NOT TESTED gates:

- **Ownership and running configuration:** immutable container ID returned
  by create, exact engine/socket, full image digest/config, expected role/run
  labels, fixed executable/args, exact volume identity and attachment;
  refuse collision, reuse or stale/unknown ownership.
- **Confinement:** in guest `/proc/self/status` actual UID/GID, effective and
  bounding caps zero, NoNewPrivs and seccomp filter; engine restrictive
  profile and Linux platform security confirmation. Inspect private
  PID/IPC/UTS and guest namespace identities. Root write to fixed known
  image-only path fails; only designated scratch/tmpfs are writable.
- **Host isolation:** check actual mountinfo and engine inspect; no bind
  mount, engine socket, host home or device passthrough. A dedicated
  disposable *synthetic* host marker selected by supervisor is absent from
  both guests. No probing actual user files, credentials, LAN or cloud metadata.
- **Network:** engine NetworkMode=none; guest interfaces/routes only
  loopback, no external route. Do not contact any external system to test.
- **Limits:** actual cgroup CPU quota, memory limit (including swap policy),
  PIDs maximum, tmpfs mount options/sizes and scratch quota accounting.
  Harmless short checks only; never exhaust the host. A lower-cap test
  does not certify a larger profile.
- **Independent workspace:** both role marker reads exact; B cannot access
  A's marker/volume and vice versa (verify only synthetic paths/mounts).
  Both processes genuinely overlap, then both bounded results arrive.
- **Lifecycle:** separate fixed held-worker cancel/timeout and bounded
  stdout/stderr excess; controller stops exact engine container and reaps it
  (killing only Docker client is insufficient). No arbitrary command,
  background child or uncertain process continuation. On timeout or
  cancellation, stop and inspect exact owned ID; do not report success if
  engine cannot confirm the worker has exited.

Cleanup after any outcome: only full immutable IDs and the exact freshly
created volume names, verified against retained owner/run/role/creation
receipt on the same selected engine. First inspect, stop exact owned
container, verify stopped, remove exact container, inspect volume ownership
and absence of attachments, remove exact volume and verify both absent.
Docker named volumes have no immutable container-like ID; use the fresh random
name plus engine identity, actual creation response/time, driver/options,
run/role labels and attachment receipt together. Do not adopt an existing
volume by name, and if this identity is ambiguous do not remove it.
If API outcome is uncertain, mark interrupted/quarantined and ask owner;
never broad-prune, remove by label alone or delete unrelated resources.
Never claim clean recovery after a host/engine crash without observed
reconciliation. Store only bounded redacted result and ownership receipts.

## 5. Native implementation sequence after actual acceptance

1. Separate default-off OCI adapter in `nero-environments`; use explicit
   local Unix HTTP transport (or tightly restricted verified absolute
   client); typed, non-serializable attestation from **actual** observed
   engine/socket/image/guest facts. The existing synthetic preflight
   value must never construct it. Private constructors; verify identity
   again between create/start and before each subsequent operation.
2. Host-only mandatory exact review binds selected profile, project,
   task revision, role, candidate commit, source manifest, selected engine,
   manifest/config/image, runtime controls, run nonce and expiry. Separate
   authorization for launching and for project material. No model-supplied
   host path, Docker socket, image tag, raw command flag, credential, remote
   context or host mount. No HTTP/MCP/UI execution endpoint until the
   verified native path exists.
3. Durable owner-local run state: reviewed -> prepared -> running ->
   terminal (completed / failed / cancelled / timed out / interrupted /
   cleanup uncertain). Record immutable full container/volume identities
   as created and check before cleanup, prevent concurrent duplicate
   dispatch by task+role+revision. On restart never replay arbitrary
   side effects or adopt unproven containers; reconcile exact owned IDs
   with explicit review. Use existing task CAS and owner-private store.
4. Materialize only the separately reviewed typed source stage via bounded
   manifest/file framing into unprivileged guest scratch (paths checked
   relative, no symlinks/hardlinks, sizes/digests exact, no extra files or
   raw archive extraction traversal). Guest must verify manifest and
   return acceptance before real work; no original repo, Git metadata,
   host home or host mounts. No implicit dependency downloads: use trusted
   pinned toolchain image. A volatile guest streams bounded artifacts
   while alive. Owner reviews diff/result and applies it to a distinct
   registered candidate worktree; no automatic commit/push/merge.
5. Real worker *agent* needs a selected child session and explicit allowed
   toolset. Controller brokers chosen model inference outside isolation,
   never gives API keys, provider config or host environment to guest.
   Sending project text to a provider is a separate authorized data path.
   Aggregate budgets/token limits, cancellation and durable child results
   before any parallel live model calls. Guest network remains disabled;
   any later egress requires distinct reviewed policy and proof.
6. Each developer/tester/reviewer gets its own verified container and
   separate source/scratch identity; tester/reviewer receive exact candidate
   version, operate independently in parallel, report bounded evidence,
   no ability to modify sibling or parent. Every file/search/patch/process
   tool must use that same worker runtime or refuse; no generic local
   registry mixed in. Owner rechecks candidate identity and actual
   test/review evidence before any merge. Keep skills/plugin support
   explicitly gated until verified in selected isolated profile.
7. Start with one owner-approved synthetic engine test, then a disposable
   fixture repository with one deterministic developer change and
   independent test/reviewer work, no remote or model. Only after runtime,
   source, lifecycle, tool routing and recovery proof, separately approve
   one noncritical real project task with explicit model/data authority.

**Current outcome:** actual employee worker/container runtime remains
unverified. Native task planning, source staging, review workflow,
bounded text-only delegation and fixed process fixture are real partial
capabilities; they do not establish full original agent parity or
production readiness.

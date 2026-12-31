# Mac worker-engine acceptance (synthetic fixtures only)

**Status: NOT RUN. No worker execution is authorized.** The Nero task board,
typed container plan, screened source stage and synthetic engine metadata check
do not attest a real engine, a real image, or actual isolation. This document
is a specification for a later, separately approved Mac test; do not use
Nero/project source, user credentials, user workspaces, live providers, or real
production data for it.

## Why there is deliberately no Docker launcher

The reviewed plan requires a **provable 2 GiB per-worker scratch quota**, 1 GiB
memory, 2 CPUs, 64 PIDs, 128 MiB bounded noexec/nosuid/nodev tmpfs, private
namespaces, nonroot UID/GID 65532, read-only root, all capabilities dropped,
no-new-privileges, restrictive seccomp and platform confinement, no network,
host mounts, inherited environment or devices, exact local image digest,
1 MiB bounded output, and an independently enforced 300-second timeout and
owned-resource cleanup.

A named Docker local volume is not in itself a verified quota or a sandbox.
Do not assume Docker Desktop, its VM, a storage driver, a rootless engine, or
a host filesystem can enforce the scratch quota and confinement policy.
A container writable-layer size limit is not proof of a named-volume quota.
A smaller tmpfs or different storage design is a change to the reviewed plan,
not an automatic substitute. If the actual engine cannot **demonstrably**
enforce every required control, stop with NO-GO. Do not remove a control to
make a fixture pass. No trusted worker acceptance image or entrypoint has
been prepared or verified here.

This is intentionally an evidence plan, not a shell command recipe. There is
no executable Docker invocation in the synthetic harness.

## Safe, runnable validation now

The standalone Rust fixture harness has no dependencies or OS/engine access.
On an already available Rust toolchain, build it in a disposable directory,
not your active project or shared build directory. For a later authorized
synthetic-only session:

```text
rustc --edition=2021 --test scripts/mac-worker-acceptance-fixture.rs -o <disposable-directory>/nero-worker-fixture-tests
<disposable-directory>/nero-worker-fixture-tests
rustc --edition=2021 scripts/mac-worker-acceptance-fixture.rs -o <disposable-directory>/nero-worker-fixture
<disposable-directory>/nero-worker-fixture --synthetic-only
```

Replace the placeholder with a newly created disposable directory. Do not
install a toolchain, pull an image, grant permissions or start Docker for this
test. No argument can enable an engine. With no arguments, or with any extra
argument, the program refuses. The explicit synthetic option validates fixed
in-memory intent and ownership fixtures, not the actual container state. A
successful synthetic run must still report `engine_attested=false`,
`image_verified=false`, `runtime_isolation_verified=false` and
`execution_authorized=false`.

## Gate 0: authorization and safe local scope

1. The owner decides whether to permit **read-only inspection of the chosen
   local engine**, then separately whether to permit a bounded fixture launch.
   An existing Nero reviewed plan or successful synthetic test is not either
   approval. Do not touch ongoing development agents or Docker jobs.
2. Use a dedicated disposable test profile/home and a clean, explicitly
   selected engine context; never inherit Docker context/host/TLS/config/
   credential-helper/proxy environment. No remote context, TCP/SSH engine
   endpoint, registry credential, login, registry pull, build, automatic
   installation, or socket discovery across accounts. The operator must select
   and verify one existing local endpoint; the test harness must not mount
   that socket inside a container. Retain only the expected local engine
   identity and platform in evidence, not socket paths or credentials.
3. Check that the Mac and the engine VM have adequate available storage and
   memory for two 1 GiB-capped workers, volume quotas and safety headroom. The
   fixture must stop if storage/memory pressure or a required control cannot
   be proved. It must not stop other containers or clean shared images.
4. Use only synthetic source and markers embedded in the trusted acceptance
   image or provided through a separately reviewed bounded fixture channel.
   Never stage, bind-mount, transfer, or inspect the user's repository,
   worktrees, profile, home, credentials, shell history, or other host files.

## Gate 1: read-only engine/image verification (future, owner-approved)

Before a launch, collect narrowly scoped evidence using the selected engine
only. No live engine inspection has been performed in this reconstruction.

| Required evidence | Acceptance / refusal |
|---|---|
| Exact engine identity and local context | Match approved ID and explicitly local transport; reject unknown, remote, inherited or changed context. |
| Exact platform | Known Linux worker platform: `linux/arm64/v8` or `linux/amd64`, matching local cached image. No implicit emulation, fallback or architecture substitution. |
| Image | Owner-reviewed fully qualified `repository@sha256:<64-hex>` immutable reference, exact locally present digest and config digest. Never resolve/pull/build. Read-only metadata alone does not verify image contents. |
| Trusted fixture entrypoint | Independently review the fixture source and attest the locally cached executable/hash within the exact image. It performs only fixed sentinel and bounded policy checks. No image default entrypoint or command, no shell, interpreter injection, arbitrary user command or model. |
| Image config | Require numeric nonroot UID/GID 65532, no inherited image environment, default command/entrypoint or declared volume entries for this strict fixture policy. Refuse any missing/unknown item. |
| Confinement | Confirm the engine can enforce read-only root, nonroot, all capabilities dropped, no-new-privileges, restrictive seccomp and verified platform confinement, private PID/IPC/UTS, network none, no host/device/socket mounts or inherited environment. A supported flag is not proof of enforcement. |
| Resource controls | Prove CPU, memory, PID, tmpfs, output, time and **per-worker scratch-volume quota** support for the chosen backend. If quota is unverified, stop. |
| Ownership and cleanup | Confirm exact fresh container/volume identity and ownership labels, no existing resource collisions, and exact-ID cleanup capability. |

Any mismatch, absent evidence or unsupported capability = **NO-GO; no launch**.
The actual fixture image must contain no credentials, private data or network
client tasks. Its script or binary must be separately reviewed, not inferred
from image name or digest alone. Do not generate a launcher from untrusted
metadata or paste fixture metadata as executable arguments.

## Gate 2: separately approved bounded two-worker fixture

Only after Gate 1 passes and the owner explicitly approves, create a fresh
random run identity and exactly two isolated workers (**A**, **B**). Use fixed
synthetic source/sentinel values and a trusted fixture entrypoint. Use uniquely
labelled, independently created engine-owned scratch volumes; no host volume
or bind mount. Record the returned immutable container and volume identities,
ownership label, role, run identity and expected image. Do not reuse an
existing volume or existing container name. Both containers start only after
their intended settings have been validated; use the reviewed caps and
time/output bounds exactly. No project work, provider call, source export,
external send, or deployment.

| Test | Expected evidence (both workers) |
|---|---|
| Actual process confinement | From the fixed fixture report and engine's exact owned-container metadata, compare numeric UID/GID, capabilities, no-new-privileges, restrictive seccomp/platform confinement, read-only root, private namespaces and absence of host mounts, environment, devices and engine socket. |
| Root filesystem | Small synthetic write to a known read-only image path fails. Only the explicitly designated private scratch and bounded tmpfs permit appropriate fixture writes. |
| Separate scratch | A writes/reads marker A in its own volume; B writes/reads marker B. A cannot see B's marker or volume; B cannot see A's. Same filenames in distinct volumes must contain distinct marker values. Capture independent per-worker hashes, not raw unrelated files. |
| Host isolation | Use only a dedicated disposable synthetic host marker selected for this acceptance test, never a real host/user file. Check its synthetic path is absent inside each worker and no host root/home/socket path is mounted. Do not probe actual host data. |
| Network absent | Inspect actual network none configuration and fixture network interfaces/routes (loopback only, no nonlocal route). Do not contact a real external service, LAN host, cloud metadata endpoint or DNS resolver. Any network attachment or route is a failure. |
| Resource bounds | Observe actual cgroup/engine CPU, memory and PID limits and bounded tmpfs mount options; use short harmless fixture workloads and bounded checks. Demonstrate a verified scratch quota mechanism with safe synthetic writes and no host pressure, then verify the exact reviewed quota. Do not deliberately exhaust host RAM/disk or run a fork bomb. A smaller quota test alone is not evidence the 2 GiB profile is enforced. |
| Cancellation and timeout | A fixed fixture wait operation must be cancelled or reach the bounded timeout; the exact owned container stops, no helper persists, output is capped. No unbounded child or detached process is allowed. |
| Cleanup | Exact owned IDs, run/role labels and creation receipts must match before deleting anything. Verify both owned containers stopped/removed and both owned volumes removed. Check no synthetic fixture resource remains. Never broad-prune, delete unrelated resources, remove a user worktree, or reuse a failed volume. |

All test results should be recorded individually as PASS, FAIL or NOT TESTED,
with the exact tested engine/image/platform, synthetic fixture hash, caps,
independent per-worker results and owned-resource cleanup receipt. Retain
bounded sanitized evidence; never include credentials or real user file
contents.

## Gate 3: failure and cleanup

If any condition fails or evidence is ambiguous, stop the run and publish no
runtime attestation. Only cleanup exact resources created by this operation,
verified against full immutable IDs **and** owned run/role/creation records.
A label search alone is not authority to remove a resource. If identification
is uncertain, quarantine/report the disposable resource rather than guessing.
Never invoke broad Docker cleanup, prune, global reset, credential deletion,
or changes to any user's active container. The owner must explicitly approve
any later real-project worker pilot.

## Acceptance decision

- Synthetic argument/ownership tests: separate, non-authorizing evidence.
- Actual engine/image/entrypoint: NOT VERIFIED until Gate 1 passes on the
  owner's selected Mac engine.
- Runtime isolation and resource enforcement: NOT VERIFIED until every Gate 2
  test passes and cleanup is independently verified.
- Actual project worker launch: NOT AUTHORIZED by any of the above.
- Production readiness: NOT established by this specification, mock, or
  synthetic acceptance. A separate exact owner-reviewed real-project pilot
  and broader security, compatibility, provider and platform acceptance
  remain required.

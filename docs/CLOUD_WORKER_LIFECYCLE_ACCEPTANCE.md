# Cloud synthetic worker process lifecycle

**Scope:** actual concurrent processes running fixed synthetic code on the
Linux cloud computer. This is a process-supervision acceptance fixture, not a
container engine, sandbox, model executor, real employee bot or production
launch path. It does not modify the project task board, staged project source,
native chat, UI, user configuration or any existing worker environment.

The separately compiled executable exposes one public invocation:
`--synthetic-only`. It starts two copies of that same executable by its
resolved binary path, with compile-time worker roles/modes, no shell, an
empty environment, piped standard streams and distinct exclusively created
0700 directories under the canonical temporary root. Internal child mode
verifies its immediate supervisor's executable identity and generated
workspace. It accepts only the fixed release message. No arbitrary command,
user-supplied path, real project source, provider, credential or external
network request is involved.

## Reproduce on Linux

Compile in a fresh disposable directory, outside the production target:

```sh
rustc --edition=2021 -D warnings scripts/cloud-worker-lifecycle-fixture.rs -o <disposable-directory>/nero-worker-lifecycle-fixture
<disposable-directory>/nero-worker-lifecycle-fixture --synthetic-only
```

Expected actual process evidence:

| Scenario | Pass condition |
| --- | --- |
| Success | Both independent child handles are simultaneously alive and waiting at their readiness barrier before either release. Both exit successfully; the same fixed filename in separate owner-private directories holds the exact respective role marker. |
| Cancel | Both held, live children receive an explicit exact-handle kill request, are waited/reaped and leave no worker process or owned marker. |
| Timeout | Both remain alive and held through the fixed 150 ms deadline; both receive exact-handle kill requests, are waited/reaped. |
| Stdout excess | One fixed child emits only bounded synthetic excess beyond the 4 KiB captured stdout cap, then waits. The supervisor detects excess, explicitly kills that child, reaps both and never retains more than the cap per stream. |
| Stderr excess | Same independent check on the stderr cap. |
| Cleanup guard | An unexpected, explicitly authored synthetic canary in the owned fixture directory causes cleanup to refuse before removing either worker directory; the canary is then independently removed by its creation identity and exact known-only cleanup succeeds. |
| Invalid invocation | Missing/unknown/extra arguments and direct child mode outside the validated fixed supervisor context are refused. |

Startup and ordinary execution each have a fixed 5-second deadline. Capture
threads retain at most 4 KiB on stdout and 4 KiB on stderr per worker, then
signal excess and drain the fixed finite pipe output while the supervisor
stops the worker. On ordinary errors the owned child guard terminates and
waits for its process; it cannot start a user-supplied command or unrelated
child. Cleanup is nonrecursive and checks private directory identities,
known entry names and exact synthetic marker content with bounded nofollow
reads. Unexpected or changed artifacts are preserved rather than swept.

The final line MUST remain
`runtime_isolation_verified=false; actual_employee_worker_execution=false; execution_authorized=false`.

## Scope boundary and next gate

Separate current working directories are not isolation: both fixed children
are ordinary processes under the same cloud account. This fixture proves
neither hostile same-UID race resistance, container confinement, resource
quota enforcement, process-tree isolation for arbitrary commands, nor actual
test/review execution against a project. Abrupt host or supervisor loss,
kernel-uninterruptible processes and ambiguous partial scratch cannot be
guaranteed clean; no broad cleanup or recovery sweep is provided.

The required local engine/socket, image and resource quota controls are not
available on the cloud computer used for this acceptance. No attempt was made
to install an engine or access another machine. Real isolated workers remain
blocked until actual, independently observed engine/image/entrypoint,
non-root and dropped-capability confinement, restrictive security profile,
read-only root, private namespaces, network-none, no host mounts/environment/
devices/socket, CPU/memory/PID/tmpfs/scratch quota, output/time and exact-owned
cleanup are all verified. The separate
[Mac worker engine acceptance](MAC_WORKER_ENGINE_ACCEPTANCE.md) describes
those gates. There is no fallback to shared host execution and this fixture
does not create an execution grant.

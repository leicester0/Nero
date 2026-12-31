//! Standalone, std-only synthetic intent/ownership fixture for the future Mac
//! worker acceptance specification. NEVER invokes Docker or any process,
//! opens a socket, reads a file/config/store, creates resources, or network.
//! No actual runtime proof; the only allowed CLI argument is --synthetic-only.

const RUN: &str = "fixture-run-00000001";
const IMAGE: &str = "registry.example.invalid/nero/fixture@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ENTRYPOINT: &str = "/nero-fixture/worker-acceptance";
const PLATFORM: &str = "linux/arm64/v8";
const CPU_MILLIS: u32 = 2000;
const MEMORY_BYTES: u64 = 1024 * 1024 * 1024;
const PIDS: u32 = 64;
const TMPFS_BYTES: u64 = 128 * 1024 * 1024;
const SCRATCH_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const OUTPUT_BYTES: u64 = 1024 * 1024;
const TIMEOUT_SECONDS: u32 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    A,
    B,
}
impl Role {
    fn label(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Container,
    Volume,
}

/// Pure hypothetical intent. These are NOT Docker arguments and cannot be
/// passed to any engine. No string from the CLI enters this struct.
#[derive(Clone, Debug)]
struct Intent {
    role: Role,
    run: &'static str,
    engine_id: &'static str,
    context_id: &'static str,
    transport: &'static str,
    platform: &'static str,
    image: &'static str,
    declared_cached: bool,
    local_only: bool,
    remote_context: bool,
    inherited_context_env: bool,
    pull: &'static str,
    source: &'static str,
    entrypoint: &'static str,
    fixture_args: Vec<&'static str>,
    default_command: bool,
    image_env_entries: u32,
    image_volume_entries: u32,
    uid: u32,
    gid: u32,
    read_only_root: bool,
    privileged: bool,
    capabilities_dropped: bool,
    no_new_privileges: bool,
    restrictive_profile_required: bool,
    network: &'static str,
    pid: &'static str,
    ipc: &'static str,
    uts: &'static str,
    mounts: Vec<&'static str>,
    environment: Vec<&'static str>,
    devices: Vec<&'static str>,
    scratch_name: String,
    scratch_exists: bool,
    declared_scratch_quota_enforced: bool,
    cpu_millis: u32,
    memory_bytes: u64,
    pids: u32,
    tmpfs_bytes: u64,
    tmpfs_options: &'static str,
    scratch_bytes: u64,
    output_bytes: u64,
    timeout_seconds: u32,
    owned_cleanup_only: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Invocation,
    LocalContext,
    Image,
    Fixture,
    Confinement,
    Scratch,
    Resource,
    Cleanup,
}

fn allowed_invocation(args: &[String]) -> Result<(), Refusal> {
    if args.len() == 1 && args[0] == "--synthetic-only" {
        Ok(())
    } else {
        Err(Refusal::Invocation)
    }
}
fn expected_scratch(role: Role) -> String {
    format!("nero-fixture-{RUN}-{}-scratch", role.label())
}
fn synthetic_intent(role: Role) -> Intent {
    Intent {
        role,
        run: RUN,
        engine_id: "fixture-local-engine",
        context_id: "fixture-local-context",
        transport: "local_desktop_vm",
        platform: PLATFORM,
        image: IMAGE,
        declared_cached: true,
        local_only: true,
        remote_context: false,
        inherited_context_env: false,
        pull: "never",
        source: "embedded-synthetic-sentinel-only",
        entrypoint: ENTRYPOINT,
        fixture_args: vec!["sentinel-only", role.label()],
        default_command: false,
        image_env_entries: 0,
        image_volume_entries: 0,
        uid: 65532,
        gid: 65532,
        read_only_root: true,
        privileged: false,
        capabilities_dropped: true,
        no_new_privileges: true,
        restrictive_profile_required: true,
        network: "none",
        pid: "private",
        ipc: "private",
        uts: "private",
        mounts: vec![],
        environment: vec![],
        devices: vec![],
        scratch_name: expected_scratch(role),
        scratch_exists: false,
        declared_scratch_quota_enforced: true,
        cpu_millis: CPU_MILLIS,
        memory_bytes: MEMORY_BYTES,
        pids: PIDS,
        tmpfs_bytes: TMPFS_BYTES,
        tmpfs_options: "nosuid,nodev,noexec,mode=0700",
        scratch_bytes: SCRATCH_BYTES,
        output_bytes: OUTPUT_BYTES,
        timeout_seconds: TIMEOUT_SECONDS,
        owned_cleanup_only: true,
    }
}
fn validate_intent(i: &Intent) -> Result<(), Refusal> {
    if i.engine_id != "fixture-local-engine"
        || i.context_id != "fixture-local-context"
        || i.transport != "local_desktop_vm"
        || i.platform != PLATFORM
        || !i.local_only
        || i.remote_context
        || i.inherited_context_env
    {
        return Err(Refusal::LocalContext);
    }
    if i.image != IMAGE
        || !i.declared_cached
        || i.pull != "never"
        || i.image_env_entries != 0
        || i.image_volume_entries != 0
        || i.default_command
    {
        return Err(Refusal::Image);
    }
    if i.run != RUN
        || i.source != "embedded-synthetic-sentinel-only"
        || i.entrypoint != ENTRYPOINT
        || i.fixture_args != ["sentinel-only", i.role.label()]
    {
        return Err(Refusal::Fixture);
    }
    if i.uid != 65532
        || i.gid != 65532
        || !i.read_only_root
        || i.privileged
        || !i.capabilities_dropped
        || !i.no_new_privileges
        || !i.restrictive_profile_required
        || i.network != "none"
        || i.pid != "private"
        || i.ipc != "private"
        || i.uts != "private"
        || !i.mounts.is_empty()
        || !i.environment.is_empty()
        || !i.devices.is_empty()
    {
        return Err(Refusal::Confinement);
    }
    if i.scratch_name != expected_scratch(i.role)
        || i.scratch_exists
        || !i.declared_scratch_quota_enforced
    {
        return Err(Refusal::Scratch);
    }
    if i.cpu_millis != CPU_MILLIS
        || i.memory_bytes != MEMORY_BYTES
        || i.pids != PIDS
        || i.tmpfs_bytes != TMPFS_BYTES
        || i.tmpfs_options != "nosuid,nodev,noexec,mode=0700"
        || i.scratch_bytes != SCRATCH_BYTES
        || i.output_bytes != OUTPUT_BYTES
        || i.timeout_seconds != TIMEOUT_SECONDS
    {
        return Err(Refusal::Resource);
    }
    if !i.owned_cleanup_only {
        return Err(Refusal::Cleanup);
    }
    Ok(())
}
fn validate_pair(a: &Intent, b: &Intent) -> Result<(), Refusal> {
    validate_intent(a)?;
    validate_intent(b)?;
    if a.role == b.role || a.scratch_name == b.scratch_name {
        return Err(Refusal::Scratch);
    }
    Ok(())
}

/// Synthetic returned identity + creation labels. Real acceptance must compare
/// actual immutable engine IDs and full creation receipts. Labels alone are
/// not cleanup authorization. This function cannot delete anything.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnedResource {
    engine_id: &'static str,
    run: &'static str,
    role: Role,
    kind: Kind,
    immutable_id: &'static str,
    creation_receipt: &'static str,
}
fn cleanup_candidate_matches(expected: &OwnedResource, observed: &OwnedResource) -> bool {
    expected == observed
        && expected.engine_id == "fixture-local-engine"
        && expected.run == RUN
        && !expected.immutable_id.is_empty()
        && !expected.creation_receipt.is_empty()
}
fn synthetic_resources(role: Role) -> [OwnedResource; 2] {
    let (container, volume, container_receipt, volume_receipt) = match role {
        Role::A => (
            "fixture-a-container-id",
            "fixture-a-volume-id",
            "fixture-a-container-receipt",
            "fixture-a-volume-receipt",
        ),
        Role::B => (
            "fixture-b-container-id",
            "fixture-b-volume-id",
            "fixture-b-container-receipt",
            "fixture-b-volume-receipt",
        ),
    };
    [
        OwnedResource {
            engine_id: "fixture-local-engine",
            run: RUN,
            role,
            kind: Kind::Container,
            immutable_id: container,
            creation_receipt: container_receipt,
        },
        OwnedResource {
            engine_id: "fixture-local-engine",
            run: RUN,
            role,
            kind: Kind::Volume,
            immutable_id: volume,
            creation_receipt: volume_receipt,
        },
    ]
}

fn synthetic_only() -> Result<(), Refusal> {
    let a = synthetic_intent(Role::A);
    let b = synthetic_intent(Role::B);
    validate_pair(&a, &b)?;
    let [a_container, a_volume] = synthetic_resources(Role::A);
    let [b_container, b_volume] = synthetic_resources(Role::B);
    for expected in [&a_container, &a_volume, &b_container, &b_volume] {
        if !cleanup_candidate_matches(expected, expected) {
            return Err(Refusal::Cleanup);
        }
        for unrelated in [&a_container, &a_volume, &b_container, &b_volume] {
            if expected != unrelated && cleanup_candidate_matches(expected, unrelated) {
                return Err(Refusal::Cleanup);
            }
        }
    }
    // Crucial: synthetic accepted declarations cannot attest a real engine.
    // Explicit missing quota capability always refuses even synthetic intent.
    let mut missing_quota = a;
    missing_quota.declared_scratch_quota_enforced = false;
    if validate_intent(&missing_quota) != Err(Refusal::Scratch) {
        return Err(Refusal::Scratch);
    }
    Ok(())
}
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if allowed_invocation(&args).is_err() {
        eprintln!(
            "Refused: only --synthetic-only is supported. This program cannot launch an engine."
        );
        std::process::exit(2);
    }
    if synthetic_only().is_err() {
        eprintln!("Synthetic fixture validation failed; no execution authorized.");
        std::process::exit(1);
    }
    // Static report only; no IDs, paths, command or engine metadata emitted.
    println!("synthetic_intent_and_ownership_checks=passed");
    println!("actual_sentinel_isolation=not_tested");
    println!("actual_scratch_quota=not_verified");
    println!("engine_attested=false");
    println!("image_verified=false");
    println!("runtime_isolation_verified=false");
    println!("execution_authorized=false");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_and_any_extra_or_runtime_flag_refused() {
        assert_eq!(allowed_invocation(&[]), Err(Refusal::Invocation));
        assert!(allowed_invocation(&["--synthetic-only".into()]).is_ok());
        for arg in [
            "--yes",
            "--run",
            "--engine",
            "--context",
            "--mount",
            "--image",
            "--entrypoint",
            "--command",
            "--network",
        ] {
            assert_eq!(allowed_invocation(&[arg.into()]), Err(Refusal::Invocation));
            assert_eq!(
                allowed_invocation(&["--synthetic-only".into(), arg.into()]),
                Err(Refusal::Invocation)
            );
        }
    }
    #[test]
    fn remote_platform_digest_default_and_arbitrary_fixture_refused() {
        let base = synthetic_intent(Role::A);
        let mut wrong = base.clone();
        wrong.remote_context = true;
        assert_eq!(validate_intent(&wrong), Err(Refusal::LocalContext));
        let mut wrong = base.clone();
        wrong.inherited_context_env = true;
        assert_eq!(validate_intent(&wrong), Err(Refusal::LocalContext));
        let mut wrong = base.clone();
        wrong.context_id = "foreign";
        assert_eq!(validate_intent(&wrong), Err(Refusal::LocalContext));
        let mut wrong = base.clone();
        wrong.platform = "linux/amd64";
        assert_eq!(validate_intent(&wrong), Err(Refusal::LocalContext));
        let mut wrong = base.clone();
        wrong.image = "fixture:latest";
        assert_eq!(validate_intent(&wrong), Err(Refusal::Image));
        let mut wrong = base.clone();
        wrong.declared_cached = false;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Image));
        let mut wrong = base.clone();
        wrong.pull = "always";
        assert_eq!(validate_intent(&wrong), Err(Refusal::Image));
        let mut wrong = base.clone();
        wrong.default_command = true;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Image));
        let mut wrong = base.clone();
        wrong.image_env_entries = 1;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Image));
        let mut wrong = base.clone();
        wrong.entrypoint = "unreviewed-fixture";
        assert_eq!(validate_intent(&wrong), Err(Refusal::Fixture));
        let mut wrong = base.clone();
        wrong.fixture_args.push("unexpected");
        assert_eq!(validate_intent(&wrong), Err(Refusal::Fixture));
        let mut wrong = base.clone();
        wrong.source = "unreviewed-source";
        assert_eq!(validate_intent(&wrong), Err(Refusal::Fixture));
    }
    #[test]
    fn every_dangerous_confinement_override_and_resource_drift_refused() {
        let base = synthetic_intent(Role::A);
        let mut wrong = base.clone();
        wrong.uid = 0;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.privileged = true;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.read_only_root = false;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.capabilities_dropped = false;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.no_new_privileges = false;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.restrictive_profile_required = false;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.network = "host";
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.pid = "host";
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.ipc = "host";
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.uts = "host";
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.mounts.push("forbidden-host-mount");
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.environment.push("forbidden-host-env");
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.devices.push("forbidden-device");
        assert_eq!(validate_intent(&wrong), Err(Refusal::Confinement));
        let mut wrong = base.clone();
        wrong.cpu_millis += 1;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Resource));
        let mut wrong = base.clone();
        wrong.memory_bytes = 0;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Resource));
        let mut wrong = base.clone();
        wrong.pids = 0;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Resource));
        let mut wrong = base.clone();
        wrong.tmpfs_options = "exec";
        assert_eq!(validate_intent(&wrong), Err(Refusal::Resource));
        let mut wrong = base.clone();
        wrong.scratch_bytes = 0;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Resource));
        let mut wrong = base.clone();
        wrong.timeout_seconds = 0;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Resource));
        let mut wrong = base;
        wrong.output_bytes = 0;
        assert_eq!(validate_intent(&wrong), Err(Refusal::Resource));
    }
    #[test]
    fn no_shared_or_existing_scratch_and_no_unverified_quota() {
        let a = synthetic_intent(Role::A);
        let b = synthetic_intent(Role::B);
        assert!(validate_pair(&a, &b).is_ok());
        assert_eq!(validate_pair(&a, &a), Err(Refusal::Scratch));
        let mut b = b;
        b.scratch_name = a.scratch_name.clone();
        assert_eq!(validate_pair(&a, &b), Err(Refusal::Scratch));
        let mut b = synthetic_intent(Role::B);
        b.scratch_exists = true;
        assert_eq!(validate_pair(&a, &b), Err(Refusal::Scratch));
        b.scratch_exists = false;
        b.declared_scratch_quota_enforced = false;
        assert_eq!(validate_pair(&a, &b), Err(Refusal::Scratch));
    }
    #[test]
    fn cleanup_requires_exact_owned_id_role_kind_run_engine_and_receipt() {
        let [a, av] = synthetic_resources(Role::A);
        let [b, bv] = synthetic_resources(Role::B);
        assert!(cleanup_candidate_matches(&a, &a));
        for unrelated in [&av, &b, &bv] {
            assert!(!cleanup_candidate_matches(&a, unrelated));
        }
        let mut wrong = a.clone();
        wrong.immutable_id = "other";
        assert!(!cleanup_candidate_matches(&a, &wrong));
        let mut wrong = a.clone();
        wrong.run = "foreign";
        assert!(!cleanup_candidate_matches(&a, &wrong));
        let mut wrong = a.clone();
        wrong.engine_id = "foreign";
        assert!(!cleanup_candidate_matches(&a, &wrong));
        let mut wrong = a.clone();
        wrong.creation_receipt = "foreign";
        assert!(!cleanup_candidate_matches(&a, &wrong));
        let mut empty = a.clone();
        empty.creation_receipt = "";
        assert!(!cleanup_candidate_matches(&empty, &empty));
        assert!(synthetic_only().is_ok());
    }
}

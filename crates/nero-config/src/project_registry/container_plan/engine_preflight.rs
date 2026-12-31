//! Pure metadata-consistency checklist for a typed source-stage receipt.
//! Accepts ONLY normalized synthetic fixture bytes, not raw Docker output or
//! paths. There is no socket, Docker CLI, environment lookup, process, remote
//! request, credential access, or live image/engine attestation in this module.
//! Declarations are untrusted evidence; they cannot prove runtime isolation.
use super::{ContainerExecutionPlan, RuntimeRequirements, SourceStageReceipt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_FIXTURE_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KnownEnginePlatform {
    #[serde(rename = "linux/amd64")]
    LinuxAmd64,
    #[serde(rename = "linux/arm64/v8")]
    LinuxArm64V8,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalEngineTransport {
    LocalUnix,
    LocalDesktopVm,
}

/// Explicit expectation supplied by the owner/test harness, not an observed
/// socket or an authenticated engine. No endpoint path or remote context.
#[derive(Debug, Clone)]
pub struct EngineSelection {
    engine_id: String,
    context_id: String,
    platform: KnownEnginePlatform,
    transport: LocalEngineTransport,
}
impl EngineSelection {
    pub fn new(
        engine_id: &str,
        context_id: &str,
        platform: KnownEnginePlatform,
        transport: LocalEngineTransport,
    ) -> Result<Self, EnginePreflightError> {
        fn identity(value: &str) -> bool {
            (4..=128).contains(&value.len())
                && value.as_bytes()[0].is_ascii_alphanumeric()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                && !value.contains("..")
        }
        if !identity(engine_id) || !identity(context_id) {
            return Err(EnginePreflightError::InvalidSelection);
        }
        Ok(Self {
            engine_id: engine_id.into(),
            context_id: context_id.into(),
            platform,
            transport,
        })
    }
}

/// Only created while publishing a successfully reviewed/staged source
/// receipt. Not serializable, never reconstructed from receipt marker JSON.
pub(super) struct PreflightSubject {
    plan_id: String,
    project_id: String,
    task_id: String,
    task_revision: u64,
    commit: String,
    manifest_sha256: String,
    image: String,
    requirements: RuntimeRequirements,
}
impl std::fmt::Debug for PreflightSubject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreflightSubject(<private typed source-plan binding>)")
    }
}
impl PreflightSubject {
    pub(super) fn from_plan(plan: &ContainerExecutionPlan) -> Self {
        Self {
            plan_id: plan.plan_id.clone(),
            project_id: plan.project_id.clone(),
            task_id: plan.task_id.clone(),
            task_revision: plan.task_revision,
            commit: plan.commit.clone(),
            manifest_sha256: plan.export_manifest.manifest_sha256.clone(),
            image: plan.image.clone(),
            requirements: plan.requirements.clone(),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnginePreflightError {
    InvalidSelection,
    InvalidFixture,
    SubjectMismatch,
    EngineMismatch,
    ImageMismatch,
    CapabilityUnavailable,
    PolicyMismatch,
}
impl std::fmt::Display for EnginePreflightError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidSelection => "Invalid local engine selection",
            Self::InvalidFixture => "Missing, unknown, oversized or invalid synthetic metadata",
            Self::SubjectMismatch => "Synthetic subject does not match the reviewed staged plan",
            Self::EngineMismatch => {
                "Synthetic engine context or platform does not match the explicit local expectation"
            }
            Self::ImageMismatch => {
                "Synthetic image is not the exact pinned local image/platform policy"
            }
            Self::CapabilityUnavailable => {
                "Required declared confinement or resource capability absent"
            }
            Self::PolicyMismatch => {
                "Synthetic intended policy does not match the exact reviewed plan"
            }
        })
    }
}
impl std::error::Error for EnginePreflightError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    schema_version: u32,
    kind: String,
    subject: Subject,
    engine: EngineMetadata,
    image: ImageMetadata,
    intended_policy: IntendedPolicy,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Subject {
    plan_id: String,
    project_id: String,
    task_id: String,
    task_revision: u64,
    commit: String,
    manifest_sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EngineMetadata {
    engine_id: String,
    context_id: String,
    platform: KnownEnginePlatform,
    transport: LocalEngineTransport,
    context_is_local: bool,
    remote_context: bool,
    endpoint_from_environment: bool,
    inherited_environment_entries: u32,
    capabilities: Capabilities,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capabilities {
    nonroot_uid_gid: bool,
    restrictive_seccomp_and_platform_confinement: bool,
    read_only_root: bool,
    drop_all_caps: bool,
    no_new_privileges: bool,
    private_pid_ipc_uts: bool,
    network_none: bool,
    no_host_mounts: bool,
    no_host_env: bool,
    no_devices: bool,
    local_digest_no_pull: bool,
    explicit_entrypoint_override: bool,
    cpu_limit: bool,
    memory_limit: bool,
    pid_limit: bool,
    bounded_tmpfs: bool,
    enforced_scratch_quota: bool,
    output_limit: bool,
    timeout_cancel_cleanup_owned_only: bool,
}
impl Capabilities {
    fn all_declared(&self) -> bool {
        self.nonroot_uid_gid
            && self.restrictive_seccomp_and_platform_confinement
            && self.read_only_root
            && self.drop_all_caps
            && self.no_new_privileges
            && self.private_pid_ipc_uts
            && self.network_none
            && self.no_host_mounts
            && self.no_host_env
            && self.no_devices
            && self.local_digest_no_pull
            && self.explicit_entrypoint_override
            && self.cpu_limit
            && self.memory_limit
            && self.pid_limit
            && self.bounded_tmpfs
            && self.enforced_scratch_quota
            && self.output_limit
            && self.timeout_cancel_cleanup_owned_only
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageMetadata {
    reference: String,
    manifest_digest: String,
    config_digest: String,
    platform: KnownEnginePlatform,
    present_locally: bool,
    default_uid: u32,
    default_gid: u32,
    default_entrypoint_present: bool,
    default_command_present: bool,
    declared_volume_entries: u32,
    inherited_environment_entries: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IntendedPolicy {
    image_pull_policy: String,
    network: String,
    pid_namespace: String,
    ipc_namespace: String,
    uts_namespace: String,
    uid: u32,
    gid: u32,
    read_only_root: bool,
    privileged: bool,
    drop_all_capabilities: bool,
    no_new_privileges: bool,
    host_bind_mounts: Vec<()>,
    host_environment: Vec<()>,
    device_passthrough: Vec<()>,
    restrictive_security_profile_required: bool,
    allow_image_default_entrypoint: bool,
    allow_image_default_command: bool,
    entrypoint_unresolved_requires_attestation: bool,
    scratch_identity: String,
    scratch_exists: bool,
    container_exists: bool,
    cpu_millis: u32,
    memory_bytes: u64,
    pids_limit: u32,
    tmpfs_bytes: u64,
    tmpfs_options: String,
    scratch_bytes_limit: u64,
    output_bytes_limit: u64,
    timeout_seconds: u32,
    cleanup_owned_only: bool,
    refuse_unenforced_controls: bool,
}
impl IntendedPolicy {
    fn exact(&self, r: &RuntimeRequirements) -> bool {
        self.image_pull_policy == "never"
            && self.network == "none"
            && self.pid_namespace == "private"
            && self.ipc_namespace == "private"
            && self.uts_namespace == "private"
            && self.read_only_root
            && !self.privileged
            && self.drop_all_capabilities
            && self.no_new_privileges
            && self.image_pull_policy == r.image_pull_policy
            && self.network == r.network
            && self.pid_namespace == r.pid_namespace
            && self.ipc_namespace == r.ipc_namespace
            && self.uts_namespace == r.uts_namespace
            && self.uid == r.uid
            && self.gid == r.gid
            && self.uid != 0
            && self.gid != 0
            && self.read_only_root == r.read_only_root
            && self.privileged == r.privileged
            && self.drop_all_capabilities == r.drop_all_capabilities
            && self.no_new_privileges == r.no_new_privileges
            && self.host_bind_mounts.is_empty()
            && self.host_environment.is_empty()
            && self.device_passthrough.is_empty()
            && self.restrictive_security_profile_required
            && !self.allow_image_default_entrypoint
            && !self.allow_image_default_command
            && self.entrypoint_unresolved_requires_attestation
            && self.scratch_identity == r.scratch_identity
            && !self.scratch_exists
            && !self.container_exists
            && self.cpu_millis == r.cpu_millis
            && self.memory_bytes == r.memory_bytes
            && self.pids_limit == r.pids_limit
            && self.tmpfs_bytes == r.tmpfs_bytes
            && self.tmpfs_options == r.tmpfs_options
            && self.scratch_bytes_limit == r.scratch_bytes_limit
            && self.output_bytes_limit == r.output_bytes_limit
            && self.timeout_seconds == r.timeout_seconds
            && self.cleanup_owned_only
            && self.refuse_unenforced_controls
    }
}

/// This is an untrusted fixture consistency report only. No readiness grant,
/// no verified image, current source, engine, or actual runtime isolation.
#[derive(Debug, Serialize)]
pub struct EnginePreflightEvidence {
    status: &'static str,
    fixture_sha256: String,
    plan_id: String,
    project_id: String,
    task_id: String,
    task_revision: u64,
    commit: String,
    manifest_sha256: String,
    expected_engine_id: String,
    expected_context_id: String,
    expected_platform: KnownEnginePlatform,
    expected_transport: LocalEngineTransport,
    pinned_image: String,
    declared_image_config_digest: String,
    synthetic_metadata_consistent: bool,
    staged_source_revalidated: bool,
    engine_attested: bool,
    image_verified: bool,
    runtime_isolation_verified: bool,
    execution_authorized: bool,
    live_acceptance_required: [&'static str; 8],
}
fn valid_digest(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
fn evaluate(
    subject: &PreflightSubject,
    selection: &EngineSelection,
    bytes: &[u8],
) -> Result<EnginePreflightEvidence, EnginePreflightError> {
    if bytes.is_empty() || bytes.len() > MAX_FIXTURE_BYTES {
        return Err(EnginePreflightError::InvalidFixture);
    }
    // Do not expose serde errors: they may include untrusted values.
    let f: Fixture =
        serde_json::from_slice(bytes).map_err(|_| EnginePreflightError::InvalidFixture)?;
    if f.schema_version != 1 || f.kind != "synthetic_fixture" {
        return Err(EnginePreflightError::InvalidFixture);
    }
    if f.subject.plan_id != subject.plan_id
        || f.subject.project_id != subject.project_id
        || f.subject.task_id != subject.task_id
        || f.subject.task_revision != subject.task_revision
        || f.subject.commit != subject.commit
        || f.subject.manifest_sha256 != subject.manifest_sha256
    {
        return Err(EnginePreflightError::SubjectMismatch);
    }
    if f.engine.engine_id != selection.engine_id
        || f.engine.context_id != selection.context_id
        || f.engine.platform != selection.platform
        || f.engine.transport != selection.transport
        || !f.engine.context_is_local
        || f.engine.remote_context
        || f.engine.endpoint_from_environment
        || f.engine.inherited_environment_entries != 0
    {
        return Err(EnginePreflightError::EngineMismatch);
    }
    let digest = subject
        .image
        .split_once('@')
        .map(|(_, d)| d)
        .ok_or(EnginePreflightError::ImageMismatch)?;
    if f.image.reference != subject.image
        || f.image.manifest_digest != digest
        || !valid_digest(&f.image.manifest_digest)
        || !valid_digest(&f.image.config_digest)
        || f.image.platform != selection.platform
        || !f.image.present_locally
        || f.image.default_uid != subject.requirements.uid
        || f.image.default_gid != subject.requirements.gid
        || f.image.default_uid == 0
        || f.image.default_gid == 0
        || f.image.default_entrypoint_present
        || f.image.default_command_present
        || f.image.declared_volume_entries != 0
        || f.image.inherited_environment_entries != 0
    {
        return Err(EnginePreflightError::ImageMismatch);
    }
    if !f.engine.capabilities.all_declared() {
        return Err(EnginePreflightError::CapabilityUnavailable);
    }
    if !f.intended_policy.exact(&subject.requirements) {
        return Err(EnginePreflightError::PolicyMismatch);
    }
    Ok(EnginePreflightEvidence {
        status: "synthetic_metadata_consistent_live_acceptance_pending",
        fixture_sha256: format!("{:x}", Sha256::digest(bytes)),
        plan_id: subject.plan_id.clone(), project_id: subject.project_id.clone(), task_id: subject.task_id.clone(),
        task_revision: subject.task_revision, commit: subject.commit.clone(), manifest_sha256: subject.manifest_sha256.clone(),
        expected_engine_id: selection.engine_id.clone(), expected_context_id: selection.context_id.clone(),
        expected_platform: selection.platform, expected_transport: selection.transport, pinned_image: subject.image.clone(),
        declared_image_config_digest: f.image.config_digest,
        synthetic_metadata_consistent: true, staged_source_revalidated: false, engine_attested: false,
        image_verified: false, runtime_isolation_verified: false, execution_authorized: false,
        live_acceptance_required: [
            "Revalidate selected profile, task revision, staged source receipt and exact manifest",
            "Independently verify local engine identity, local context and exact platform without remote or environment overrides",
            "Independently inspect the locally present pinned image digest, config, image contents and platform; never pull implicitly",
            "Verify a separately reviewed trusted worker entrypoint; never use image default command or entrypoint",
            "Demonstrate actual nonroot identity, read-only root, restrictive confinement, namespaces and no host mounts/env/devices/network",
            "Demonstrate enforced CPU, memory, pids, tmpfs, scratch quota, output and timeout/cancellation limits",
            "Demonstrate unique fresh owned container and volume lifecycle and cleanup without host-path deletion",
            "Obtain separate exact owner execution authorization; a fixture or readiness checklist is not a grant",
        ],
    })
}

impl SourceStageReceipt {
    /// Consistency check for synthetic fixture data only. Receipt binding is
    /// typed and historical, not a current filesystem guarantee. Never reads
    /// the source, Docker, image store, engine socket, or any environment.
    pub fn check_synthetic_engine_metadata(
        &self,
        selection: &EngineSelection,
        fixture: &[u8],
    ) -> Result<EnginePreflightEvidence, EnginePreflightError> {
        evaluate(self.preflight_subject(), selection, fixture)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn subject() -> PreflightSubject {
        let plan_id = "00000000-0000-4000-8000-000000000001";
        PreflightSubject {
            plan_id: plan_id.into(),
            project_id: "fixture-project".into(),
            task_id: "fixture-task".into(),
            task_revision: 2,
            commit: "a".repeat(40),
            manifest_sha256: "b".repeat(64),
            image: format!(
                "registry.example.invalid/nero/worker@sha256:{}",
                "c".repeat(64)
            ),
            requirements: RuntimeRequirements::new(plan_id),
        }
    }
    fn selection() -> EngineSelection {
        EngineSelection::new(
            "fixture-engine",
            "fixture-context",
            KnownEnginePlatform::LinuxArm64V8,
            LocalEngineTransport::LocalDesktopVm,
        )
        .unwrap()
    }
    fn fixture(s: &PreflightSubject) -> Value {
        let r = &s.requirements;
        let capabilities = json!({
            "nonroot_uid_gid":true,"restrictive_seccomp_and_platform_confinement":true,
            "read_only_root":true,"drop_all_caps":true,"no_new_privileges":true,
            "private_pid_ipc_uts":true,"network_none":true,"no_host_mounts":true,"no_host_env":true,
            "no_devices":true,"local_digest_no_pull":true,"explicit_entrypoint_override":true,
            "cpu_limit":true,"memory_limit":true,"pid_limit":true,"bounded_tmpfs":true,
            "enforced_scratch_quota":true,"output_limit":true,"timeout_cancel_cleanup_owned_only":true
        });
        let policy = json!({"image_pull_policy":r.image_pull_policy,"network":r.network,
                "pid_namespace":r.pid_namespace,"ipc_namespace":r.ipc_namespace,"uts_namespace":r.uts_namespace,
                "uid":r.uid,"gid":r.gid,"read_only_root":r.read_only_root,"privileged":r.privileged,
                "drop_all_capabilities":r.drop_all_capabilities,"no_new_privileges":r.no_new_privileges,
                "host_bind_mounts":[],"host_environment":[],"device_passthrough":[],
                "restrictive_security_profile_required":true,"allow_image_default_entrypoint":false,
                "allow_image_default_command":false,"entrypoint_unresolved_requires_attestation":true,
                "scratch_identity":r.scratch_identity,"scratch_exists":false,"container_exists":false,
                "cpu_millis":r.cpu_millis,"memory_bytes":r.memory_bytes,"pids_limit":r.pids_limit,
                "tmpfs_bytes":r.tmpfs_bytes,"tmpfs_options":r.tmpfs_options,"scratch_bytes_limit":r.scratch_bytes_limit,
                "output_bytes_limit":r.output_bytes_limit,"timeout_seconds":r.timeout_seconds,
                "cleanup_owned_only":true,"refuse_unenforced_controls":true});
        json!({
            "schema_version":1,"kind":"synthetic_fixture",
            "subject":{"plan_id":s.plan_id,"project_id":s.project_id,"task_id":s.task_id,
                "task_revision":s.task_revision,"commit":s.commit,"manifest_sha256":s.manifest_sha256},
            "engine":{"engine_id":"fixture-engine","context_id":"fixture-context",
                "platform":"linux/arm64/v8","transport":"local_desktop_vm","context_is_local":true,
                "remote_context":false,"endpoint_from_environment":false,"inherited_environment_entries":0,
                "capabilities":capabilities},
            "image":{"reference":s.image,"manifest_digest":s.image.split_once('@').unwrap().1,
                "config_digest":format!("sha256:{}", "d".repeat(64)), "platform":"linux/arm64/v8",
                "present_locally":true,"default_uid":r.uid,"default_gid":r.gid,
                "default_entrypoint_present":false,"default_command_present":false,
                "declared_volume_entries":0,"inherited_environment_entries":0},
            "intended_policy":policy
        })
    }
    fn verify(
        s: &PreflightSubject,
        f: &Value,
    ) -> Result<EnginePreflightEvidence, EnginePreflightError> {
        evaluate(s, &selection(), &serde_json::to_vec(f).unwrap())
    }
    #[test]
    fn consistent_synthetic_fixture_is_never_live_attestation_or_grant() {
        let s = subject();
        let f = fixture(&s);
        let bytes = serde_json::to_vec(&f).unwrap();
        let v = serde_json::to_value(evaluate(&s, &selection(), &bytes).unwrap()).unwrap();
        assert_eq!(
            v["status"],
            "synthetic_metadata_consistent_live_acceptance_pending"
        );
        assert_eq!(v["fixture_sha256"], format!("{:x}", Sha256::digest(&bytes)));
        assert_eq!(v["synthetic_metadata_consistent"], true);
        for flag in [
            "staged_source_revalidated",
            "engine_attested",
            "image_verified",
            "runtime_isolation_verified",
            "execution_authorized",
        ] {
            assert_eq!(v[flag], false);
        }
        assert_eq!(v["live_acceptance_required"].as_array().unwrap().len(), 8);
        assert_eq!(v["expected_platform"], "linux/arm64/v8");
        assert_eq!(v["pinned_image"], s.image);
    }
    #[test]
    fn rejects_missing_unknown_remote_wrong_context_and_scope() {
        let s = subject();
        for (pointer, value, expected) in [
            (
                "/kind",
                json!("live_metadata"),
                EnginePreflightError::InvalidFixture,
            ),
            (
                "/schema_version",
                json!(2),
                EnginePreflightError::InvalidFixture,
            ),
            (
                "/subject/task_revision",
                json!(3),
                EnginePreflightError::SubjectMismatch,
            ),
            (
                "/subject/manifest_sha256",
                json!("wrong"),
                EnginePreflightError::SubjectMismatch,
            ),
            (
                "/subject/commit",
                json!("wrong"),
                EnginePreflightError::SubjectMismatch,
            ),
            (
                "/engine/engine_id",
                json!("other-engine"),
                EnginePreflightError::EngineMismatch,
            ),
            (
                "/engine/context_id",
                json!("other-context"),
                EnginePreflightError::EngineMismatch,
            ),
            (
                "/engine/platform",
                json!("linux/amd64"),
                EnginePreflightError::EngineMismatch,
            ),
            (
                "/engine/platform",
                json!("darwin/arm64"),
                EnginePreflightError::InvalidFixture,
            ),
            (
                "/engine/transport",
                json!("ssh"),
                EnginePreflightError::InvalidFixture,
            ),
            (
                "/engine/transport",
                json!("local_unix"),
                EnginePreflightError::EngineMismatch,
            ),
            (
                "/engine/context_is_local",
                json!(false),
                EnginePreflightError::EngineMismatch,
            ),
            (
                "/engine/remote_context",
                json!(true),
                EnginePreflightError::EngineMismatch,
            ),
            (
                "/engine/endpoint_from_environment",
                json!(true),
                EnginePreflightError::EngineMismatch,
            ),
            (
                "/engine/inherited_environment_entries",
                json!(1),
                EnginePreflightError::EngineMismatch,
            ),
        ] {
            let mut f = fixture(&s);
            *f.pointer_mut(pointer).unwrap() = value;
            assert_eq!(verify(&s, &f).unwrap_err(), expected, "{pointer}");
        }
        let mut f = fixture(&s);
        f["engine"].as_object_mut().unwrap().remove("context_id");
        assert_eq!(
            verify(&s, &f).unwrap_err(),
            EnginePreflightError::InvalidFixture
        );
        let mut f = fixture(&s);
        f["engine"]["endpoint"] = json!("fixture-path-never-read");
        assert_eq!(
            verify(&s, &f).unwrap_err(),
            EnginePreflightError::InvalidFixture
        );
        let mut f = fixture(&s);
        f["execution_authorized"] = json!(true);
        assert_eq!(
            verify(&s, &f).unwrap_err(),
            EnginePreflightError::InvalidFixture
        );
        assert!(EngineSelection::new(
            "ssh://host",
            "fixture-context",
            KnownEnginePlatform::LinuxAmd64,
            LocalEngineTransport::LocalUnix
        )
        .is_err());
        assert!(EngineSelection::new(
            "fixture-engine",
            "/private/socket",
            KnownEnginePlatform::LinuxAmd64,
            LocalEngineTransport::LocalUnix
        )
        .is_err());
        assert_eq!(
            evaluate(&s, &selection(), &vec![b'x'; MAX_FIXTURE_BYTES + 1]).unwrap_err(),
            EnginePreflightError::InvalidFixture
        );
    }
    #[test]
    fn rejects_wrong_digest_platform_root_and_implicit_image_settings() {
        let s = subject();
        for (pointer, value) in [
            (
                "/image/reference",
                json!("registry.example.invalid/nero/worker:latest"),
            ),
            (
                "/image/manifest_digest",
                json!(format!("sha256:{}", "e".repeat(64))),
            ),
            ("/image/config_digest", json!("invalid")),
            ("/image/platform", json!("linux/amd64")),
            ("/image/present_locally", json!(false)),
            ("/image/default_uid", json!(0)),
            ("/image/default_gid", json!(0)),
            ("/image/default_entrypoint_present", json!(true)),
            ("/image/default_command_present", json!(true)),
            ("/image/declared_volume_entries", json!(1)),
            ("/image/inherited_environment_entries", json!(1)),
        ] {
            let mut f = fixture(&s);
            *f.pointer_mut(pointer).unwrap() = value;
            assert_eq!(
                verify(&s, &f).unwrap_err(),
                EnginePreflightError::ImageMismatch,
                "{pointer}"
            );
        }
    }
    #[test]
    fn every_declared_capability_must_be_present_and_true() {
        let s = subject();
        let f = fixture(&s);
        let keys: Vec<String> = f["engine"]["capabilities"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        for capability in keys {
            let mut false_fixture = f.clone();
            false_fixture["engine"]["capabilities"][capability.as_str()] = json!(false);
            assert_eq!(
                verify(&s, &false_fixture).unwrap_err(),
                EnginePreflightError::CapabilityUnavailable
            );
            let mut missing = f.clone();
            missing["engine"]["capabilities"]
                .as_object_mut()
                .unwrap()
                .remove(&capability);
            assert_eq!(
                verify(&s, &missing).unwrap_err(),
                EnginePreflightError::InvalidFixture
            );
        }
    }
    #[test]
    fn rejects_any_intended_policy_drift_or_injected_command() {
        let s = subject();
        for (key, value) in [
            ("image_pull_policy", json!("always")),
            ("network", json!("host")),
            ("pid_namespace", json!("host")),
            ("ipc_namespace", json!("host")),
            ("uts_namespace", json!("host")),
            ("uid", json!(0)),
            ("gid", json!(0)),
            ("read_only_root", json!(false)),
            ("privileged", json!(true)),
            ("drop_all_capabilities", json!(false)),
            ("no_new_privileges", json!(false)),
            ("host_bind_mounts", json!([null])),
            ("host_environment", json!([null])),
            ("device_passthrough", json!([null])),
            ("restrictive_security_profile_required", json!(false)),
            ("allow_image_default_entrypoint", json!(true)),
            ("allow_image_default_command", json!(true)),
            ("entrypoint_unresolved_requires_attestation", json!(false)),
            ("scratch_identity", json!("other")),
            ("scratch_exists", json!(true)),
            ("container_exists", json!(true)),
            ("cpu_millis", json!(2001)),
            ("memory_bytes", json!(1)),
            ("pids_limit", json!(0)),
            ("tmpfs_bytes", json!(0)),
            ("tmpfs_options", json!("exec")),
            ("scratch_bytes_limit", json!(0)),
            ("output_bytes_limit", json!(0)),
            ("timeout_seconds", json!(0)),
            ("cleanup_owned_only", json!(false)),
            ("refuse_unenforced_controls", json!(false)),
        ] {
            let mut f = fixture(&s);
            f["intended_policy"][key] = value;
            assert_eq!(
                verify(&s, &f).unwrap_err(),
                EnginePreflightError::PolicyMismatch,
                "{key}"
            );
        }
        let mut f = fixture(&s);
        f["intended_policy"]["command"] = json!("fixture-never-executed");
        assert_eq!(
            verify(&s, &f).unwrap_err(),
            EnginePreflightError::InvalidFixture
        );
    }
}

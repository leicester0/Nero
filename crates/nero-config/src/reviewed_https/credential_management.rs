//! Held owner-private configured HTTPS provider credential management.
//! One atomic .env pair (generated bearer + nonsecret origin/generation
//! binding), never a config/credential two-file atomicity claim. Inactive
//! catalog only; no provider activation, model selection or network.
use super::{
    catalog::{select_credential_target, CredentialTarget},
    credentials::valid_bearer_token,
    RemoteCatalogSelection,
};
use crate::private_file::{
    held_https_env_optional_identity, read_held_https_env_optional, update_held_https_env_guarded,
    HttpsEnvIdentity,
};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    time::{Duration, Instant},
};
const TTL: Duration = Duration::from_secs(120);
const MAX: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum RemoteCredentialError {
    Invalid,
    Unavailable,
    Changed,
    Uncertain,
}
impl RemoteCredentialError {
    pub fn message(&self) -> &'static str {
        match self{
        Self::Invalid=>"Use a valid bearer or explicitly remove this provider's complete generated credential pair.",
        Self::Unavailable=>"Selected private HTTPS credential storage is unavailable or ambiguous.",
        Self::Changed=>"HTTPS provider or credential storage changed. Review again.",
        Self::Uncertain=>"The private credential change may have been published. Review storage before retrying.",
    }
    }
}

/// Sensitive input; deliberately no Debug/Serialize or raw getter. Bind or
/// replace authorizes a NEW literal key for this exact origin/generation.
/// A previous generated pair may be overwritten only by that explicit choice.
pub enum RemoteCredentialChange {
    BindOrReplace(String),
    Remove,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RemoteCredentialAction {
    BindOrReplace,
    Remove,
}
pub struct RemoteCredentialProjection {
    pub provider: String,
    pub base: String,
    pub credential_reference: String,
    pub action: RemoteCredentialAction,
}
impl RemoteCredentialProjection {
    pub fn status(&self) -> &'static str {
        match self.action{
        RemoteCredentialAction::BindOrReplace=>"Bind or replace a private credential for this exact endpoint. No connection or model activation.",
        RemoteCredentialAction::Remove=>"Remove this provider's generated private credential pair, including an older endpoint binding. No external account revocation.",
    }
    }
}

fn marker_name(key: &str) -> Option<String> {
    Some(format!("{}_BINDING", key.strip_suffix("_API_KEY")?))
}
fn binding(target: &CredentialTarget) -> String {
    // This digest is NONSECRET identity metadata, never a bearer/key hash.
    let mut h = Sha256::new();
    h.update(b"nero-https-provider-credential-binding-v1\0");
    let profile = target.revision.conversation_binding(&target.home);
    for part in [
        &profile[..],
        target.route.provider(),
        target.route.base(),
        "openai-chat-completions-v1",
        &target.generation,
    ] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    format!("v1:{:x}", h.finalize())
}
fn valid_marker(value: &str) -> bool {
    value.strip_prefix("v1:").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}
fn valid_secret(value: &str) -> bool {
    (8..=8192).contains(&value.len()) && valid_bearer_token(value)
}
fn allowed(guard: &dyn Fn() -> bool) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(guard)).unwrap_or(false)
}

/// Parsed generated pair; existing unrelated bytes are kept in exact order.
/// No shell execution, dotenv substitution or general credential projection.
struct Pair<'a> {
    key: Option<&'a str>,
    marker: Option<&'a str>,
    key_line: Option<usize>,
    marker_line: Option<usize>,
}
/// Conservative simple single-line dotenv grammar for OTHER variables.
/// Refuse ambiguous shell syntax rather than modify a pair hidden inside
/// another credential's multiline or escaped-quote value. No expansion.
fn unrelated_literal(value: &str) -> bool {
    if value.contains(['\\', '$', '`']) {
        return false;
    }
    match value.as_bytes().first() {
        Some(b'"' | b'\'') => {
            let quote = value.as_bytes()[0];
            value.len() >= 2
                && value.as_bytes().last() == Some(&quote)
                && !value.as_bytes()[1..value.len() - 1].contains(&quote)
        }
        // Small unquoted literal alphabet. Shell operators, whitespace,
        // inline comments, escapes, quote delimiters and globbing refuse.
        _ => value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b':' | b'=' | b'@' | b'%' | b','
                )
        }),
    }
}
fn pair<'a>(raw: &'a str, key: &str, marker: &str) -> Result<Pair<'a>, RemoteCredentialError> {
    let mut result = Pair {
        key: None,
        marker: None,
        key_line: None,
        marker_line: None,
    };
    for (i, line) in raw.split_inclusive('\n').enumerate() {
        let exact = if let Some(line) = line.strip_suffix("\r\n") {
            line
        } else {
            line.strip_suffix('\n').unwrap_or(line)
        };
        if exact.chars().any(|c| c.is_control() && c != '\t') {
            return Err(RemoteCredentialError::Unavailable);
        }
        let trimmed = exact.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let unexported = trimmed
            .strip_prefix("export")
            .filter(|s| s.starts_with(char::is_whitespace))
            .map(str::trim_start)
            .unwrap_or(trimmed);
        let (name, value) = match unexported.split_once('=') {
            Some(p) => p,
            None if matches!(unexported.split_whitespace().next(),Some(n) if n==key||n==marker) => {
                return Err(RemoteCredentialError::Unavailable)
            }
            None => return Err(RemoteCredentialError::Unavailable),
        };
        let raw_name = name;
        let name = name.trim();
        if name != key && name != marker {
            // Do not edit a generated-looking line inside another variable's
            // multiline quoted/continued/shell expression.
            if raw_name != name
                || name.is_empty()
                || !name
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || !unrelated_literal(value)
            {
                return Err(RemoteCredentialError::Unavailable);
            }
            continue;
        }
        let Some(literal) = exact.strip_prefix(name).and_then(|s| s.strip_prefix('=')) else {
            return Err(RemoteCredentialError::Unavailable);
        };
        if literal != value {
            return Err(RemoteCredentialError::Unavailable);
        }
        if name == key {
            if result.key.is_some() || !valid_secret(value) {
                return Err(RemoteCredentialError::Unavailable);
            }
            result.key = Some(value);
            result.key_line = Some(i);
        } else {
            if result.marker.is_some() || !valid_marker(value) {
                return Err(RemoteCredentialError::Unavailable);
            }
            result.marker = Some(value);
            result.marker_line = Some(i);
        }
    }
    // Unknown incomplete slot is not automatically adopted or repaired.
    if result.key.is_some() != result.marker.is_some() {
        return Err(RemoteCredentialError::Unavailable);
    }
    Ok(result)
}
fn edit(
    raw: Option<&[u8]>,
    target: &CredentialTarget,
    change: &RemoteCredentialChange,
) -> Result<Vec<u8>, RemoteCredentialError> {
    let input = raw.unwrap_or_default();
    if input.len() > MAX {
        return Err(RemoteCredentialError::Unavailable);
    }
    let text = std::str::from_utf8(input).map_err(|_| RemoteCredentialError::Unavailable)?;
    let name = target.route.credential_ref();
    let marker = marker_name(name).ok_or(RemoteCredentialError::Unavailable)?;
    let found = pair(text, name, &marker)?;
    let mut output = String::new();
    if matches!(change, RemoteCredentialChange::Remove) && found.key.is_none() {
        return Err(RemoteCredentialError::Invalid);
    }
    let expected = binding(target);
    match change {
        RemoteCredentialChange::BindOrReplace(secret) => {
            if !valid_secret(secret) {
                return Err(RemoteCredentialError::Invalid);
            }
            // Replace in original positions, preserving original line endings
            // and EVERY unrelated byte; append pair only for exact absence.
            for (i, line) in text.split_inclusive('\n').enumerate() {
                let ending = if line.ends_with("\r\n") {
                    "\r\n"
                } else if line.ends_with('\n') {
                    "\n"
                } else {
                    ""
                };
                if Some(i) == found.key_line {
                    output.push_str(name);
                    output.push('=');
                    output.push_str(secret);
                    output.push_str(ending);
                } else if Some(i) == found.marker_line {
                    output.push_str(&marker);
                    output.push('=');
                    output.push_str(&expected);
                    output.push_str(ending);
                } else {
                    output.push_str(line);
                }
            }
            if found.key.is_none() {
                // Avoid inserting a separator into unrelated bytes: if the
                // existing file lacks a final newline, require owner repair.
                if !output.is_empty() && !output.ends_with('\n') {
                    return Err(RemoteCredentialError::Unavailable);
                }
                output.push_str(name);
                output.push('=');
                output.push_str(secret);
                output.push('\n');
                output.push_str(&marker);
                output.push('=');
                output.push_str(&expected);
                output.push('\n');
            }
        }
        RemoteCredentialChange::Remove => {
            for (i, line) in text.split_inclusive('\n').enumerate() {
                if Some(i) != found.key_line && Some(i) != found.marker_line {
                    output.push_str(line);
                }
            }
        }
    }
    if output.len() > MAX {
        return Err(RemoteCredentialError::Unavailable);
    }
    Ok(output.into_bytes())
}
/// Private selected pair check used after approved write and later by the
/// actual active owner-bound credential admission. No value/matcher exposed.
/// Internal registered auth reader, only AFTER exact trusted approval and
/// descriptor snapshot. No public raw-key getter. A bare/unbound, copied,
/// stale-generation or incomplete pair is never an authenticated route.
pub(super) fn bound_bearer<'a>(
    bytes: &'a [u8],
    target: &CredentialTarget,
) -> Result<Option<&'a str>, RemoteCredentialError> {
    if !target.still_current(&target.home) {
        return Ok(None);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| RemoteCredentialError::Unavailable)?;
    let marker =
        marker_name(target.route.credential_ref()).ok_or(RemoteCredentialError::Unavailable)?;
    let found = pair(text, target.route.credential_ref(), &marker)?;
    if found.marker == Some(binding(target).as_str()) && target.still_current(&target.home) {
        Ok(found.key)
    } else {
        Ok(None)
    }
}
fn bound_pair(bytes: &[u8], target: &CredentialTarget) -> Result<bool, RemoteCredentialError> {
    Ok(bound_bearer(bytes, target)?.is_some())
}

/// Metadata + private stat-only proof and consumed sensitive change.
/// No credential read before trusted explicit approval. No raw getter.
pub struct RemoteCredentialReview {
    target: CredentialTarget,
    env: HttpsEnvIdentity,
    projection: RemoteCredentialProjection,
    change: RemoteCredentialChange,
    expires: Instant,
}
impl RemoteCredentialReview {
    fn current(&self, home: &Path) -> bool {
        Instant::now() < self.expires
            && self.target.still_current(home)
            && held_https_env_optional_identity(home).is_ok_and(|r| r == self.env)
            && Instant::now() < self.expires
    }
    pub fn projection(&self, home: &Path) -> Option<&RemoteCredentialProjection> {
        self.current(home).then_some(&self.projection)
    }
}
pub fn review_remote_credential(
    home: &Path,
    selection: RemoteCatalogSelection,
    id: &str,
    change: RemoteCredentialChange,
) -> Result<RemoteCredentialReview, RemoteCredentialError> {
    let target = select_credential_target(home, selection, id)
        .map_err(|_| RemoteCredentialError::Changed)?;
    let env =
        held_https_env_optional_identity(home).map_err(|_| RemoteCredentialError::Unavailable)?;
    if target.revision.root_identity() != env.root_identity()
        || !target.still_current(home)
        || held_https_env_optional_identity(home).map_err(|_| RemoteCredentialError::Unavailable)?
            != env
    {
        return Err(RemoteCredentialError::Changed);
    }
    let action = match &change {
        RemoteCredentialChange::BindOrReplace(secret) => {
            if !valid_secret(secret) {
                return Err(RemoteCredentialError::Invalid);
            }
            RemoteCredentialAction::BindOrReplace
        }
        RemoteCredentialChange::Remove => {
            if !env.exists() {
                return Err(RemoteCredentialError::Invalid);
            }
            RemoteCredentialAction::Remove
        }
    };
    let projection = RemoteCredentialProjection {
        provider: target.route.provider().into(),
        base: target.route.base().into(),
        credential_reference: target.route.credential_ref().into(),
        action,
    };
    Ok(RemoteCredentialReview {
        target,
        env,
        projection,
        change,
        expires: Instant::now() + TTL,
    })
}

pub struct RemoteCredentialSaved {
    target: CredentialTarget,
    env: HttpsEnvIdentity,
    action: RemoteCredentialAction,
}
impl RemoteCredentialSaved {
    pub fn still_current(&self, home: &Path) -> bool {
        self.target.still_current(home)
            && held_https_env_optional_identity(home).is_ok_and(|r| r == self.env)
    }
    pub fn status(&self, home: &Path) -> Option<&'static str> {
        self.still_current(home).then_some(match self.action{
        RemoteCredentialAction::BindOrReplace=>"Private credential binding saved; not connection tested. Remote execution unavailable.",
        RemoteCredentialAction::Remove=>"Private generated credential pair removed. External account not revoked.",
    })
    }
}
/// One-use explicit trusted approval. Existing private writer's shared lock
/// serializes cooperating config/env changes, exact CAS and final guard.
/// No external call, no secret value in result, no raw error details.
pub fn save_remote_credential_if(
    home: &Path,
    review: RemoteCredentialReview,
    guard: impl Fn() -> bool,
) -> Result<RemoteCredentialSaved, RemoteCredentialError> {
    if !review.current(home) || !allowed(&guard) || !review.current(home) {
        return Err(RemoteCredentialError::Changed);
    }
    // Actual secret-file bytes first read only after exact explicit approval.
    let (_, revision) = read_held_https_env_optional(home, &review.env)
        .map_err(|_| RemoteCredentialError::Changed)?;
    if !review.current(home) {
        return Err(RemoteCredentialError::Changed);
    }
    let published = std::cell::Cell::new(false);
    let expected = update_held_https_env_guarded(
        home,
        &revision,
        |raw| {
            let output = edit(raw.as_deref(), &review.target, &review.change)
                .map_err(|_| std::io::Error::other("Reviewed credential pair refused"))?;
            let digest: [u8; 32] = Sha256::digest(&output).into();
            Ok((Some(output), digest))
        },
        &|| review.current(home) && allowed(&guard) && review.current(home),
        &|_, _| published.set(true),
    )
    .map_err(|_| {
        if published.get() {
            RemoteCredentialError::Uncertain
        } else {
            RemoteCredentialError::Changed
        }
    })?;
    let env =
        held_https_env_optional_identity(home).map_err(|_| RemoteCredentialError::Uncertain)?;
    let (raw, _) =
        read_held_https_env_optional(home, &env).map_err(|_| RemoteCredentialError::Uncertain)?;
    let bytes = raw.ok_or(RemoteCredentialError::Uncertain)?;
    if <[u8; 32]>::from(Sha256::digest(&bytes)) != expected || !review.target.still_current(home) {
        return Err(RemoteCredentialError::Uncertain);
    }
    let marker = marker_name(review.target.route.credential_ref())
        .ok_or(RemoteCredentialError::Uncertain)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| RemoteCredentialError::Uncertain)?;
    let found = pair(text, review.target.route.credential_ref(), &marker)
        .map_err(|_| RemoteCredentialError::Uncertain)?;
    let verified = match &review.change {
        RemoteCredentialChange::BindOrReplace(secret) => {
            found.key == Some(secret.as_str())
                && bound_pair(&bytes, &review.target).unwrap_or(false)
        }
        RemoteCredentialChange::Remove => found.key.is_none() && found.marker.is_none(),
    };
    if !verified
        || !review.target.still_current(home)
        || held_https_env_optional_identity(home).map_err(|_| RemoteCredentialError::Uncertain)?
            != env
    {
        return Err(RemoteCredentialError::Uncertain);
    }
    Ok(RemoteCredentialSaved {
        target: review.target,
        env,
        action: review.projection.action,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reviewed_https::{
        remote_catalog, review_remote_change, save_remote_change_if, RemoteChange,
    };
    use std::{
        os::unix::fs::{symlink, PermissionsExt},
        path::PathBuf,
    };
    const A: &str = "nero-managed-https-provider-a";
    const B: &str = "nero-managed-https-provider-b";
    const BASE: &str = "https://api.nero-fixture.example.com/v1";
    const BASE2: &str = "https://alternate.nero-fixture.example.com/v1";
    const FIRST: &str = "SYNTHETIC_ONLY_fixture_token_one";
    const SECOND: &str = "SYNTHETIC_ONLY_fixture_token_two";
    struct Fixture {
        _temp: tempfile::TempDir,
        home: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().canonicalize().unwrap();
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
            crate::private_file::write_private_file(&home.join("config.yaml"),b"model: 'local:fixture'\nllm_providers:\n  local: {base_url: 'http://127.0.0.1:11434/v1'}\n").unwrap();
            let f = Self { _temp: temp, home };
            f.add("provider-a");
            f.add("provider-b");
            f
        }
        fn add(&self, alias: &str) {
            self.change_catalog(RemoteChange::AddProvider {
                alias: alias.into(),
                base: BASE.into(),
                model: "vendor/model".into(),
            });
        }
        fn change_catalog(&self, change: RemoteChange) {
            let selected = remote_catalog(&self.home).unwrap();
            let review = review_remote_change(&self.home, selected, change).unwrap();
            save_remote_change_if(&self.home, review, || true).unwrap();
        }
        fn target(&self, id: &str) -> CredentialTarget {
            select_credential_target(&self.home, remote_catalog(&self.home).unwrap(), id).unwrap()
        }
        fn review(
            &self,
            id: &str,
            change: RemoteCredentialChange,
        ) -> Result<RemoteCredentialReview, RemoteCredentialError> {
            review_remote_credential(&self.home, remote_catalog(&self.home).unwrap(), id, change)
        }
        fn bind(&self, id: &str, secret: &str) -> RemoteCredentialSaved {
            let review = self
                .review(id, RemoteCredentialChange::BindOrReplace(secret.into()))
                .unwrap();
            save_remote_credential_if(&self.home, review, || true).unwrap()
        }
        fn bytes(&self) -> Vec<u8> {
            std::fs::read(self.home.join(".env")).unwrap()
        }
    }
    #[test]
    fn held_https_credential_management_actual_atomic_pair_creation_rotation_and_unrelated_bytes() {
        let f = Fixture::new();
        let cfg = std::fs::read(f.home.join("config.yaml")).unwrap();
        let review = f
            .review(A, RemoteCredentialChange::BindOrReplace(FIRST.into()))
            .unwrap();
        let projection = review.projection(&f.home).unwrap();
        assert_eq!(projection.provider, A);
        assert_eq!(projection.base, BASE);
        assert!(!projection.status().contains(FIRST));
        assert!(!f.home.join(".env").exists());
        let saved = save_remote_credential_if(&f.home, review, || true).unwrap();
        assert!(saved
            .status(&f.home)
            .unwrap()
            .contains("not connection tested"));
        let first = f.bytes();
        assert!(bound_pair(&first, &f.target(A)).unwrap());
        assert_eq!(
            std::fs::metadata(f.home.join(".env"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let mut with_unrelated = b"# unrelated\r\nOTHER=\"synthetic unrelated\"\r\n".to_vec();
        with_unrelated.extend(&first);
        crate::private_file::write_private_file(&f.home.join(".env"), &with_unrelated).unwrap();
        let b = f.bind(B, SECOND);
        assert!(b.still_current(&f.home));
        let before = f.bytes();
        let b_target = f.target(B);
        let marker = marker_name(b_target.route.credential_ref()).unwrap();
        let old_b = pair(
            std::str::from_utf8(&before).unwrap(),
            b_target.route.credential_ref(),
            &marker,
        )
        .unwrap();
        f.bind(A, SECOND);
        let rotated = f.bytes();
        let new_b = pair(
            std::str::from_utf8(&rotated).unwrap(),
            b_target.route.credential_ref(),
            &marker,
        )
        .unwrap();
        assert!(old_b.key == new_b.key && old_b.marker == new_b.marker);
        assert!(rotated.starts_with(b"# unrelated\r\nOTHER=\"synthetic unrelated\"\r\n"));
        assert!(bound_pair(&rotated, &f.target(A)).unwrap());
        assert!(bound_pair(&rotated, &f.target(B)).unwrap());
        assert_eq!(std::fs::read(f.home.join("config.yaml")).unwrap(), cfg);
        let cfg_text = std::str::from_utf8(&cfg).unwrap();
        assert!(!cfg_text.contains(FIRST) && !cfg_text.contains(SECOND));
    }
    #[test]
    fn held_https_credential_management_endpoint_generation_change_requires_new_review_and_removal()
    {
        let f = Fixture::new();
        let saved = f.bind(A, FIRST);
        f.bind(B, SECOND);
        let old = f.bytes();
        let old_target = f.target(A);
        assert!(bound_pair(&old, &old_target).unwrap());
        let pending = f
            .review(A, RemoteCredentialChange::BindOrReplace(SECOND.into()))
            .unwrap();
        f.change_catalog(RemoteChange::EditEndpoint {
            id: A.into(),
            base: BASE2.into(),
        });
        assert!(!saved.still_current(&f.home));
        assert!(!bound_pair(&old, &f.target(A)).unwrap());
        assert!(save_remote_credential_if(&f.home, pending, || true).is_err());
        assert_eq!(f.bytes(), old);
        let rebound = f.bind(A, SECOND);
        let bytes = f.bytes();
        assert!(rebound.still_current(&f.home));
        assert!(bound_pair(&bytes, &f.target(A)).unwrap());
        assert!(!bound_pair(&bytes, &old_target).unwrap());
        assert!(bound_pair(&bytes, &f.target(B)).unwrap());
        let review = f.review(A, RemoteCredentialChange::Remove).unwrap();
        assert!(review
            .projection(&f.home)
            .unwrap()
            .status()
            .contains("No external account revocation"));
        let removed = save_remote_credential_if(&f.home, review, || true).unwrap();
        assert!(removed.status(&f.home).unwrap().contains("not revoked"));
        let final_bytes = f.bytes();
        assert!(!bound_pair(&final_bytes, &f.target(A)).unwrap());
        assert!(bound_pair(&final_bytes, &f.target(B)).unwrap());
        assert!(f.review(A, RemoteCredentialChange::Remove).is_ok()); // metadata-only review; actual no-pair save refuses
        let review = f.review(A, RemoteCredentialChange::Remove).unwrap();
        assert!(save_remote_credential_if(&f.home, review, || true).is_err());
        assert_eq!(f.bytes(), final_bytes);
        f.change_catalog(RemoteChange::RemoveProvider { id: A.into() });
        assert!(f
            .review(A, RemoteCredentialChange::BindOrReplace(FIRST.into()))
            .is_err());
    }
    #[test]
    fn held_https_credential_management_foreign_stale_expiry_and_final_veto_never_publish() {
        let f = Fixture::new();
        let other = Fixture::new();
        let review = || {
            f.review(A, RemoteCredentialChange::BindOrReplace(FIRST.into()))
                .unwrap()
        };
        assert!(save_remote_credential_if(&other.home, review(), || true).is_err());
        assert!(save_remote_credential_if(&f.home, review(), || false).is_err());
        let count = std::cell::Cell::new(0);
        assert!(save_remote_credential_if(&f.home, review(), || {
            let n = count.get() + 1;
            count.set(n);
            n == 1
        })
        .is_err());
        assert!(!f.home.join(".env").exists());
        let mut expired = review();
        expired.expires = Instant::now();
        assert!(save_remote_credential_if(&f.home, expired, || true).is_err());
        assert!(!f.home.join(".env").exists());
        let pending = review();
        crate::private_file::write_private_file(&f.home.join(".env"), b"OTHER=synthetic\n")
            .unwrap();
        assert!(save_remote_credential_if(&f.home, pending, || true).is_err());
        let old = f.bytes();
        let pending = review();
        crate::private_file::write_private_file(&f.home.join(".env"), &old).unwrap();
        assert!(save_remote_credential_if(&f.home, pending, || true).is_err());
        assert_eq!(f.bytes(), old);
        let pending = review();
        let cfg = f.home.join("config.yaml");
        let raw = std::fs::read(&cfg).unwrap();
        crate::private_file::write_private_file(&cfg, &raw).unwrap();
        assert!(save_remote_credential_if(&f.home, pending, || true).is_err());
        assert_eq!(f.bytes(), old);
    }
    #[test]
    fn held_https_credential_management_refuses_partial_duplicate_ambiguous_and_unsafe_files() {
        let f = Fixture::new();
        let target = f.target(A);
        let key = target.route.credential_ref();
        let marker = marker_name(key).unwrap();
        let proof = binding(&target);
        let path = f.home.join(".env");
        assert!(f
            .review(A, RemoteCredentialChange::BindOrReplace("bad\nkey".into()))
            .is_err());
        for raw in [
            format!("{key}={FIRST}\n"),
            format!("{marker}={proof}\n"),
            format!("{key}={FIRST}\n{key}={SECOND}\n{marker}={proof}\n"),
            format!("export {key}={FIRST}\n{marker}={proof}\n"),
            format!("{key}=\"{FIRST}\"\n{marker}={proof}\n"),
            format!("OTHER=\"multi\n{key}={FIRST}\n{marker}={proof}\nend\"\n"),
            // Former parser accepted the escaped closing quote and trailing
            // quote on an unquoted OTHER line; the generated pair is inside
            // the real multiline shell literal. Never edit those bytes.
            format!("OTHER=\"synthetic\\\"\n{key}={FIRST}\n{marker}={proof}\nEND=closing\"\n"),
            format!("OTHER=\"synthetic\\\"\n{key}={FIRST}\n{marker}={proof}\nEND=\"\n"),
            format!("OTHER=unquoted\"quote\n{key}={FIRST}\n{marker}={proof}\n"),
            format!("OTHER=$VALUE\n{key}={FIRST}\n{marker}={proof}\n"),
            "OTHER=synthetic".into(),
        ] {
            crate::private_file::write_private_file(&path, raw.as_bytes()).unwrap();
            let review = f
                .review(A, RemoteCredentialChange::BindOrReplace(SECOND.into()))
                .unwrap();
            assert!(save_remote_credential_if(&f.home, review, || true).is_err());
            assert_eq!(f.bytes(), raw.as_bytes());
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(f
            .review(A, RemoteCredentialChange::BindOrReplace(FIRST.into()))
            .is_err());
        std::fs::remove_file(&path).unwrap();
        let other = Fixture::new();
        other.bind(B, SECOND);
        symlink(other.home.join(".env"), &path).unwrap();
        assert!(f
            .review(A, RemoteCredentialChange::BindOrReplace(FIRST.into()))
            .is_err());
    }
    #[test]
    fn held_https_credential_management_exact_copied_generation_and_key_is_not_foreign_profile_binding(
    ) {
        let f = Fixture::new();
        f.bind(A, FIRST);
        let other = Fixture::new();
        let cfg = std::fs::read(f.home.join("config.yaml")).unwrap();
        let bytes = f.bytes();
        crate::private_file::write_private_file(&other.home.join("config.yaml"), &cfg).unwrap();
        crate::private_file::write_private_file(&other.home.join(".env"), &bytes).unwrap();
        let selected = other.target(A);
        assert_eq!(selected.generation, f.target(A).generation);
        assert!(!bound_pair(&bytes, &selected).unwrap());
        assert!(bound_pair(&bytes, &f.target(A)).unwrap());
        other.bind(A, SECOND);
        assert!(bound_pair(&other.bytes(), &other.target(A)).unwrap());
        assert_eq!(f.bytes(), bytes);
    }
}

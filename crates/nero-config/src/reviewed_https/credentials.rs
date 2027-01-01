//! Held credential-reference review, NOT a live dispatch/selector. The
//! reserved HTTPS namespace is still rejected by global config admission.
//! No credential bytes before explicit trusted owner review; no raw-key
//! getter, serialization, ambient environment lookup, write, or network.
use super::{
    catalog::{select_registered_target, CredentialTarget},
    credential_management::bound_bearer,
    HeldHttpsRoute, RemoteCatalogSelection,
};
use crate::private_file::{
    held_https_env_identity, read_held_https_env, read_reviewed_profile_config, HttpsEnvIdentity,
    ProfileConfigRevision,
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
const TTL: Duration = Duration::from_secs(120);

#[derive(Debug, PartialEq, Eq)]
pub enum HeldCredentialError {
    Refused,
}
fn refuse<T>() -> Result<T, HeldCredentialError> {
    Err(HeldCredentialError::Refused)
}

fn selected_config(
    home: &Path,
    route: &HeldHttpsRoute,
) -> Result<ProfileConfigRevision, HeldCredentialError> {
    use serde_yaml::Value;
    let (raw, revision) =
        read_reviewed_profile_config(home).map_err(|_| HeldCredentialError::Refused)?;
    let raw = raw.ok_or(HeldCredentialError::Refused)?;
    let value: Value = serde_yaml::from_slice(&raw).map_err(|_| HeldCredentialError::Refused)?;
    let config: crate::GatewayConfig =
        serde_yaml::from_slice(&raw).map_err(|_| HeldCredentialError::Refused)?;
    let selected = format!("{}:{}", route.provider(), route.model());
    let reference = format!("${{{}}}", route.credential_ref());
    // Held text-only exact selected route, no generic model overrides.
    // Global validate_config intentionally refuses this reserved namespace
    // until actual modern remote mode/transport integration. The historical
    // bare-key isolated fixture scope MUST NOT authenticate any registered
    // catalog provider. Future active admission must prove the exact current
    // generation/origin/profile binding marker via credential_management.
    // Neither bare key nor a catalog entry is authorization.
    if config.model.as_deref() != Some(selected.as_str())
        || config.native_reviewed_agent
        || config.native_conversation_default.is_some()
        || config.native_reviewed_timing.is_some()
        || config.native_reviewed_history.is_some()
        || config.native_reviewed_profile_context.is_some()
        || config.native_https_provider_catalog.is_some()
        || config.native_https_chat_choice.is_some()
        || value.get("native_https_chat_choice").is_some()
        || value.get("native_https_provider_catalog").is_some()
        || config.native_utc_pilot
        || config.native_utc_reply_pilot
        || [
            "native_conversation_default",
            "native_reviewed_timing",
            "native_reviewed_history",
            "native_reviewed_profile_context",
        ]
        .iter()
        .any(|name| value.get(*name).is_some())
        || config.streaming.enabled
        || config.smart_model_routing.enabled
        || config.proxy.is_some()
    {
        return refuse();
    }
    let raw_provider = value
        .get("llm_providers")
        .and_then(|v| v.get(route.provider()))
        .and_then(Value::as_mapping)
        .ok_or(HeldCredentialError::Refused)?;
    if raw_provider.len() != 2
        || raw_provider
            .get(Value::String("base_url".into()))
            .and_then(Value::as_str)
            != Some(route.base())
        || raw_provider
            .get(Value::String("api_key".into()))
            .and_then(Value::as_str)
            != Some(reference.as_str())
    {
        return refuse();
    }
    let expected = crate::LlmProviderConfig {
        base_url: Some(route.base().into()),
        api_key: Some(reference),
        ..Default::default()
    };
    if config.llm_providers.get(route.provider()) != Some(&expected) {
        return refuse();
    }
    if read_reviewed_profile_config(home)
        .map_err(|_| HeldCredentialError::Refused)?
        .1
        != revision
    {
        return refuse();
    }
    Ok(revision)
}

fn exact_bearer(bytes: &[u8], name: &str) -> Result<String, HeldCredentialError> {
    let text = std::str::from_utf8(bytes).map_err(|_| HeldCredentialError::Refused)?;
    let mut selected = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Refuse alternate spellings of the selected generated key rather
        // than adopting dotenv shell/export/expansion semantics.
        let unexported = line
            .strip_prefix("export")
            .filter(|s| s.starts_with(char::is_whitespace))
            .map(str::trim_start)
            .unwrap_or(line);
        let (key, value) = match unexported.split_once('=') {
            Some(pair) => pair,
            None if unexported.split_whitespace().next() == Some(name) => return refuse(),
            None => continue,
        };
        if key.trim() != name {
            continue;
        }
        let Some(exact) = raw.strip_prefix(name).and_then(|s| s.strip_prefix('=')) else {
            return refuse();
        };
        if selected.is_some()
            || exact != value
            || value.len() < 8
            || value.len() > 8192
            || !valid_bearer_token(value)
        {
            return refuse();
        }
        selected = Some(value.to_owned());
    }
    selected.ok_or(HeldCredentialError::Refused)
}
pub(super) fn valid_bearer_token(value: &str) -> bool {
    // Initial bearer token syntax only, not a general dotenv parser.
    let unpadded = value.trim_end_matches('=');
    !unpadded.is_empty()
        && unpadded.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/')
        })
}
fn allowed(guard: &dyn Fn() -> bool) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(guard)).unwrap_or(false)
}

/// Opaque single-use metadata review, selected physical private profile,
/// complete raw config revision and stat-only existing .env proof.
enum CredentialSource {
    CatalogFreeFixture(ProfileConfigRevision),
    Registered(CredentialTarget),
}
pub struct HeldCredentialReview {
    home: PathBuf,
    route: HeldHttpsRoute,
    source: CredentialSource,
    env: HttpsEnvIdentity,
    expires: Instant,
}
impl HeldCredentialReview {
    pub fn prepare(home: &Path, route: HeldHttpsRoute) -> Result<Self, HeldCredentialError> {
        let config = selected_config(home, &route)?;
        let env = held_https_env_identity(home).map_err(|_| HeldCredentialError::Refused)?;
        if config.root_identity() != env.root_identity()
            || selected_config(home, &route)? != config
            || held_https_env_identity(home).map_err(|_| HeldCredentialError::Refused)? != env
        {
            return refuse();
        }
        Ok(Self {
            home: home.into(),
            route,
            source: CredentialSource::CatalogFreeFixture(config),
            env,
            expires: Instant::now() + TTL,
        })
    }
    /// Catalog-free historical synthetic fixture only, bound to immutable
    /// exact loaded config (no ambient merge). Never use for a registered
    /// provider or actual selected remote route.
    pub fn prepare_for_loaded(
        home: &Path,
        route: HeldHttpsRoute,
        loaded: &crate::GatewayConfig,
    ) -> Result<Self, HeldCredentialError> {
        let review = Self::prepare(home, route)?;
        let (raw, revision) =
            read_reviewed_profile_config(home).map_err(|_| HeldCredentialError::Refused)?;
        let observed: crate::GatewayConfig =
            serde_yaml::from_slice(raw.as_deref().ok_or(HeldCredentialError::Refused)?)
                .map_err(|_| HeldCredentialError::Refused)?;
        if &observed != loaded
            || !matches!(&review.source,CredentialSource::CatalogFreeFixture(expected) if expected==&revision)
            || !review.current(home)
        {
            return refuse();
        }
        Ok(review)
    }
    /// Actual registered held route: exact current catalog selection and
    /// explicit model, exact immutable private loaded config (still inactive),
    /// and stat-only private .env proof. No bearer read before owner approval.
    /// This is NOT a selected default or active remote mode.
    pub fn prepare_registered_for_loaded(
        home: &Path,
        selection: RemoteCatalogSelection,
        route: HeldHttpsRoute,
        loaded: &crate::GatewayConfig,
    ) -> Result<Self, HeldCredentialError> {
        let target = select_registered_target(home, selection, &route)
            .map_err(|_| HeldCredentialError::Refused)?;
        let env = held_https_env_identity(home).map_err(|_| HeldCredentialError::Refused)?;
        if target.revision.root_identity() != env.root_identity()
            || !target.matches_loaded(home, loaded)
            || held_https_env_identity(home).map_err(|_| HeldCredentialError::Refused)? != env
        {
            return refuse();
        }
        Ok(Self {
            home: home.into(),
            route,
            source: CredentialSource::Registered(target),
            env,
            expires: Instant::now() + TTL,
        })
    }
    /// Future actual browser/desktop preparation MUST use this exact held
    /// reviewed mode entry. A configured catalog/key alone is insufficient.
    /// No provider dispatch or credential bytes at preparation.
    pub fn prepare_reviewed_mode_for_loaded(
        home: &Path,
        selection: RemoteCatalogSelection,
        route: HeldHttpsRoute,
        loaded: &crate::GatewayConfig,
    ) -> Result<Self, HeldCredentialError> {
        let review = Self::prepare_registered_for_loaded(home, selection, route, loaded)?;
        let CredentialSource::Registered(target) = &review.source else {
            return refuse();
        };
        if !super::chat_choice::choice_matches_target(home, target, &review.env)
            || !review.current(home)
        {
            return refuse();
        }
        Ok(review)
    }
    fn same_sources(&self, home: &Path) -> bool {
        home == self.home
            && match &self.source {
                CredentialSource::CatalogFreeFixture(config) => {
                    selected_config(home, &self.route).is_ok_and(|r| &r == config)
                }
                CredentialSource::Registered(target) => {
                    target.route == self.route && target.still_current(home)
                }
            }
            && held_https_env_identity(home).is_ok_and(|r| r == self.env)
    }
    fn selected_bearer(&self, bytes: &[u8]) -> Result<String, HeldCredentialError> {
        match &self.source {
            CredentialSource::CatalogFreeFixture(_) => {
                exact_bearer(bytes, self.route.credential_ref())
            }
            CredentialSource::Registered(target) => bound_bearer(bytes, target)
                .map_err(|_| HeldCredentialError::Refused)?
                .map(str::to_owned)
                .ok_or(HeldCredentialError::Refused),
        }
    }
    fn current(&self, home: &Path) -> bool {
        Instant::now() < self.expires && self.same_sources(home) && Instant::now() < self.expires
    }
    /// Consumes the exact owner-reviewed metadata token. Caller must supply
    /// its own trusted current session/admission guard; this held scope has
    /// no active host caller and is not a standalone owner approval.
    pub fn approve_if(
        self,
        home: &Path,
        guard: &dyn Fn() -> bool,
    ) -> Result<HeldCredentialScope, HeldCredentialError> {
        if !self.current(home) || !allowed(guard) || !self.current(home) {
            return refuse();
        }
        let (bytes, revision) =
            read_held_https_env(home, &self.env).map_err(|_| HeldCredentialError::Refused)?;
        let bearer = self.selected_bearer(&bytes)?;
        if !self.current(home) || !allowed(guard) || !self.current(home) {
            return refuse();
        }
        Ok(HeldCredentialScope {
            review: self,
            revision,
            bearer,
            issued: false,
            execution_deadline: Instant::now() + Duration::from_secs(40),
        })
    }
}

/// Held approved exact credential proof, no Debug/Serialize/raw bearer
/// accessor. Only a single sensitive typed authorization header can be
/// issued to the held exact route and trusted transport claim.
pub struct HeldCredentialScope {
    review: HeldCredentialReview,
    revision: ProfileConfigRevision,
    bearer: String,
    issued: bool,
    execution_deadline: Instant,
}
impl HeldCredentialScope {
    /// Exact selected bearer must not appear in returned text. No key getter.
    /// Trusted transport use only; never expose this as a query/route.
    pub fn text_excludes_bearer(&self, text: &str) -> bool {
        !text.contains(&self.bearer)
    }
    /// One-use sensitive header, no raw bearer getter. Only trusted host
    /// Rust code with the exact selected route and live transport guard;
    /// never expose to UI/API/logs. The caller must own its live session
    /// claim and recheck source/claim immediately before dispatch.
    pub fn take_authorization_header(
        &mut self,
        home: &Path,
        route: &HeldHttpsRoute,
        guard: &dyn Fn() -> bool,
    ) -> Result<http::HeaderValue, HeldCredentialError> {
        if self.issued {
            return refuse();
        }
        self.issued = true;
        if route != &self.review.route
            || !self.still_current(home)
            || !allowed(guard)
            || !self.still_current(home)
        {
            return refuse();
        }
        let mut value = http::HeaderValue::from_str(&format!("Bearer {}", self.bearer))
            .map_err(|_| HeldCredentialError::Refused)?;
        value.set_sensitive(true);
        if !allowed(guard) || !self.still_current(home) {
            return refuse();
        }
        Ok(value)
    }
    pub fn execution_deadline(&self) -> Instant {
        self.execution_deadline
    }
    pub fn still_current(&self, home: &Path) -> bool {
        if Instant::now() >= self.execution_deadline || !self.review.same_sources(home) {
            return false;
        }
        let Ok((bytes, revision)) = read_held_https_env(home, &self.review.env) else {
            return false;
        };
        revision == self.revision
            && self
                .review
                .selected_bearer(&bytes)
                .is_ok_and(|s| s == self.bearer)
            && self.review.same_sources(home)
            && Instant::now() < self.execution_deadline
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    const SECRET: &str = "SYNTHETIC_ONLY_fixture_token";
    fn route() -> HeldHttpsRoute {
        HeldHttpsRoute::from_supplied_metadata(
            "fixture",
            "https://api.nero-fixture.example.com/v1",
            "vendor/model",
        )
        .unwrap()
    }
    struct Fixture {
        _temp: tempfile::TempDir,
        home: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().canonicalize().unwrap();
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
            let r = route();
            let raw=format!("model: '{}:{}'\nllm_providers:\n  {}:\n    base_url: '{}'\n    api_key: '${{{}}}'\n",r.provider(),r.model(),r.provider(),r.base(),r.credential_ref());
            crate::private_file::write_private_file(&home.join("config.yaml"), raw.as_bytes())
                .unwrap();
            crate::private_file::write_private_file(
                &home.join(".env"),
                format!("UNRELATED=synthetic\n{}={SECRET}\n", r.credential_ref()).as_bytes(),
            )
            .unwrap();
            Self { _temp: temp, home }
        }
        fn review(&self) -> HeldCredentialReview {
            HeldCredentialReview::prepare(&self.home, route()).unwrap()
        }
    }
    #[test]
    fn held_https_credential_exact_private_reference_review_and_stale_replacements() {
        let f = Fixture::new();
        let other = Fixture::new();
        assert!(f.review().approve_if(&other.home, &|| true).is_err());
        assert!(f.review().approve_if(&f.home, &|| false).is_err());
        let mut expired = f.review();
        expired.expires = Instant::now();
        assert!(expired.approve_if(&f.home, &|| true).is_err());
        let mut scope = f.review().approve_if(&f.home, &|| true).unwrap();
        let header = scope
            .take_authorization_header(&f.home, &route(), &|| true)
            .unwrap();
        assert!(header.is_sensitive());
        assert!(scope
            .take_authorization_header(&f.home, &route(), &|| true)
            .is_err());
        scope.review.expires = Instant::now(); // approval TTL no longer controls active scope
        assert!(scope.bearer == SECRET);
        assert!(!scope.text_excludes_bearer(SECRET));
        assert!(scope.text_excludes_bearer("ordinary text"));
        assert!(scope.still_current(&f.home));
        assert!(!scope.still_current(&other.home));
        let path = f.home.join(".env");
        let raw = std::fs::read(&path).unwrap();
        let review = f.review();
        crate::private_file::write_private_file(&path, &raw).unwrap();
        assert!(!scope.still_current(&f.home));
        assert!(review.approve_if(&f.home, &|| true).is_err());
        let review = f.review();
        let path = f.home.join("config.yaml");
        let raw = std::fs::read(&path).unwrap();
        crate::private_file::write_private_file(&path, &raw).unwrap();
        assert!(review.approve_if(&f.home, &|| true).is_err());
        let review = f.review();
        let calls = std::cell::Cell::new(0);
        assert!(review
            .approve_if(&f.home, &|| {
                let n = calls.get() + 1;
                calls.set(n);
                n == 1
            })
            .is_err());
    }
    #[test]
    fn held_https_credential_stat_only_pre_review_and_invalid_owner_files() {
        let f = Fixture::new();
        let p = f.home.join(".env");
        // Invalid credential bytes don't prevent stat-only metadata review;
        // exact actual approval rejects them, never shows/sends value.
        let name = route().credential_ref().to_owned();
        for raw in [
            format!("{name}={SECRET}\n{name}=dup\n"),
            format!("export {name}={SECRET}\n"),
            format!("{name}=\"{SECRET}\"\n"),
            format!("{name}=bad value\n"),
            "OTHER_KEY=ignored\n".into(),
        ] {
            crate::private_file::write_private_file(&p, raw.as_bytes()).unwrap();
            let review = f.review();
            assert!(review.approve_if(&f.home, &|| true).is_err());
        }
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(HeldCredentialReview::prepare(&f.home, route()).is_err());
        std::fs::remove_file(&p).unwrap();
        let other = Fixture::new();
        symlink(other.home.join(".env"), &p).unwrap();
        assert!(HeldCredentialReview::prepare(&f.home, route()).is_err());
    }
    #[test]
    fn held_https_credential_wrong_reference_literal_or_extra_provider_fields_refuse_before_env_read(
    ) {
        let f = Fixture::new();
        let path = f.home.join("config.yaml");
        let raw = std::fs::read_to_string(&path).unwrap();
        for bad in [
            raw.replace(route().credential_ref(), "OTHER_KEY"),
            raw.replace(&format!("${{{}}}", route().credential_ref()), SECRET),
            format!("{raw}    command: arbitrary\n"),
            format!("{raw}native_reviewed_history: null\n"),
            format!("{raw}native_https_provider_catalog: null\n"),
            format!("{raw}native_https_provider_catalog: {{version: 1, providers: {{}}, retired_providers: [], retired_routes: [], retired_generations: []}}\n"),
            raw.replace("vendor/model", "vendor/other"),
        ] {
            crate::private_file::write_private_file(&path, bad.as_bytes()).unwrap();
            assert!(HeldCredentialReview::prepare(&f.home, route()).is_err());
        }
    }
    #[test]
    fn held_https_registered_credential_exact_loaded_model_and_single_sensitive_header() {
        use crate::reviewed_https::{
            remote_catalog, review_remote_change, review_remote_credential, save_remote_change_if,
            save_remote_credential_if, RemoteChange, RemoteCredentialChange,
        };
        let f = Fixture::new();
        let r = route();
        // Inactive registered metadata and actual explicit generated-pair
        // binding, not the historical bare-key fixture selected config.
        crate::private_file::write_private_file(
            &f.home.join("config.yaml"),
            b"model: local:fixture\n",
        )
        .unwrap();
        crate::private_file::write_private_file(&f.home.join(".env"), b"OTHER=synthetic\n")
            .unwrap();
        let change = review_remote_change(
            &f.home,
            remote_catalog(&f.home).unwrap(),
            RemoteChange::AddProvider {
                alias: "fixture".into(),
                base: r.base().into(),
                model: r.model().into(),
            },
        )
        .unwrap();
        save_remote_change_if(&f.home, change, || true).unwrap();
        let change = review_remote_change(
            &f.home,
            remote_catalog(&f.home).unwrap(),
            RemoteChange::AddModel {
                id: r.provider().into(),
                model: "vendor/other".into(),
            },
        )
        .unwrap();
        save_remote_change_if(&f.home, change, || true).unwrap();
        let change = review_remote_credential(
            &f.home,
            remote_catalog(&f.home).unwrap(),
            r.provider(),
            RemoteCredentialChange::BindOrReplace(SECRET.into()),
        )
        .unwrap();
        save_remote_credential_if(&f.home, change, || true).unwrap();
        let loaded: crate::GatewayConfig =
            serde_yaml::from_slice(&std::fs::read(f.home.join("config.yaml")).unwrap()).unwrap();
        let wrong_loaded = crate::GatewayConfig::default();
        assert!(HeldCredentialReview::prepare_registered_for_loaded(
            &f.home,
            remote_catalog(&f.home).unwrap(),
            route(),
            &wrong_loaded
        )
        .is_err());
        let review = || {
            HeldCredentialReview::prepare_registered_for_loaded(
                &f.home,
                remote_catalog(&f.home).unwrap(),
                route(),
                &loaded,
            )
            .unwrap()
        };
        let mut scope = review().approve_if(&f.home, &|| true).unwrap();
        let alternate =
            HeldHttpsRoute::from_supplied_metadata("fixture", r.base(), "vendor/other").unwrap();
        assert!(scope
            .take_authorization_header(&f.home, &alternate, &|| true)
            .is_err());
        assert!(scope
            .take_authorization_header(&f.home, &r, &|| true)
            .is_err()); // one-use even rejected
        let mut scope = review().approve_if(&f.home, &|| true).unwrap();
        assert!(!scope.text_excludes_bearer(SECRET));
        assert!(scope
            .take_authorization_header(&f.home, &r, &|| true)
            .unwrap()
            .is_sensitive());
        assert!(scope
            .take_authorization_header(&f.home, &r, &|| true)
            .is_err());
    }
}

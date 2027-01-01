//! Held explicit registered HTTPS ChatOnly policy metadata. Separate from
//! selected local model/Agent preference and executable llm_providers.
//! No actual provider dispatch or active UI. Per-turn exact review remains
//! mandatory; this persisted preference is not authority to send.
use super::{catalog::valid_generation, HeldHttpsRoute, PREFIX};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    ChatOnly,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Protocol {
    OpenaiChatCompletionsV1,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedHttpsChatChoice {
    version: u8,
    mode: Mode,
    protocol: Protocol,
    profile_binding: String,
    provider: String,
    route: String,
    model: String,
    base: String,
    generation: String,
    env_identity: String,
}
impl std::fmt::Debug for ReviewedHttpsChatChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReviewedHttpsChatChoice(<private metadata>)")
    }
}
fn digest_shape(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|d| {
        d.len() == 64
            && d.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}
impl ReviewedHttpsChatChoice {
    fn canonical_route(&self) -> Option<HeldHttpsRoute> {
        let route = HeldHttpsRoute::from_supplied_metadata(
            self.provider.strip_prefix(PREFIX)?,
            &self.base,
            &self.model,
        )?;
        (self.version == 1
            && self.mode == Mode::ChatOnly
            && self.protocol == Protocol::OpenaiChatCompletionsV1
            && self.route == format!("{}:{}", route.provider(), route.model())
            && valid_generation(&self.generation)
            && digest_shape(&self.profile_binding)
            && digest_shape(&self.env_identity))
        .then_some(route)
    }
}
/// Syntactic validation only. A stale, structurally valid choice must not
/// break the independent local model or silently authorize remote execution.
pub(crate) fn held_chat_choice_valid(config: &crate::GatewayConfig) -> bool {
    config
        .native_https_chat_choice
        .as_ref()
        .is_none_or(|choice| choice.canonical_route().is_some())
}

#[cfg(unix)]
mod unix {
    use super::super::{
        catalog::{select_registered_target, CredentialTarget},
        credential_management::bound_bearer,
        remote_catalog, RemoteCatalogSelection,
    };
    use super::*;
    use crate::{
        private_file::{
            held_https_env_identity, read_held_https_env, read_reviewed_profile_config,
            update_reviewed_profile_config_guarded, HttpsEnvIdentity, ProfileConfigRevision,
        },
        GatewayConfig,
    };
    use serde_yaml::Value;
    use sha2::{Digest, Sha256};
    use std::{
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };
    const FIELD: &str = "native_https_chat_choice";
    const TTL: Duration = Duration::from_secs(120);
    #[derive(Debug, PartialEq, Eq)]
    pub enum HttpsChatChoiceError {
        Unavailable,
        Changed,
        Uncertain,
    }
    impl HttpsChatChoiceError {
        pub fn message(&self) -> &'static str {
            match self{
            Self::Unavailable=>"Registered HTTPS ChatOnly choice unavailable; review credential binding and model.",
            Self::Changed=>"HTTPS provider, credential identity or settings changed. Review again.",
            Self::Uncertain=>"HTTPS choice may have been saved. Inspect private settings before retrying.",
        }
        }
    }
    /// Safe current registered literal metadata only; never credential,
    /// binding fingerprint, actual remote provider readiness or authorization.
    #[derive(Clone, PartialEq, Eq)]
    pub struct HttpsChatChoiceView {
        pub provider: String,
        pub model: String,
        pub base: String,
    }
    impl HttpsChatChoiceView {
        pub fn status(&self) -> &'static str {
            "Reviewed HTTPS ChatOnly choice only. No connection tested, no active remote selection. Every turn requires separate approval."
        }
    }
    #[derive(Clone, PartialEq, Eq)]
    pub enum HttpsChatChoiceStatus {
        Absent,
        Current(HttpsChatChoiceView),
        ReviewRequired,
    }
    fn key() -> Value {
        Value::String(FIELD.into())
    }
    fn document(raw: &[u8]) -> Result<(Value, GatewayConfig), HttpsChatChoiceError> {
        let value: Value =
            serde_yaml::from_slice(raw).map_err(|_| HttpsChatChoiceError::Unavailable)?;
        value
            .as_mapping()
            .ok_or(HttpsChatChoiceError::Unavailable)?;
        let config: GatewayConfig =
            serde_yaml::from_value(value.clone()).map_err(|_| HttpsChatChoiceError::Unavailable)?;
        crate::validate_config(&config).map_err(|_| HttpsChatChoiceError::Unavailable)?;
        Ok((value, config))
    }
    fn expected(
        target: &CredentialTarget,
        env: &HttpsEnvIdentity,
    ) -> Option<ReviewedHttpsChatChoice> {
        if target.revision.root_identity() != env.root_identity() {
            return None;
        }
        Some(ReviewedHttpsChatChoice {
            version: 1,
            mode: Mode::ChatOnly,
            protocol: Protocol::OpenaiChatCompletionsV1,
            profile_binding: target.revision.conversation_binding(&target.home),
            provider: target.route.provider().into(),
            route: format!("{}:{}", target.route.provider(), target.route.model()),
            model: target.route.model().into(),
            base: target.route.base().into(),
            generation: target.generation.clone(),
            env_identity: env.mode_scope_fingerprint(&target.home)?,
        })
    }
    fn view(target: &CredentialTarget) -> HttpsChatChoiceView {
        HttpsChatChoiceView {
            provider: target.route.provider().into(),
            model: target.route.model().into(),
            base: target.route.base().into(),
        }
    }
    /// Stat-only current exact saved metadata. Registered per-turn credential
    /// scope must independently verify actual key/marker after owner approval.
    pub(crate) fn choice_matches_target(
        home: &Path,
        target: &CredentialTarget,
        env: &HttpsEnvIdentity,
    ) -> bool {
        let Ok((Some(raw), revision)) = read_reviewed_profile_config(home) else {
            return false;
        };
        if revision != target.revision {
            return false;
        }
        let Ok((_, config)) = document(&raw) else {
            return false;
        };
        expected(target, env)
            .is_some_and(|choice| config.native_https_chat_choice.as_ref() == Some(&choice))
            && target.still_current(home)
            && held_https_env_identity(home).is_ok_and(|r| &r == env)
    }
    pub fn https_chat_choice_status(home: &Path) -> Option<HttpsChatChoiceStatus> {
        let (raw, revision) = read_reviewed_profile_config(home).ok()?;
        let Some(raw) = raw else {
            return read_reviewed_profile_config(home)
                .ok()
                .filter(|(_, r)| r == &revision)
                .map(|_| HttpsChatChoiceStatus::Absent);
        };
        let (value, config) = document(&raw).ok()?;
        let Some(choice) = config.native_https_chat_choice else {
            if !read_reviewed_profile_config(home).is_ok_and(|(_, r)| r == revision) {
                return None;
            }
            return Some(if value.get(FIELD).is_some() {
                HttpsChatChoiceStatus::ReviewRequired
            } else {
                HttpsChatChoiceStatus::Absent
            });
        };
        let current = (|| {
            let route = choice.canonical_route()?;
            let selected = remote_catalog(home).ok()?;
            let target = select_registered_target(home, selected, &route).ok()?;
            let env = held_https_env_identity(home).ok()?;
            (target.revision == revision && choice_matches_target(home, &target, &env))
                .then(|| view(&target))
        })();
        if !read_reviewed_profile_config(home).is_ok_and(|(_, r)| r == revision) {
            return None;
        }
        Some(
            current
                .map(HttpsChatChoiceStatus::Current)
                .unwrap_or(HttpsChatChoiceStatus::ReviewRequired),
        )
    }

    enum Change {
        Set {
            target: CredentialTarget,
            env: HttpsEnvIdentity,
            projection: HttpsChatChoiceView,
        },
        Clear {
            home: PathBuf,
            revision: ProfileConfigRevision,
        },
    }
    pub struct HttpsChatChoiceReview {
        change: Change,
        expires: Instant,
    }
    impl HttpsChatChoiceReview {
        fn current(&self, home: &Path) -> bool {
            if Instant::now() >= self.expires {
                return false;
            }
            let matches = match &self.change {
                Change::Set { target, env, .. } => {
                    target.still_current(home)
                        && held_https_env_identity(home).is_ok_and(|r| &r == env)
                }
                Change::Clear {
                    home: expected,
                    revision,
                } => {
                    home == expected
                        && read_reviewed_profile_config(home).is_ok_and(|(_, r)| &r == revision)
                }
            };
            matches && Instant::now() < self.expires
        }
        /// Set projection or explicit Clear action; stale private material is
        /// never shown. No key or config bytes leave the review.
        pub fn set_view(&self, home: &Path) -> Option<&HttpsChatChoiceView> {
            if !self.current(home) {
                return None;
            }
            match &self.change {
                Change::Set { projection, .. } => Some(projection),
                _ => None,
            }
        }
        pub fn is_clear(&self, home: &Path) -> bool {
            self.current(home) && matches!(&self.change, Change::Clear { .. })
        }
        fn revision(&self) -> &ProfileConfigRevision {
            match &self.change {
                Change::Set { target, .. } => &target.revision,
                Change::Clear { revision, .. } => revision,
            }
        }
    }
    pub fn review_https_chat_choice(
        home: &Path,
        selection: RemoteCatalogSelection,
        route: HeldHttpsRoute,
    ) -> Result<HttpsChatChoiceReview, HttpsChatChoiceError> {
        let target = select_registered_target(home, selection, &route)
            .map_err(|_| HttpsChatChoiceError::Changed)?;
        let env = held_https_env_identity(home).map_err(|_| HttpsChatChoiceError::Unavailable)?;
        if expected(&target, &env).is_none()
            || !target.still_current(home)
            || held_https_env_identity(home).map_err(|_| HttpsChatChoiceError::Changed)? != env
        {
            return Err(HttpsChatChoiceError::Changed);
        }
        let projection = view(&target);
        Ok(HttpsChatChoiceReview {
            change: Change::Set {
                target,
                env,
                projection,
            },
            expires: Instant::now() + TTL,
        })
    }
    /// Explicit Clear even when origin/credential/catalog stale or missing.
    /// No credential file read or selected route materialized.
    pub fn review_clear_https_chat_choice(
        home: &Path,
    ) -> Result<HttpsChatChoiceReview, HttpsChatChoiceError> {
        let (raw, revision) =
            read_reviewed_profile_config(home).map_err(|_| HttpsChatChoiceError::Unavailable)?;
        let (value, _) = document(raw.as_deref().ok_or(HttpsChatChoiceError::Unavailable)?)?;
        if value.get(FIELD).is_none() {
            return Err(HttpsChatChoiceError::Unavailable);
        }
        if !read_reviewed_profile_config(home).is_ok_and(|(_, r)| r == revision) {
            return Err(HttpsChatChoiceError::Changed);
        }
        Ok(HttpsChatChoiceReview {
            change: Change::Clear {
                home: home.into(),
                revision,
            },
            expires: Instant::now() + TTL,
        })
    }
    fn allowed(guard: &dyn Fn() -> bool) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(guard)).unwrap_or(false)
    }
    pub struct HttpsChatChoiceSaved {
        home: PathBuf,
        revision: ProfileConfigRevision,
        status: HttpsChatChoiceStatus,
    }
    impl HttpsChatChoiceSaved {
        pub fn still_current(&self, home: &Path) -> bool {
            home == self.home
                && read_reviewed_profile_config(home).is_ok_and(|(_, r)| r == self.revision)
                && https_chat_choice_status(home).as_ref() == Some(&self.status)
                && read_reviewed_profile_config(home).is_ok_and(|(_, r)| r == self.revision)
        }
    }
    /// One-use explicit trusted owner review. Only Set reads actual selected
    /// credential bytes after approval, verifies marker without exposing key,
    /// then atomically writes ONE private config preference. Local mode/model
    /// and executable providers remain byte-semantic unchanged. Shared lock
    /// and final source proof refuse cooperative config/env changes.
    pub fn save_https_chat_choice_if(
        home: &Path,
        review: HttpsChatChoiceReview,
        guard: impl Fn() -> bool,
    ) -> Result<HttpsChatChoiceSaved, HttpsChatChoiceError> {
        if !review.current(home) || !allowed(&guard) || !review.current(home) {
            return Err(HttpsChatChoiceError::Changed);
        }
        let proposed = match &review.change {
            Change::Set { target, env, .. } => {
                let (bytes, _) =
                    read_held_https_env(home, env).map_err(|_| HttpsChatChoiceError::Changed)?;
                if !bound_bearer(&bytes, target)
                    .map_err(|_| HttpsChatChoiceError::Unavailable)?
                    .is_some()
                {
                    return Err(HttpsChatChoiceError::Unavailable);
                }
                Some(expected(target, env).ok_or(HttpsChatChoiceError::Changed)?)
            }
            Change::Clear { .. } => None,
        };
        if !review.current(home) {
            return Err(HttpsChatChoiceError::Changed);
        }
        let published = std::cell::Cell::new(false);
        let expected_output = update_reviewed_profile_config_guarded(
            home,
            review.revision(),
            |raw| {
                let raw =
                    raw.ok_or_else(|| std::io::Error::other("Reviewed HTTPS choice unavailable"))?;
                let (mut value, _) = document(&raw)
                    .map_err(|_| std::io::Error::other("Reviewed HTTPS choice refused"))?;
                let mut original = value.clone();
                let map = value
                    .as_mapping_mut()
                    .ok_or_else(|| std::io::Error::other("Reviewed HTTPS choice refused"))?;
                if let Some(choice) = &proposed {
                    map.insert(
                        key(),
                        serde_yaml::to_value(choice)
                            .map_err(|_| std::io::Error::other("Reviewed HTTPS choice refused"))?,
                    );
                } else if map.remove(key()).is_none() {
                    return Err(std::io::Error::other("Reviewed HTTPS choice stale"));
                }
                let bytes = serde_yaml::to_string(&value)
                    .map_err(|_| std::io::Error::other("Reviewed HTTPS choice refused"))?
                    .into_bytes();
                let (mut actual, _) = document(&bytes)
                    .map_err(|_| std::io::Error::other("Reviewed HTTPS choice refused"))?;
                original
                    .as_mapping_mut()
                    .ok_or_else(|| std::io::Error::other("Reviewed HTTPS choice refused"))?
                    .remove(key());
                actual
                    .as_mapping_mut()
                    .ok_or_else(|| std::io::Error::other("Reviewed HTTPS choice refused"))?
                    .remove(key());
                if original != actual {
                    return Err(std::io::Error::other(
                        "Reviewed HTTPS choice changed unrelated config",
                    ));
                }
                let digest: [u8; 32] = Sha256::digest(&bytes).into();
                Ok((Some(bytes), digest))
            },
            &|| review.current(home) && allowed(&guard) && review.current(home),
            &|_, _| published.set(true),
        )
        .map_err(|_| {
            if published.get() {
                HttpsChatChoiceError::Uncertain
            } else {
                HttpsChatChoiceError::Changed
            }
        })?;
        let (raw, revision) =
            read_reviewed_profile_config(home).map_err(|_| HttpsChatChoiceError::Uncertain)?;
        if raw.is_none_or(|b| <[u8; 32]>::from(Sha256::digest(b)) != expected_output) {
            return Err(HttpsChatChoiceError::Uncertain);
        }
        let observed = https_chat_choice_status(home).ok_or(HttpsChatChoiceError::Uncertain)?;
        let matches = match &review.change {
            Change::Set { projection, .. } => {
                observed == HttpsChatChoiceStatus::Current(projection.clone())
            }
            Change::Clear { .. } => observed == HttpsChatChoiceStatus::Absent,
        };
        if !matches || !read_reviewed_profile_config(home).is_ok_and(|(_, r)| r == revision) {
            return Err(HttpsChatChoiceError::Uncertain);
        }
        Ok(HttpsChatChoiceSaved {
            home: home.into(),
            revision,
            status: observed,
        })
    }
}
#[cfg(unix)]
pub(crate) use unix::choice_matches_target;
#[cfg(unix)]
pub use unix::{
    https_chat_choice_status, review_clear_https_chat_choice, review_https_chat_choice,
    save_https_chat_choice_if, HttpsChatChoiceError, HttpsChatChoiceReview, HttpsChatChoiceSaved,
    HttpsChatChoiceStatus, HttpsChatChoiceView,
};

#[cfg(all(test, unix))]
mod tests {
    use super::super::{
        remote_catalog, review_remote_change, review_remote_credential, save_remote_change_if,
        save_remote_credential_if, HeldCredentialReview, RemoteChange, RemoteCredentialChange,
    };
    use super::*;
    use std::{
        os::unix::fs::{symlink, PermissionsExt},
        path::PathBuf,
    };
    const FIRST: &str = "SYNTHETIC_ONLY_mode_fixture_one";
    const SECOND: &str = "SYNTHETIC_ONLY_mode_fixture_two";
    const ID: &str = "nero-managed-https-fixture";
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
        fn new(bind: bool) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().canonicalize().unwrap();
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
            crate::private_file::write_private_file(&home.join("config.yaml"),b"model: 'local:fixture-model'\nllm_providers:\n  local: {base_url: 'http://127.0.0.1:11434/v1'}\nunknown_future: {keep: true}\n").unwrap();
            let f = Self { _temp: temp, home };
            f.catalog(RemoteChange::AddProvider {
                alias: "fixture".into(),
                base: route().base().into(),
                model: route().model().into(),
            });
            if bind {
                f.bind(FIRST);
            }
            f
        }
        fn raw(&self) -> Vec<u8> {
            std::fs::read(self.home.join("config.yaml")).unwrap()
        }
        fn loaded(&self) -> crate::GatewayConfig {
            serde_yaml::from_slice(&self.raw()).unwrap()
        }
        fn catalog(&self, change: RemoteChange) {
            let review =
                review_remote_change(&self.home, remote_catalog(&self.home).unwrap(), change)
                    .unwrap();
            save_remote_change_if(&self.home, review, || true).unwrap();
        }
        fn bind(&self, secret: &str) {
            let review = review_remote_credential(
                &self.home,
                remote_catalog(&self.home).unwrap(),
                ID,
                RemoteCredentialChange::BindOrReplace(secret.into()),
            )
            .unwrap();
            save_remote_credential_if(&self.home, review, || true).unwrap();
        }
        fn review(&self) -> HttpsChatChoiceReview {
            review_https_chat_choice(&self.home, remote_catalog(&self.home).unwrap(), route())
                .unwrap()
        }
        fn set(&self) {
            let review = self.review();
            assert!(save_https_chat_choice_if(&self.home, review, || true)
                .unwrap()
                .still_current(&self.home));
        }
        fn prepare(&self) -> Result<HeldCredentialReview, super::super::HeldCredentialError> {
            HeldCredentialReview::prepare_reviewed_mode_for_loaded(
                &self.home,
                remote_catalog(&self.home).unwrap(),
                route(),
                &self.loaded(),
            )
        }
    }
    #[test]
    fn held_https_chat_choice_exact_review_marker_and_local_mode_unchanged() {
        let f = Fixture::new(true);
        // Preserve an actual existing explicitly reviewed local AgentDefault,
        // not merely an unconfigured default bool.
        use crate::local_model_setup::{
            conversation_mode_status, review_conversation_default, save, ConversationChoice,
            ConversationMode,
        };
        save(
            &f.home,
            review_conversation_default(&f.home, ConversationChoice::AgentDefault).unwrap(),
        )
        .unwrap();
        assert_eq!(
            conversation_mode_status(&f.home),
            Some(ConversationMode::AgentDefault)
        );
        let raw = f.raw();
        let env = std::fs::read(f.home.join(".env")).unwrap();
        assert!(matches!(
            https_chat_choice_status(&f.home),
            Some(HttpsChatChoiceStatus::Absent)
        ));
        assert!(f.prepare().is_err());
        let review = f.review();
        let view = review.set_view(&f.home).unwrap();
        assert_eq!(view.provider, ID);
        assert_eq!(view.model, "vendor/model");
        assert!(!view.status().contains(FIRST));
        assert_eq!(f.raw(), raw);
        let saved = save_https_chat_choice_if(&f.home, review, || true).unwrap();
        assert!(saved.still_current(&f.home));
        assert!(matches!(
            https_chat_choice_status(&f.home),
            Some(HttpsChatChoiceStatus::Current(_))
        ));
        assert!(f.prepare().is_ok());
        let cfg = f.loaded();
        assert_eq!(cfg.model.as_deref(), Some("local:fixture-model"));
        assert!(cfg.native_reviewed_agent);
        assert!(cfg.native_conversation_default.is_some() && !cfg.llm_providers.contains_key(ID));
        assert_eq!(
            conversation_mode_status(&f.home),
            Some(ConversationMode::AgentDefault)
        );
        assert!(crate::validate_config(&cfg).is_ok());
        let mut selected = cfg.clone();
        selected.model = Some(format!("{ID}:vendor/model"));
        assert!(crate::validate_config(&selected).is_err());
        let mut observed: serde_yaml::Value = serde_yaml::from_slice(&f.raw()).unwrap();
        observed
            .as_mapping_mut()
            .unwrap()
            .remove(serde_yaml::Value::String("native_https_chat_choice".into()));
        assert_eq!(
            observed,
            serde_yaml::from_slice::<serde_yaml::Value>(&raw).unwrap()
        );
        assert_eq!(std::fs::read(f.home.join(".env")).unwrap(), env);
        let cfg_text = String::from_utf8(f.raw()).unwrap();
        assert!(!cfg_text.contains(FIRST));
    }
    #[test]
    fn held_https_chat_choice_credential_rotation_and_foreign_copy_require_review_clear_stale() {
        let f = Fixture::new(true);
        f.set();
        f.bind(SECOND);
        assert!(matches!(
            https_chat_choice_status(&f.home),
            Some(HttpsChatChoiceStatus::ReviewRequired)
        ));
        assert!(f.prepare().is_err());
        f.set();
        assert!(f.prepare().is_ok());
        let other = Fixture::new(false);
        for name in ["config.yaml", ".env"] {
            crate::private_file::write_private_file(
                &other.home.join(name),
                &std::fs::read(f.home.join(name)).unwrap(),
            )
            .unwrap();
        }
        assert!(matches!(
            https_chat_choice_status(&other.home),
            Some(HttpsChatChoiceStatus::ReviewRequired)
        ));
        assert!(other.prepare().is_err());
        let path = f.home.join(".env");
        let raw = std::fs::read(&path).unwrap();
        crate::private_file::write_private_file(&path, &raw).unwrap();
        assert!(matches!(
            https_chat_choice_status(&f.home),
            Some(HttpsChatChoiceStatus::ReviewRequired)
        ));
        // Explicit Clear still works when credential unavailable/unsafe.
        std::fs::remove_file(&path).unwrap();
        symlink(other.home.join(".env"), &path).unwrap();
        let review = review_clear_https_chat_choice(&f.home).unwrap();
        assert!(review.is_clear(&f.home));
        save_https_chat_choice_if(&f.home, review, || true).unwrap();
        assert!(matches!(
            https_chat_choice_status(&f.home),
            Some(HttpsChatChoiceStatus::Absent)
        ));
        assert_eq!(f.loaded().model.as_deref(), Some("local:fixture-model"));
    }
    #[test]
    fn held_https_chat_choice_stat_only_pending_invalid_binding_stale_and_final_veto() {
        let f = Fixture::new(false);
        crate::private_file::write_private_file(
            &f.home.join(".env"),
            format!("{}={FIRST}\n", route().credential_ref()).as_bytes(),
        )
        .unwrap();
        let raw = f.raw();
        let review = f.review();
        assert!(review.set_view(&f.home).is_some()); // metadata only; no credential parse before approval
        assert!(save_https_chat_choice_if(&f.home, review, || true).is_err());
        assert_eq!(f.raw(), raw);
        crate::private_file::write_private_file(&f.home.join(".env"), b"OTHER=synthetic\n")
            .unwrap();
        f.bind(FIRST);
        let foreign = Fixture::new(true);
        let raw = f.raw();
        assert!(save_https_chat_choice_if(&foreign.home, f.review(), || true).is_err());
        let guard_calls = std::cell::Cell::new(0);
        assert!(save_https_chat_choice_if(&f.home, f.review(), || {
            let n = guard_calls.get() + 1;
            guard_calls.set(n);
            n == 1
        })
        .is_err());
        assert_eq!(f.raw(), raw);
        let review = f.review();
        crate::private_file::write_private_file(&f.home.join("config.yaml"), &raw).unwrap();
        assert!(save_https_chat_choice_if(&f.home, review, || true).is_err());
        let review = f.review();
        let path = f.home.join(".env");
        let bytes = std::fs::read(&path).unwrap();
        crate::private_file::write_private_file(&path, &bytes).unwrap();
        assert!(save_https_chat_choice_if(&f.home, review, || true).is_err());
        assert_eq!(f.raw(), raw);
        assert!(matches!(
            https_chat_choice_status(&f.home),
            Some(HttpsChatChoiceStatus::Absent)
        ));
    }
}

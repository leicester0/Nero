//! Held persistent HTTPS catalog metadata. Deliberately separate from
//! executable llm_providers. No remote selection, key lookup/write or network.
//! Credential binding must prove exact profile, canonical origin and current
//! generation before future activation; endpoint changes rotate generation.
use super::{safe_model, HeldHttpsRoute, PREFIX};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
const MAX_PROVIDERS: usize = 16;
const MAX_MODELS: usize = 16;
const MAX_ROUTES: usize = 32;
const MAX_RETIRED: usize = 128;

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteRecord {
    base: String,
    models: Vec<String>,
    generation: String,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeHttpsCatalog {
    version: u8,
    providers: BTreeMap<String, RemoteRecord>,
    retired_providers: BTreeSet<String>,
    retired_routes: BTreeSet<String>,
    retired_generations: BTreeSet<String>,
}
impl std::fmt::Debug for NativeHttpsCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NativeHttpsCatalog(<private metadata>)")
    }
}
impl Default for NativeHttpsCatalog {
    fn default() -> Self {
        Self {
            version: 1,
            providers: BTreeMap::new(),
            retired_providers: BTreeSet::new(),
            retired_routes: BTreeSet::new(),
            retired_generations: BTreeSet::new(),
        }
    }
}
fn route(id: &str, base: &str, model: &str) -> Option<HeldHttpsRoute> {
    HeldHttpsRoute::from_supplied_metadata(id.strip_prefix(PREFIX)?, base, model)
}
fn valid_id(id: &str) -> bool {
    route(id, "https://api.nero-fixture.example.com/v1", "model").is_some()
}
pub(super) fn valid_generation(s: &str) -> bool {
    s.len() == 36
        && s.as_bytes()[14] == b'4'
        && matches!(s.as_bytes()[19], b'8' | b'9' | b'a' | b'b')
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_digit() || matches!(b, b'a'..=b'f')
            }
        })
}

pub(crate) fn held_catalog_valid(config: &crate::GatewayConfig) -> bool {
    let Some(c) = config.native_https_provider_catalog.as_ref() else {
        return true;
    };
    if c.version != 1
        || c.providers.len() > MAX_PROVIDERS
        || c.retired_providers.len() > MAX_RETIRED
        || c.retired_routes.len() > MAX_RETIRED
        || c.retired_generations.len() > MAX_RETIRED
        || c.retired_generations.iter().any(|g| !valid_generation(g))
        || c.providers.values().map(|r| r.models.len()).sum::<usize>() > MAX_ROUTES
    {
        return false;
    }
    let mut generations = BTreeSet::new();
    for (id, r) in &c.providers {
        if !valid_id(id)
            || c.retired_providers.contains(id)
            || !valid_generation(&r.generation)
            || c.retired_generations.contains(&r.generation)
            || !generations.insert(&r.generation)
            || r.models.is_empty()
            || r.models.len() > MAX_MODELS
        {
            return false;
        }
        if r.models.iter().enumerate().any(|(i, m)| {
            route(id, &r.base, m).is_none()
                || r.models[..i].contains(m)
                || c.retired_routes.contains(&format!("{id}:{m}"))
        }) {
            return false;
        }
    }
    c.retired_providers
        .iter()
        .all(|id| valid_id(id) && !c.providers.contains_key(id))
        && c.retired_routes.iter().all(|r| {
            r.split_once(':')
                .is_some_and(|(id, model)| valid_id(id) && safe_model(model))
        })
}

#[cfg(unix)]
mod unix {
    use super::*;
    use crate::{private_file::ProfileConfigRevision, GatewayConfig};
    use serde_yaml::{Mapping, Value};
    use std::{
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };
    const FIELD: &str = "native_https_provider_catalog";
    const TTL: Duration = Duration::from_secs(120);

    #[derive(Clone, PartialEq, Eq, Debug)]
    pub enum RemoteSetupError {
        Invalid,
        Unavailable,
        Incompatible,
        Changed,
        Uncertain,
    }
    impl RemoteSetupError {
        pub fn message(&self) -> &'static str {
            match self {
                Self::Invalid => {
                    "Use a new safe HTTPS provider alias, canonical HTTPS endpoint and model ID."
                }
                Self::Unavailable => "Selected private HTTPS provider metadata is unavailable.",
                Self::Incompatible => {
                    "The HTTPS metadata is invalid, referenced or not editable. No change saved."
                }
                Self::Changed => "HTTPS provider metadata changed. Review again before saving.",
                Self::Uncertain => {
                    "HTTPS metadata may have been published. Inspect settings before retrying."
                }
            }
        }
    }
    /// Safe literal configured metadata only. No verified key, connected
    /// status, eligibility, provider/account entitlement or execution.
    #[derive(Clone, PartialEq, Eq)]
    pub struct RemoteProviderView {
        pub id: String,
        pub base: String,
        pub models: Vec<String>,
        pub credential_reference: String,
    }
    impl RemoteProviderView {
        pub fn status(&self) -> &'static str {
            "Configured metadata only. Credential not verified; remote execution unavailable."
        }
    }
    pub enum RemoteChange {
        AddProvider {
            alias: String,
            base: String,
            model: String,
        },
        EditEndpoint {
            id: String,
            base: String,
        },
        AddModel {
            id: String,
            model: String,
        },
        RenameModel {
            id: String,
            old: String,
            new: String,
        },
        RemoveModel {
            id: String,
            model: String,
        },
        RemoveProvider {
            id: String,
        },
    }
    impl RemoteChange {
        fn id(&self) -> String {
            match self {
                Self::AddProvider { alias, .. } => format!("{PREFIX}{alias}"),
                Self::EditEndpoint { id, .. }
                | Self::AddModel { id, .. }
                | Self::RenameModel { id, .. }
                | Self::RemoveModel { id, .. }
                | Self::RemoveProvider { id } => id.clone(),
            }
        }
    }
    fn key(s: &str) -> Value {
        Value::String(s.into())
    }
    fn document(raw: Option<&[u8]>) -> Result<(Value, GatewayConfig), RemoteSetupError> {
        let value = match raw {
            Some(b) => serde_yaml::from_slice(b).map_err(|_| RemoteSetupError::Incompatible)?,
            None => Value::Mapping(Mapping::new()),
        };
        let map = value.as_mapping().ok_or(RemoteSetupError::Incompatible)?;
        if map.get(key(FIELD)).is_some_and(Value::is_null) {
            return Err(RemoteSetupError::Incompatible);
        }
        let cfg: GatewayConfig =
            serde_yaml::from_value(value.clone()).map_err(|_| RemoteSetupError::Incompatible)?;
        crate::validate_config(&cfg).map_err(|_| RemoteSetupError::Incompatible)?;
        Ok((value, cfg))
    }
    fn views(
        cfg: &GatewayConfig,
        value: &Value,
    ) -> Result<Vec<RemoteProviderView>, RemoteSetupError> {
        let mut credentials = Vec::new();
        let mut budget = 20_000;
        crate::local_model_setup::credentials_in_config(
            value,
            false,
            &mut credentials,
            &mut budget,
        )
        .map_err(|_| RemoteSetupError::Incompatible)?;
        let safe = |label: &str| {
            !credentials
                .iter()
                .any(|secret| label == *secret || (secret.len() >= 4 && label.contains(*secret)))
        };
        let mut result = Vec::new();
        if let Some(c) = &cfg.native_https_provider_catalog {
            for (id, r) in &c.providers {
                let first = r.models.first().ok_or(RemoteSetupError::Incompatible)?;
                let selected = route(id, &r.base, first).ok_or(RemoteSetupError::Incompatible)?;
                if !safe(id)
                    || !safe(&r.base)
                    || !safe(selected.credential_ref())
                    || r.models.iter().any(|m| !safe(m))
                {
                    return Err(RemoteSetupError::Incompatible);
                }
                result.push(RemoteProviderView {
                    id: id.clone(),
                    base: r.base.clone(),
                    models: r.models.clone(),
                    credential_reference: selected.credential_ref().into(),
                });
            }
        }
        Ok(result)
    }
    fn referenced(value: &Value, id: &str, model: Option<&str>) -> Result<bool, RemoteSetupError> {
        let mut value = value.clone();
        value
            .as_mapping_mut()
            .ok_or(RemoteSetupError::Incompatible)?
            .remove(key(FIELD));
        crate::provider_model_setup::referenced(&value, id, model)
            .map_err(|_| RemoteSetupError::Incompatible)
    }
    fn build(
        raw: Option<&[u8]>,
        change: &RemoteChange,
        generation: &str,
    ) -> Result<(Vec<u8>, Vec<RemoteProviderView>, Vec<RemoteProviderView>), RemoteSetupError> {
        let (mut value, cfg) = document(raw)?;
        let before = views(&cfg, &value)?;
        let mut catalog = cfg
            .native_https_provider_catalog
            .clone()
            .unwrap_or_default();
        let id = change.id();
        if !valid_id(&id) || !valid_generation(generation) {
            return Err(RemoteSetupError::Invalid);
        }
        match change {
            RemoteChange::AddProvider { base, model, .. } => {
                if catalog.providers.contains_key(&id)
                    || catalog.retired_providers.contains(&id)
                    || catalog.retired_routes.contains(&format!("{id}:{model}"))
                    || referenced(&value, &id, None)?
                    || route(&id, base, model).is_none()
                {
                    return Err(RemoteSetupError::Incompatible);
                }
                catalog.providers.insert(
                    id.clone(),
                    RemoteRecord {
                        base: base.clone(),
                        models: vec![model.clone()],
                        generation: generation.into(),
                    },
                );
            }
            RemoteChange::EditEndpoint { base, .. } => {
                if referenced(&value, &id, None)? {
                    return Err(RemoteSetupError::Incompatible);
                }
                let r = catalog
                    .providers
                    .get_mut(&id)
                    .ok_or(RemoteSetupError::Incompatible)?;
                if &r.base == base
                    || r.models.iter().any(|m| route(&id, base, m).is_none())
                    || r.generation == generation
                {
                    return Err(RemoteSetupError::Incompatible);
                }
                catalog.retired_generations.insert(r.generation.clone());
                r.base = base.clone();
                r.generation = generation.into();
            }
            RemoteChange::AddModel { model, .. } => {
                let r = catalog
                    .providers
                    .get_mut(&id)
                    .ok_or(RemoteSetupError::Incompatible)?;
                if route(&id, &r.base, model).is_none()
                    || r.models.contains(model)
                    || catalog.retired_routes.contains(&format!("{id}:{model}"))
                {
                    return Err(RemoteSetupError::Incompatible);
                }
                r.models.push(model.clone());
            }
            RemoteChange::RenameModel { old, new, .. } => {
                if referenced(&value, &id, Some(old))? {
                    return Err(RemoteSetupError::Incompatible);
                }
                let r = catalog
                    .providers
                    .get_mut(&id)
                    .ok_or(RemoteSetupError::Incompatible)?;
                if route(&id, &r.base, new).is_none()
                    || r.models.contains(new)
                    || catalog.retired_routes.contains(&format!("{id}:{new}"))
                {
                    return Err(RemoteSetupError::Incompatible);
                }
                let position = r
                    .models
                    .iter()
                    .position(|m| m == old)
                    .ok_or(RemoteSetupError::Incompatible)?;
                r.models[position] = new.clone();
                catalog.retired_routes.insert(format!("{id}:{old}"));
            }
            RemoteChange::RemoveModel { model, .. } => {
                if referenced(&value, &id, Some(model))? {
                    return Err(RemoteSetupError::Incompatible);
                }
                let r = catalog
                    .providers
                    .get_mut(&id)
                    .ok_or(RemoteSetupError::Incompatible)?;
                if r.models.len() <= 1 {
                    return Err(RemoteSetupError::Incompatible);
                }
                let position = r
                    .models
                    .iter()
                    .position(|m| m == model)
                    .ok_or(RemoteSetupError::Incompatible)?;
                r.models.remove(position);
                catalog.retired_routes.insert(format!("{id}:{model}"));
            }
            RemoteChange::RemoveProvider { .. } => {
                if referenced(&value, &id, None)? {
                    return Err(RemoteSetupError::Incompatible);
                }
                let r = catalog
                    .providers
                    .remove(&id)
                    .ok_or(RemoteSetupError::Incompatible)?;
                catalog.retired_generations.insert(r.generation);
                for m in r.models {
                    catalog.retired_routes.insert(format!("{id}:{m}"));
                }
                catalog.retired_providers.insert(id);
            }
        }
        value
            .as_mapping_mut()
            .ok_or(RemoteSetupError::Incompatible)?
            .insert(
                key(FIELD),
                serde_yaml::to_value(catalog).map_err(|_| RemoteSetupError::Incompatible)?,
            );
        let bytes = serde_yaml::to_string(&value)
            .map_err(|_| RemoteSetupError::Incompatible)?
            .into_bytes();
        if bytes.len() > 2 * 1024 * 1024 {
            return Err(RemoteSetupError::Incompatible);
        }
        let (after_value, after_cfg) = document(Some(&bytes))?;
        // Only this inactive metadata changes, including unknown YAML keys
        // and the exact existing selected mode/provider/local catalog.
        let mut original = match raw {
            Some(b) => {
                serde_yaml::from_slice::<Value>(b).map_err(|_| RemoteSetupError::Incompatible)?
            }
            None => Value::Mapping(Mapping::new()),
        };
        let mut changed = after_value.clone();
        original
            .as_mapping_mut()
            .ok_or(RemoteSetupError::Incompatible)?
            .remove(key(FIELD));
        changed
            .as_mapping_mut()
            .ok_or(RemoteSetupError::Incompatible)?
            .remove(key(FIELD));
        if original != changed {
            return Err(RemoteSetupError::Incompatible);
        }
        let after = views(&after_cfg, &after_value)?;
        Ok((bytes, before, after))
    }
    pub struct RemoteCatalogSelection {
        home: PathBuf,
        revision: ProfileConfigRevision,
        entries: Vec<RemoteProviderView>,
        expires: Instant,
    }
    impl RemoteCatalogSelection {
        pub fn still_current(&self, home: &Path) -> bool {
            home == self.home
                && Instant::now() < self.expires
                && crate::private_file::read_reviewed_profile_config(home)
                    .is_ok_and(|(_, r)| r == self.revision)
                && Instant::now() < self.expires
        }
        pub fn entries(&self, home: &Path) -> Option<&[RemoteProviderView]> {
            self.still_current(home).then_some(&self.entries)
        }
    }
    pub fn remote_catalog(home: &Path) -> Result<RemoteCatalogSelection, RemoteSetupError> {
        let (raw, revision) = crate::private_file::read_reviewed_profile_config(home)
            .map_err(|_| RemoteSetupError::Unavailable)?;
        let (value, cfg) = document(raw.as_deref())?;
        let entries = views(&cfg, &value)?;
        if !crate::private_file::read_reviewed_profile_config(home)
            .is_ok_and(|(_, r)| r == revision)
        {
            return Err(RemoteSetupError::Changed);
        }
        Ok(RemoteCatalogSelection {
            home: home.into(),
            revision,
            entries,
            expires: Instant::now() + TTL,
        })
    }
    /// Internal exact provider-level credential target, selected from the
    /// same current opaque catalog. No key, marker, or generic ID lookup.
    pub(crate) struct CredentialTarget {
        pub(crate) home: PathBuf,
        pub(crate) revision: ProfileConfigRevision,
        pub(crate) route: HeldHttpsRoute,
        pub(crate) generation: String,
    }
    impl CredentialTarget {
        pub(crate) fn still_current(&self, home: &Path) -> bool {
            home == self.home
                && crate::private_file::read_reviewed_profile_config(home)
                    .is_ok_and(|(_, r)| r == self.revision)
        }
    }
    pub(crate) fn select_credential_target(
        home: &Path,
        selection: RemoteCatalogSelection,
        id: &str,
    ) -> Result<CredentialTarget, RemoteSetupError> {
        if !selection.still_current(home) || !selection.entries.iter().any(|v| v.id == id) {
            return Err(RemoteSetupError::Changed);
        }
        let (raw, revision) = crate::private_file::read_reviewed_profile_config(home)
            .map_err(|_| RemoteSetupError::Changed)?;
        if revision != selection.revision {
            return Err(RemoteSetupError::Changed);
        }
        let (value, cfg) = document(raw.as_deref())?;
        if views(&cfg, &value)? != selection.entries {
            return Err(RemoteSetupError::Changed);
        }
        let catalog = cfg
            .native_https_provider_catalog
            .as_ref()
            .ok_or(RemoteSetupError::Incompatible)?;
        let record = catalog
            .providers
            .get(id)
            .ok_or(RemoteSetupError::Incompatible)?;
        let model = record
            .models
            .first()
            .ok_or(RemoteSetupError::Incompatible)?;
        let selected = route(id, &record.base, model).ok_or(RemoteSetupError::Incompatible)?;
        if !selection.still_current(home) {
            return Err(RemoteSetupError::Changed);
        }
        Ok(CredentialTarget {
            home: home.into(),
            revision,
            route: selected,
            generation: record.generation.clone(),
        })
    }
    /// Exact registered *model* choice, unlike credential provisioning
    /// which is provider-wide. A model absent/retired from selection, or
    /// supplied endpoint mismatch, cannot inherit the provider's binding.
    pub(crate) fn select_registered_target(
        home: &Path,
        selection: RemoteCatalogSelection,
        requested: &HeldHttpsRoute,
    ) -> Result<CredentialTarget, RemoteSetupError> {
        if !selection.entries(home).is_some_and(|rows| {
            rows.iter().any(|row| {
                row.id == requested.provider()
                    && row.base == requested.base()
                    && row.models.iter().any(|m| m == requested.model())
            })
        }) {
            return Err(RemoteSetupError::Changed);
        }
        let mut target = select_credential_target(home, selection, requested.provider())?;
        if target.route.base() != requested.base()
            || target.route.credential_ref() != requested.credential_ref()
            || !target.still_current(home)
        {
            return Err(RemoteSetupError::Changed);
        }
        target.route = requested.clone();
        Ok(target)
    }
    impl CredentialTarget {
        pub(crate) fn matches_loaded(&self, home: &Path, loaded: &GatewayConfig) -> bool {
            if home != self.home {
                return false;
            }
            let Ok((Some(raw), revision)) = crate::private_file::read_reviewed_profile_config(home)
            else {
                return false;
            };
            revision == self.revision
                && serde_yaml::from_slice::<GatewayConfig>(&raw).is_ok_and(|cfg| &cfg == loaded)
                && self.still_current(home)
        }
    }
    pub struct RemoteCatalogReview {
        home: PathBuf,
        revision: ProfileConfigRevision,
        change: RemoteChange,
        generation: String,
        before: Vec<RemoteProviderView>,
        after: Vec<RemoteProviderView>,
        expires: Instant,
    }
    impl RemoteCatalogReview {
        pub fn still_current(&self, home: &Path) -> bool {
            home == self.home
                && Instant::now() < self.expires
                && crate::private_file::read_reviewed_profile_config(home)
                    .is_ok_and(|(_, r)| r == self.revision)
                && Instant::now() < self.expires
        }
        pub fn before_after(
            &self,
            home: &Path,
        ) -> Option<(&[RemoteProviderView], &[RemoteProviderView])> {
            self.still_current(home)
                .then_some((&self.before, &self.after))
        }
    }
    pub fn review_remote_change(
        home: &Path,
        selection: RemoteCatalogSelection,
        change: RemoteChange,
    ) -> Result<RemoteCatalogReview, RemoteSetupError> {
        if !selection.still_current(home) {
            return Err(RemoteSetupError::Changed);
        }
        let (raw, revision) = crate::private_file::read_reviewed_profile_config(home)
            .map_err(|_| RemoteSetupError::Changed)?;
        if revision != selection.revision {
            return Err(RemoteSetupError::Changed);
        }
        let generation = uuid::Uuid::new_v4().to_string();
        let (_, before, after) = build(raw.as_deref(), &change, &generation)?;
        if before != selection.entries || !selection.still_current(home) {
            return Err(RemoteSetupError::Changed);
        }
        Ok(RemoteCatalogReview {
            home: home.into(),
            revision,
            change,
            generation,
            before,
            after,
            expires: Instant::now() + TTL,
        })
    }
    pub struct RemoteCatalogSaved {
        home: PathBuf,
        revision: ProfileConfigRevision,
    }
    impl RemoteCatalogSaved {
        pub fn still_current(&self, home: &Path) -> bool {
            home == self.home
                && crate::private_file::read_reviewed_profile_config(home)
                    .is_ok_and(|(_, r)| r == self.revision)
        }
    }
    pub fn save_remote_change_if(
        home: &Path,
        review: RemoteCatalogReview,
        guard: impl Fn() -> bool,
    ) -> Result<RemoteCatalogSaved, RemoteSetupError> {
        use sha2::{Digest, Sha256};
        if !review.still_current(home) {
            return Err(RemoteSetupError::Changed);
        }
        let published = std::cell::Cell::new(false);
        let expected = crate::private_file::update_reviewed_profile_config_guarded(
            home,
            &review.revision,
            |raw| {
                let (bytes, before, after) =
                    build(raw.as_deref(), &review.change, &review.generation)
                        .map_err(|_| std::io::Error::other("Reviewed HTTPS metadata refused"))?;
                if before != review.before
                    || after != review.after
                    || Instant::now() >= review.expires
                {
                    return Err(std::io::Error::other("Reviewed HTTPS metadata stale"));
                }
                let digest: [u8; 32] = Sha256::digest(&bytes).into();
                Ok((Some(bytes), digest))
            },
            &|| {
                Instant::now() < review.expires
                    && std::panic::catch_unwind(std::panic::AssertUnwindSafe(&guard))
                        .unwrap_or(false)
                    && Instant::now() < review.expires
            },
            &|_, _| published.set(true),
        )
        .map_err(|_| {
            if published.get() {
                RemoteSetupError::Uncertain
            } else {
                RemoteSetupError::Changed
            }
        })?;
        let (raw, revision) = crate::private_file::read_reviewed_profile_config(home)
            .map_err(|_| RemoteSetupError::Uncertain)?;
        if raw.is_none_or(|b| <[u8; 32]>::from(Sha256::digest(b)) != expected) {
            return Err(RemoteSetupError::Uncertain);
        }
        Ok(RemoteCatalogSaved {
            home: home.into(),
            revision,
        })
    }
}
#[cfg(unix)]
pub use unix::{
    remote_catalog, review_remote_change, save_remote_change_if, RemoteCatalogReview,
    RemoteCatalogSaved, RemoteCatalogSelection, RemoteChange, RemoteProviderView, RemoteSetupError,
};
#[cfg(unix)]
pub(crate) use unix::{select_credential_target, select_registered_target, CredentialTarget};

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_yaml::Value;
    use std::{os::unix::fs::PermissionsExt, path::PathBuf};
    const A: &str = "nero-managed-https-provider-a";
    const B: &str = "nero-managed-https-provider-b";
    const BASE: &str = "https://api.nero-fixture.example.com/v1";
    const BASE2: &str = "https://alternate.nero-fixture.example.com/v1";
    const LOCAL: &str = "local:fixture-model";
    struct Fixture {
        _temp: tempfile::TempDir,
        home: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().canonicalize().unwrap();
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
            crate::private_file::write_private_file(
                &home.join("config.yaml"),
                br#"model: 'local:fixture-model'
llm_providers:
  local:
    base_url: 'http://127.0.0.1:11434/v1'
    model: 'fixture-model'
  unrelated:
    base_url: 'https://outside.example.com/v1'
    api_key: 'SYNTHETIC_PRIVATE_CREDENTIAL'
unknown_future: {foo: [1, 2]}
"#,
            )
            .unwrap();
            // Deliberately invalid UTF-8 credential file. Metadata CRUD
            // never needs to inspect it; exact bytes remain untouched.
            crate::private_file::write_private_file(
                &home.join(".env"),
                b"\xff synthetic unrelated",
            )
            .unwrap();
            Self { _temp: temp, home }
        }
        fn raw(&self) -> Vec<u8> {
            std::fs::read(self.home.join("config.yaml")).unwrap()
        }
        fn config(&self) -> crate::GatewayConfig {
            serde_yaml::from_slice(&self.raw()).unwrap()
        }
        fn review(&self, c: RemoteChange) -> Result<RemoteCatalogReview, RemoteSetupError> {
            review_remote_change(&self.home, remote_catalog(&self.home)?, c)
        }
        fn save(&self, c: RemoteChange) {
            let review = self.review(c).unwrap();
            assert!(save_remote_change_if(&self.home, review, || true)
                .unwrap()
                .still_current(&self.home));
        }
        fn add(&self, alias: &str) {
            self.save(RemoteChange::AddProvider {
                alias: alias.into(),
                base: BASE.into(),
                model: "vendor/model".into(),
            });
        }
    }
    #[test]
    fn held_https_catalog_actual_crud_rotates_generation_and_preserves_local_selection() {
        let f = Fixture::new();
        let original: Value = serde_yaml::from_slice(&f.raw()).unwrap();
        let env = std::fs::read(f.home.join(".env")).unwrap();
        f.add("provider-a");
        f.add("provider-b");
        let first = f.config().native_https_provider_catalog.unwrap().providers[A]
            .generation
            .clone();
        f.save(RemoteChange::AddModel {
            id: A.into(),
            model: "vendor/other".into(),
        });
        f.save(RemoteChange::RenameModel {
            id: A.into(),
            old: "vendor/other".into(),
            new: "vendor/renamed".into(),
        });
        assert!(f
            .review(RemoteChange::AddModel {
                id: A.into(),
                model: "vendor/other".into()
            })
            .is_err());
        f.save(RemoteChange::EditEndpoint {
            id: A.into(),
            base: BASE2.into(),
        });
        let catalog = f.config().native_https_provider_catalog.unwrap();
        assert_ne!(catalog.providers[A].generation, first);
        assert!(catalog.retired_generations.contains(&first));
        let selection = remote_catalog(&f.home).unwrap();
        let views = selection.entries(&f.home).unwrap();
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].id, A);
        assert_eq!(views[1].id, B);
        assert_eq!(views[0].base, BASE2);
        assert_eq!(
            views[0].credential_reference,
            "NERO_MANAGED_HTTPS_PROVIDER_A_API_KEY"
        );
        assert_eq!(views[0].models, ["vendor/model", "vendor/renamed"]);
        assert!(views[0].status().contains("remote execution unavailable"));
        f.save(RemoteChange::RemoveModel {
            id: A.into(),
            model: "vendor/renamed".into(),
        });
        assert!(f
            .review(RemoteChange::RemoveModel {
                id: A.into(),
                model: "vendor/model".into()
            })
            .is_err());
        f.save(RemoteChange::RemoveProvider { id: A.into() });
        assert!(f
            .review(RemoteChange::AddProvider {
                alias: "provider-a".into(),
                base: BASE.into(),
                model: "vendor/model".into()
            })
            .is_err());
        let cfg = f.config();
        assert_eq!(cfg.model.as_deref(), Some(LOCAL));
        assert!(!cfg.llm_providers.contains_key(A));
        assert!(!cfg.llm_providers.contains_key(B));
        assert!(crate::validate_config(&cfg).is_ok());
        let mut unsafe_selected = cfg.clone();
        unsafe_selected.model = Some(format!("{B}:vendor/model"));
        assert!(crate::validate_config(&unsafe_selected).is_err());
        let mut raw: Value = serde_yaml::from_slice(&f.raw()).unwrap();
        raw.as_mapping_mut()
            .unwrap()
            .remove(Value::String("native_https_provider_catalog".into()));
        assert_eq!(raw, original);
        assert_eq!(std::fs::read(f.home.join(".env")).unwrap(), env);
        let candidates = crate::local_model_setup::configured_candidates(&f.raw()).unwrap();
        assert!(candidates.iter().any(|c| c.route == LOCAL));
        assert!(!candidates.iter().any(|c| c.route.starts_with(PREFIX)));
    }
    #[test]
    fn held_https_catalog_review_stale_foreign_final_veto_and_reference_denial() {
        let f = Fixture::new();
        let other = Fixture::new();
        f.add("provider-a");
        let change = || RemoteChange::AddModel {
            id: A.into(),
            model: "vendor/new".into(),
        };
        let original = f.raw();
        assert!(save_remote_change_if(&other.home, f.review(change()).unwrap(), || true).is_err());
        assert!(save_remote_change_if(&f.home, f.review(change()).unwrap(), || false).is_err());
        assert_eq!(f.raw(), original);
        let review = f.review(change()).unwrap();
        crate::private_file::write_private_file(&f.home.join("config.yaml"), &original).unwrap();
        assert!(save_remote_change_if(&f.home, review, || true).is_err());
        let raw = format!(
            "{}future_route: '{A}:vendor/model'\n",
            String::from_utf8(f.raw()).unwrap()
        );
        crate::private_file::write_private_file(&f.home.join("config.yaml"), raw.as_bytes())
            .unwrap();
        assert!(f
            .review(RemoteChange::EditEndpoint {
                id: A.into(),
                base: BASE2.into()
            })
            .is_err());
        assert!(f
            .review(RemoteChange::RemoveProvider { id: A.into() })
            .is_err());
        assert!(f
            .review(RemoteChange::RenameModel {
                id: A.into(),
                old: "vendor/model".into(),
                new: "vendor/new".into()
            })
            .is_err());
        assert_eq!(f.raw(), raw.as_bytes());
    }
    #[test]
    fn held_https_catalog_invalid_metadata_and_secret_label_fail_closed() {
        let f = Fixture::new();
        let original = f.raw();
        for (alias, base, model) in [
            ("provider-a", "https://127.0.0.1/v1", "model"),
            ("Provider-A", BASE, "model"),
            ("provider-a", BASE, "vendor/sk_live_synthetic"),
            ("provider-a", BASE, "SYNTHETIC_PRIVATE_CREDENTIAL"),
            ("provider-a", "https://api.nousresearch.com/v1", "model"),
        ] {
            assert!(f
                .review(RemoteChange::AddProvider {
                    alias: alias.into(),
                    base: base.into(),
                    model: model.into()
                })
                .is_err());
        }
        assert_eq!(f.raw(), original);
        f.add("provider-a");
        let mut value: Value = serde_yaml::from_slice(&f.raw()).unwrap();
        value["native_https_provider_catalog"]["providers"][A]["unknown"] =
            Value::String("refuse".into());
        crate::private_file::write_private_file(
            &f.home.join("config.yaml"),
            serde_yaml::to_string(&value).unwrap().as_bytes(),
        )
        .unwrap();
        assert!(remote_catalog(&f.home).is_err());
    }
}

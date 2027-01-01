//! Held owner-private local provider/model management. Real config routes,
//! not a discovered model catalog or new provider/credential authority.
//! The managed namespace is reserved for the reviewed native local runtime.
use crate::{GatewayConfig, LlmProviderConfig};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const PREFIX: &str = "nero-managed-local-";
const MAX_PROVIDERS: usize = 16;
const MAX_MODELS: usize = 16;
const MAX_ROUTES: usize = 32;
const MAX_RETIRED: usize = 128;
const TTL: Duration = Duration::from_secs(120);

/// The generic/runtime-routed legacy provider constructors must fail closed
/// for this namespace, including removed aliases. Reviewed native local
/// host is the only actual supported agent execution surface.
pub fn managed_local_namespace(id: &str) -> bool {
    id.to_ascii_lowercase().starts_with(PREFIX)
}
/// Both managed namespaces are fenced from legacy generic dispatch.
pub fn managed_provider_namespace(id:&str)->bool{
    managed_local_namespace(id.trim()) || crate::reviewed_https::managed_https_namespace(id)
}
fn valid_id(id: &str) -> bool {
    let Some(alias) = id.strip_prefix(PREFIX) else {
        return false;
    };
    !alias.is_empty()
        && alias.len() <= 32
        && alias.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && alias
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && alias
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && crate::local_model_setup::safe_configured_label(alias, false)
        && !crate::retired_provider::retired_provider_name(alias)
}
fn valid_model(model: &str) -> bool {
    crate::local_model_setup::valid_model(model)
        && crate::local_model_setup::safe_configured_label(model, true)
}
fn port(base: &str) -> Option<u16> {
    let p = base
        .strip_prefix("http://127.0.0.1:")?
        .strip_suffix("/v1")?
        .parse::<u16>()
        .ok()?;
    (p != 0 && base == format!("http://127.0.0.1:{p}/v1")).then_some(p)
}
fn entry_port(entry: &LlmProviderConfig) -> Option<u16> {
    let base = entry.base_url.as_deref()?;
    let minimal = LlmProviderConfig {
        base_url: Some(base.into()),
        ..Default::default()
    };
    (entry == &minimal).then(|| port(base)).flatten()
}
fn endpoint(port: u16) -> String {
    format!("http://127.0.0.1:{port}/v1")
}

/// Typed bounded metadata persisted inside private config; no provider keys,
/// URLs, hidden path, command, prompt, credentials or authorization tokens.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeProviderCatalog {
    version: u8,
    providers: BTreeMap<String, Vec<String>>,
    retired_providers: BTreeSet<String>,
    retired_routes: BTreeSet<String>,
}
impl Default for NativeProviderCatalog {
    fn default() -> Self {
        Self {
            version: 1,
            providers: BTreeMap::new(),
            retired_providers: BTreeSet::new(),
            retired_routes: BTreeSet::new(),
        }
    }
}
pub(crate) fn catalog_valid(config: &GatewayConfig) -> bool {
    let empty = NativeProviderCatalog::default();
    let c = config.native_provider_catalog.as_ref().unwrap_or(&empty);
    if c.version != 1
        || c.providers.len() > MAX_PROVIDERS
        || c.retired_providers.len() > MAX_RETIRED
        || c.retired_routes.len() > MAX_RETIRED
    {
        return false;
    }
    if c.providers.values().map(Vec::len).sum::<usize>() > MAX_ROUTES {
        return false;
    }
    if c.providers.iter().any(|(id, models)| {
        !valid_id(id)
            || c.retired_providers.contains(id)
            || config.llm_providers.get(id).and_then(entry_port).is_none()
            || models.is_empty()
            || models.len() > MAX_MODELS
            || models.iter().enumerate().any(|(i, m)| {
                !valid_model(m)
                    || models[..i].contains(m)
                    || c.retired_routes.contains(&format!("{id}:{m}"))
            })
    }) {
        return false;
    }
    if c.retired_providers
        .iter()
        .any(|id| !valid_id(id) || config.llm_providers.contains_key(id))
    {
        return false;
    }
    if c.retired_routes.iter().any(|route| {
        route
            .split_once(':')
            .is_none_or(|(id, model)| !valid_id(id) || !valid_model(model))
    }) {
        return false;
    }
    if config
        .llm_providers
        .keys()
        .any(|id| managed_local_namespace(id) && !c.providers.contains_key(id))
    {
        return false;
    }
    if let Some((id, model)) = config
        .model
        .as_deref()
        .and_then(|route| route.split_once(':'))
    {
        if managed_local_namespace(id)
            && !c
                .providers
                .get(id)
                .is_some_and(|m| m.iter().any(|saved| saved == model))
        {
            return false;
        }
    }
    true
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProviderSetupError {
    Invalid,
    Unavailable,
    Incompatible,
    Changed,
    Expired,
    Uncertain,
}
impl ProviderSetupError {
    pub fn message(self) -> &'static str {
        match self{
        Self::Invalid=>"Use a new managed local alias, safe local model ID and port 1–65535.",
        Self::Unavailable=>"Selected private provider settings are unavailable.",
        Self::Incompatible=>"The provider catalog or route is incompatible, referenced or not editable. No change saved.",
        Self::Changed=>"Provider settings changed. Review again before saving.",
        Self::Expired=>"Provider review expired.",
        Self::Uncertain=>"Provider change may have been published. Inspect settings and reload before retrying.",
    }
    }
}
/// Owner-visible safe metadata only. A configured row is not a connectivity result.
#[derive(Clone, PartialEq, Eq)]
pub struct ManagedProviderView {
    pub id: String,
    pub port: u16,
    pub models: Vec<String>,
    pub selected: Option<String>,
}
#[derive(Clone, PartialEq, Eq)]
pub enum ProviderChange {
    AddProvider {
        id: String,
        port: u16,
        model: String,
    },
    EditEndpoint {
        id: String,
        port: u16,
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
impl ProviderChange {
    fn id(&self) -> &str {
        match self {
            Self::AddProvider { id, .. }
            | Self::EditEndpoint { id, .. }
            | Self::AddModel { id, .. }
            | Self::RenameModel { id, .. }
            | Self::RemoveModel { id, .. }
            | Self::RemoveProvider { id } => id,
        }
    }
}
#[cfg(unix)]
use serde_yaml::{Mapping, Value};
#[cfg(unix)]
fn key(s: &str) -> Value {
    Value::String(s.into())
}
#[cfg(unix)]
fn document(raw: Option<&[u8]>) -> Result<(Value, GatewayConfig), ProviderSetupError> {
    let value = match raw {
        None => Value::Mapping(Mapping::new()),
        Some(b) => serde_yaml::from_slice(b).map_err(|_| ProviderSetupError::Incompatible)?,
    };
    let map = value.as_mapping().ok_or(ProviderSetupError::Incompatible)?;
    // No implicit adoption of malformed null/legacy structured sections.
    if map
        .get(key("native_provider_catalog"))
        .is_some_and(Value::is_null)
        || map
            .get(key("model"))
            .is_some_and(|v| !v.is_string() && !v.is_null())
        || map
            .get(key("llm_providers"))
            .is_some_and(|v| !v.is_mapping())
    {
        return Err(ProviderSetupError::Incompatible);
    }
    let config: GatewayConfig =
        serde_yaml::from_value(value.clone()).map_err(|_| ProviderSetupError::Incompatible)?;
    crate::validate_config(&config).map_err(|_| ProviderSetupError::Incompatible)?;
    catalog_routes(&config, &value)?;
    Ok((value, config))
}
/// Strict raw owned managed provider shape. Typed deserialization otherwise
/// ignores unknown provider keys, which a destructive edit must never do.
#[cfg(unix)]
pub(crate) fn catalog_routes(
    config: &GatewayConfig,
    value: &Value,
) -> Result<Vec<String>, ProviderSetupError> {
    if !catalog_valid(config) {
        return Err(ProviderSetupError::Incompatible);
    }
    let Some(catalog) = config.native_provider_catalog.as_ref() else {
        return Ok(Vec::new());
    };
    let root = value.as_mapping().ok_or(ProviderSetupError::Incompatible)?;
    let providers = root.get(key("llm_providers")).and_then(Value::as_mapping);
    let mut routes = Vec::new();
    for (id, models) in &catalog.providers {
        let raw = providers
            .and_then(|map| map.get(key(id)))
            .and_then(Value::as_mapping)
            .ok_or(ProviderSetupError::Incompatible)?;
        if raw.len() != 1
            || raw
                .get(key("base_url"))
                .and_then(Value::as_str)
                .and_then(port)
                .is_none()
        {
            return Err(ProviderSetupError::Incompatible);
        }
        routes.extend(models.iter().map(|model| format!("{id}:{model}")));
    }
    Ok(routes)
}
#[cfg(unix)]
fn views(config: &GatewayConfig) -> Vec<ManagedProviderView> {
    config
        .native_provider_catalog
        .iter()
        .flat_map(|catalog| catalog.providers.iter())
        .filter_map(|(id, models)| {
            Some(ManagedProviderView {
                id: id.clone(),
                port: entry_port(config.llm_providers.get(id)?)?,
                models: models.clone(),
                selected: config
                    .model
                    .as_deref()
                    .and_then(|r| r.split_once(':'))
                    .filter(|(p, _)| *p == id)
                    .map(|(_, m)| m.into()),
            })
        })
        .collect()
}
/// Exact selected owner-private list. No provider connection/availability.
pub struct ProviderSelection {
    home: PathBuf,
    entries: Vec<ManagedProviderView>,
    expires: Instant,
    #[cfg(unix)]
    revision: crate::private_file::ProfileConfigRevision,
}
impl ProviderSelection {
    pub fn still_current(&self, home: &Path) -> bool {
        if self.home != home || self.expires <= Instant::now() {
            return false;
        }
        #[cfg(unix)]
        {
            crate::private_file::read_reviewed_profile_config(home)
                .is_ok_and(|(_, r)| r == self.revision)
                && self.expires > Instant::now()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
    pub fn entries(&self, home: &Path) -> Option<&[ManagedProviderView]> {
        self.still_current(home).then_some(&self.entries)
    }
}
pub fn providers(home: &Path) -> Result<ProviderSelection, ProviderSetupError> {
    #[cfg(unix)]
    {
        let (raw, revision) = crate::private_file::read_reviewed_profile_config(home)
            .map_err(|_| ProviderSetupError::Unavailable)?;
        let (_, config) = document(raw.as_deref())?;
        if let Some(raw) = raw.as_ref() {
            ensure_safe_picker(raw, &config)?;
        }
        let entries = views(&config);
        if !crate::private_file::read_reviewed_profile_config(home)
            .is_ok_and(|(_, r)| r == revision)
        {
            return Err(ProviderSetupError::Changed);
        }
        Ok(ProviderSelection {
            home: home.into(),
            entries,
            expires: Instant::now() + TTL,
            revision,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = home;
        Err(ProviderSetupError::Unavailable)
    }
}
#[cfg(unix)]
fn ensure_safe_picker(raw: &[u8], config: &GatewayConfig) -> Result<(), ProviderSetupError> {
    let actual = crate::local_model_setup::configured_candidates(raw)
        .map_err(|_| ProviderSetupError::Incompatible)?;
    for view in views(config) {
        for model in view.models {
            if !actual
                .iter()
                .any(|c| c.route == format!("{}:{model}", view.id))
            {
                return Err(ProviderSetupError::Incompatible);
            }
        }
    }
    Ok(())
}
/// Conservative reference refusal: scan only the selected bounded config
/// value (not files or jobs), ignore own catalog bookkeeping and exact
/// minimal managed entry. Unknown values are preserved and may prevent
/// removal when they mention the alias/route. Never project raw matches.
#[cfg(unix)]
pub(crate) fn referenced(value: &Value, id: &str, model: Option<&str>) -> Result<bool, ProviderSetupError> {
    let mut root = value
        .as_mapping()
        .ok_or(ProviderSetupError::Incompatible)?
        .clone();
    root.remove(key("native_provider_catalog"));
    if let Some(Value::Mapping(providers)) = root.get_mut(key("llm_providers")) {
        providers.remove(key(id));
    }
    let route = model.map(|m| format!("{id}:{m}"));
    let prefix = format!("{id}:");
    fn walk(
        v: &Value,
        id: &str,
        route: Option<&str>,
        prefix: &str,
        budget: &mut usize,
        depth: usize,
    ) -> Result<bool, ProviderSetupError> {
        if depth > 32 {
            return Err(ProviderSetupError::Incompatible);
        }
        *budget = budget
            .checked_sub(1)
            .ok_or(ProviderSetupError::Incompatible)?;
        match v {
            Value::String(s) => Ok(if let Some(route) = route {
                s == route
            } else {
                s == id || s.starts_with(prefix)
            }),
            Value::Sequence(items) => {
                for item in items {
                    if walk(item, id, route, prefix, budget, depth + 1)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Value::Mapping(items) => {
                for (k, v) in items {
                    if walk(k, id, route, prefix, budget, depth + 1)?
                        || walk(v, id, route, prefix, budget, depth + 1)?
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Value::Tagged(_) => Err(ProviderSetupError::Incompatible),
            _ => Ok(false),
        }
    }
    walk(
        &Value::Mapping(root),
        id,
        route.as_deref(),
        &prefix,
        &mut 20_000,
        0,
    )
}
#[cfg(unix)]
fn build(
    raw: Option<&[u8]>,
    change: &ProviderChange,
) -> Result<(Vec<u8>, Vec<ManagedProviderView>, Vec<ManagedProviderView>), ProviderSetupError> {
    let (mut value, config) = document(raw)?;
    let before = views(&config);
    let mut catalog = config.native_provider_catalog.clone().unwrap_or_default();
    let id = change.id();
    if !valid_id(id) {
        return Err(ProviderSetupError::Invalid);
    }
    let mut endpoints = BTreeMap::<String, u16>::new();
    for v in &before {
        endpoints.insert(v.id.clone(), v.port);
    }
    match change {
        ProviderChange::AddProvider { port, model, .. } => {
            if *port == 0 || !valid_model(model) {
                return Err(ProviderSetupError::Invalid);
            }
            if config.llm_providers.contains_key(id)
                || catalog.providers.contains_key(id)
                || catalog.retired_providers.contains(id)
            {
                return Err(ProviderSetupError::Changed);
            }
            if catalog.retired_routes.contains(&format!("{id}:{model}")) {
                return Err(ProviderSetupError::Changed);
            }
            catalog.providers.insert(id.into(), vec![model.clone()]);
            endpoints.insert(id.into(), *port);
        }
        ProviderChange::EditEndpoint { port, .. } => {
            if *port == 0 {
                return Err(ProviderSetupError::Invalid);
            }
            let old = endpoints
                .get_mut(id)
                .ok_or(ProviderSetupError::Incompatible)?;
            if *old == *port {
                return Err(ProviderSetupError::Changed);
            }
            if referenced(&value, id, None)? {
                return Err(ProviderSetupError::Incompatible);
            }
            *old = *port;
        }
        ProviderChange::AddModel { model, .. } => {
            if !valid_model(model) {
                return Err(ProviderSetupError::Invalid);
            }
            let ms = catalog
                .providers
                .get_mut(id)
                .ok_or(ProviderSetupError::Incompatible)?;
            if ms.contains(model) || catalog.retired_routes.contains(&format!("{id}:{model}")) {
                return Err(ProviderSetupError::Changed);
            }
            ms.push(model.clone());
        }
        ProviderChange::RenameModel { old, new, .. } => {
            if !valid_model(old) || !valid_model(new) || old == new {
                return Err(ProviderSetupError::Invalid);
            }
            if referenced(&value, id, Some(old))? {
                return Err(ProviderSetupError::Incompatible);
            }
            let ms = catalog
                .providers
                .get_mut(id)
                .ok_or(ProviderSetupError::Incompatible)?;
            if ms.contains(new) || catalog.retired_routes.contains(&format!("{id}:{new}")) {
                return Err(ProviderSetupError::Changed);
            }
            let pos = ms
                .iter()
                .position(|m| m == old)
                .ok_or(ProviderSetupError::Changed)?;
            ms[pos] = new.clone();
            catalog.retired_routes.insert(format!("{id}:{old}"));
        }
        ProviderChange::RemoveModel { model, .. } => {
            if !valid_model(model) {
                return Err(ProviderSetupError::Invalid);
            }
            if referenced(&value, id, Some(model))? {
                return Err(ProviderSetupError::Incompatible);
            }
            let ms = catalog
                .providers
                .get_mut(id)
                .ok_or(ProviderSetupError::Incompatible)?;
            if ms.len() <= 1 {
                return Err(ProviderSetupError::Incompatible);
            }
            let pos = ms
                .iter()
                .position(|m| m == model)
                .ok_or(ProviderSetupError::Changed)?;
            ms.remove(pos);
            catalog.retired_routes.insert(format!("{id}:{model}"));
        }
        ProviderChange::RemoveProvider { .. } => {
            if referenced(&value, id, None)? {
                return Err(ProviderSetupError::Incompatible);
            }
            let ms = catalog
                .providers
                .remove(id)
                .ok_or(ProviderSetupError::Changed)?;
            for model in ms {
                catalog.retired_routes.insert(format!("{id}:{model}"));
            }
            endpoints.remove(id);
            catalog.retired_providers.insert(id.into());
        }
    }
    let root = value
        .as_mapping_mut()
        .ok_or(ProviderSetupError::Incompatible)?;
    let providers = root
        .entry(key("llm_providers"))
        .or_insert_with(|| Value::Mapping(Mapping::new()))
        .as_mapping_mut()
        .ok_or(ProviderSetupError::Incompatible)?;
    // Touch precisely the selected managed provider map, not other entries.
    if let Some(port) = endpoints.get(id) {
        let mut entry = Mapping::new();
        entry.insert(key("base_url"), key(&endpoint(*port)));
        providers.insert(key(id), Value::Mapping(entry));
    } else {
        providers.remove(key(id));
    }
    root.insert(
        key("native_provider_catalog"),
        serde_yaml::to_value(&catalog).map_err(|_| ProviderSetupError::Incompatible)?,
    );
    let bytes = serde_yaml::to_string(&value)
        .map_err(|_| ProviderSetupError::Incompatible)?
        .into_bytes();
    if bytes.len() > 2 * 1024 * 1024 {
        return Err(ProviderSetupError::Incompatible);
    }
    let (_, after) = document(Some(&bytes))?;
    if after.model != config.model
        || after.native_reviewed_agent != config.native_reviewed_agent
        || after.native_conversation_default != config.native_conversation_default
        || after.native_reviewed_history != config.native_reviewed_history
        || after.native_reviewed_timing != config.native_reviewed_timing
    {
        return Err(ProviderSetupError::Incompatible);
    }
    ensure_safe_picker(&bytes, &after)?;
    Ok((bytes, before, views(&after)))
}
pub struct ProviderReview {
    home: PathBuf,
    change: ProviderChange,
    before: Vec<ManagedProviderView>,
    after: Vec<ManagedProviderView>,
    expires: Instant,
    #[cfg(unix)]
    revision: crate::private_file::ProfileConfigRevision,
}
impl ProviderReview {
    pub fn still_current(&self, home: &Path) -> bool {
        if home != self.home || self.expires <= Instant::now() {
            return false;
        }
        #[cfg(unix)]
        {
            crate::private_file::read_reviewed_profile_config(home)
                .is_ok_and(|(_, r)| r == self.revision)
                && self.expires > Instant::now()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
    pub fn before_after(
        &self,
        home: &Path,
    ) -> Option<(&[ManagedProviderView], &[ManagedProviderView])> {
        self.still_current(home)
            .then_some((&self.before, &self.after))
    }
}
pub fn review(
    home: &Path,
    selection: ProviderSelection,
    change: ProviderChange,
) -> Result<ProviderReview, ProviderSetupError> {
    if !selection.still_current(home) {
        return Err(ProviderSetupError::Changed);
    }
    #[cfg(unix)]
    {
        let (raw, revision) = crate::private_file::read_reviewed_profile_config(home)
            .map_err(|_| ProviderSetupError::Changed)?;
        if revision != selection.revision {
            return Err(ProviderSetupError::Changed);
        }
        let (_, before, after) = build(raw.as_deref(), &change)?;
        if before != selection.entries || !selection.still_current(home) {
            return Err(ProviderSetupError::Changed);
        }
        Ok(ProviderReview {
            home: home.into(),
            change,
            before,
            after,
            expires: Instant::now() + TTL,
            revision,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = change;
        Err(ProviderSetupError::Unavailable)
    }
}
pub struct ProviderSaved {
    home: PathBuf,
    #[cfg(unix)]
    revision: crate::private_file::ProfileConfigRevision,
}
impl ProviderSaved {
    pub fn still_current(&self, home: &Path) -> bool {
        if self.home != home {
            return false;
        }
        #[cfg(unix)]
        {
            crate::private_file::read_reviewed_profile_config(home)
                .is_ok_and(|(_, r)| r == self.revision)
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}
pub fn save(home: &Path, review: ProviderReview) -> Result<ProviderSaved, ProviderSetupError> {
    save_if(home, review, || true)
}
/// Trusted synchronous owner admission guard, no await or provider request.
pub fn save_if(
    home: &Path,
    review: ProviderReview,
    guard: impl Fn() -> bool,
) -> Result<ProviderSaved, ProviderSetupError> {
    if !review.still_current(home) {
        return Err(ProviderSetupError::Changed);
    }
    #[cfg(unix)]
    {
        use sha2::{Digest, Sha256};
        let published = std::cell::Cell::new(false);
        let expected = crate::private_file::update_reviewed_profile_config_guarded(
            home,
            &review.revision,
            |raw| {
                let (output, before, after) = build(raw.as_deref(), &review.change)
                    .map_err(|_| std::io::Error::other("Reviewed provider change refused"))?;
                if before != review.before
                    || after != review.after
                    || Instant::now() >= review.expires
                {
                    return Err(std::io::Error::other("Provider review stale"));
                }
                let digest: [u8; 32] = Sha256::digest(&output).into();
                Ok((Some(output), digest))
            },
            &|| guard() && Instant::now() < review.expires,
            &|_, _| published.set(true),
        )
        .map_err(|_| {
            if published.get() {
                ProviderSetupError::Uncertain
            } else {
                ProviderSetupError::Changed
            }
        })?;
        let (raw, revision) = crate::private_file::read_reviewed_profile_config(home)
            .map_err(|_| ProviderSetupError::Uncertain)?;
        let bytes = raw.ok_or(ProviderSetupError::Uncertain)?;
        if <[u8; 32]>::from(Sha256::digest(bytes)) != expected {
            return Err(ProviderSetupError::Uncertain);
        }
        Ok(ProviderSaved {
            home: home.into(),
            revision,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = guard;
        Err(ProviderSetupError::Unavailable)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().canonicalize().unwrap();
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
            crate::private_file::write_private_file(&home.join("config.yaml"),br#"{
                "model":"local:existing","llm_providers":{"local":{"base_url":"http://127.0.0.1:11434/v1"},
                "independent":{"base_url":"https://independent.invalid/v1","api_key":"fixture-secret-do-not-project","future":{"untouched":true}}},
                "future_unknown":{"nested":["untouched",42]}}"#).unwrap();
            Self { _dir: dir, home }
        }
        fn read(&self) -> Vec<u8> {
            fs::read(self.home.join("config.yaml")).unwrap()
        }
        fn review(&self, c: ProviderChange) -> Result<ProviderReview, ProviderSetupError> {
            review(&self.home, providers(&self.home).unwrap(), c)
        }
        fn act(&self, c: ProviderChange) {
            save(&self.home, self.review(c).unwrap()).unwrap();
        }
        fn add(&self, id: &str, p: u16, m: &str) {
            self.act(ProviderChange::AddProvider {
                id: id.into(),
                port: p,
                model: m.into(),
            });
        }
    }
    const A: &str = "nero-managed-local-alpha";
    const B: &str = "nero-managed-local-beta";
    #[test]
    fn managed_provider_catalog_multiple_actual_candidates_select_edit_remove_and_preserve_config()
    {
        let f = Fixture::new();
        let original: Value = serde_yaml::from_slice(&f.read()).unwrap();
        f.add(A, 11434, "qwen3.5:0.8b");
        f.add(B, 8912, "fixture");
        f.act(ProviderChange::AddModel {
            id: A.into(),
            model: "gemma4:2b".into(),
        });
        f.act(ProviderChange::AddModel {
            id: B.into(),
            model: "another".into(),
        });
        let selection = providers(&f.home).unwrap();
        let list = selection.entries(&f.home).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].models, vec!["qwen3.5:0.8b", "gemma4:2b"]);
        assert!(list.iter().all(|p| p.selected.is_none()));
        let routes = crate::local_model_setup::configured_models(&f.home).unwrap();
        let entries = routes.entries(&f.home).unwrap();
        for expected in [
            "nero-managed-local-alpha:qwen3.5:0.8b",
            "nero-managed-local-alpha:gemma4:2b",
            "nero-managed-local-beta:fixture",
            "nero-managed-local-beta:another",
        ] {
            assert!(entries.iter().any(|r| r.route == expected && !r.selected));
        }
        let old = serde_yaml::from_slice::<Value>(&f.read()).unwrap();
        assert_eq!(old.get(key("model")), original.get(key("model")));
        assert_eq!(
            old.get(key("future_unknown")),
            original.get(key("future_unknown"))
        );
        assert_eq!(
            old.get(key("llm_providers"))
                .unwrap()
                .get(key("independent")),
            original
                .get(key("llm_providers"))
                .unwrap()
                .get(key("independent"))
        );
        // Actual existing picker review/save selects a configured catalog
        // route, not a fake display. Its sole selected provider endpoint
        // is accepted by the production reviewed local destination helper.
        let rev = crate::local_model_setup::review_configured_route(
            &f.home,
            routes,
            "nero-managed-local-alpha:gemma4:2b",
        )
        .unwrap();
        crate::local_model_setup::save(&f.home, rev).unwrap();
        let mut config: GatewayConfig = serde_yaml::from_slice(&f.read()).unwrap();
        config.native_reviewed_agent = true;
        let destination = crate::reviewed_local::reviewed_local_destination(&config).unwrap();
        assert_eq!(destination.route, "nero-managed-local-alpha:gemma4:2b");
        assert_eq!(
            destination.endpoint,
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        let before = f.read();
        for change in [
            ProviderChange::RemoveProvider { id: A.into() },
            ProviderChange::RemoveModel {
                id: A.into(),
                model: "gemma4:2b".into(),
            },
            ProviderChange::EditEndpoint {
                id: A.into(),
                port: 1234,
            },
        ] {
            assert!(f.review(change).is_err());
            assert_eq!(before, f.read());
        }
        f.act(ProviderChange::EditEndpoint {
            id: B.into(),
            port: 9090,
        });
        f.act(ProviderChange::RenameModel {
            id: B.into(),
            old: "another".into(),
            new: "third".into(),
        });
        f.act(ProviderChange::RemoveModel {
            id: B.into(),
            model: "fixture".into(),
        });
        f.act(ProviderChange::RemoveProvider { id: B.into() });
        let after: GatewayConfig = serde_yaml::from_slice(&f.read()).unwrap();
        assert!(!after.llm_providers.contains_key(B));
        assert_eq!(
            after.model.as_deref(),
            Some("nero-managed-local-alpha:gemma4:2b")
        );
        assert!(f
            .review(ProviderChange::AddProvider {
                id: B.into(),
                port: 9090,
                model: "new".into()
            })
            .is_err());
        let removed = crate::local_model_setup::configured_models(&f.home).unwrap();
        assert!(!removed
            .entries(&f.home)
            .unwrap()
            .iter()
            .any(|r| r.route.starts_with(B)));
        let after_yaml: Value = serde_yaml::from_slice(&f.read()).unwrap();
        assert_eq!(
            after_yaml.get(key("future_unknown")),
            original.get(key("future_unknown"))
        );
        assert_eq!(
            after_yaml
                .get(key("llm_providers"))
                .unwrap()
                .get(key("independent")),
            original
                .get(key("llm_providers"))
                .unwrap()
                .get(key("independent"))
        );
    }
    #[test]
    fn managed_provider_catalog_requires_explicit_modern_chatonly_or_agent_choice() {
        use crate::local_model_setup::{self, ConversationChoice, ConversationMode};
        let f = Fixture::new();
        f.add(A, 11434, "fixture");
        let selection = local_model_setup::configured_models(&f.home).unwrap();
        let choice = local_model_setup::review_configured_route(
            &f.home,
            selection,
            "nero-managed-local-alpha:fixture",
        )
        .unwrap();
        local_model_setup::save(&f.home, choice).unwrap();
        assert_eq!(
            local_model_setup::conversation_mode_status(&f.home),
            Some(ConversationMode::ReviewRequired)
        );
        let loaded: GatewayConfig = serde_yaml::from_slice(&f.read()).unwrap();
        assert!(!local_model_setup::legacy_generic_dispatch_allowed(
            &f.home, &loaded
        ));
        local_model_setup::save(
            &f.home,
            local_model_setup::review_conversation_default(&f.home, ConversationChoice::ChatOnly)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            local_model_setup::conversation_mode_status(&f.home),
            Some(ConversationMode::ChatOnly)
        );
        local_model_setup::save(
            &f.home,
            local_model_setup::review_conversation_default(
                &f.home,
                ConversationChoice::AgentDefault,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            local_model_setup::conversation_mode_status(&f.home),
            Some(ConversationMode::AgentDefault)
        );
    }

    #[test]
    fn managed_provider_catalog_review_cas_duplicate_invalid_foreign_and_final_veto() {
        let f = Fixture::new();
        let other = Fixture::new();
        let before = f.read();
        let c = ProviderChange::AddProvider {
            id: A.into(),
            port: 11434,
            model: "fixture".into(),
        };
        let pending = f.review(c.clone()).unwrap();
        assert!(pending.before_after(&f.home).is_some());
        assert!(pending.before_after(&other.home).is_none());
        assert!(save(&other.home, pending).is_err());
        assert_eq!(before, f.read());
        assert!(save_if(&f.home, f.review(c.clone()).unwrap(), || false).is_err());
        assert_eq!(before, f.read());
        let stale = f.review(c.clone()).unwrap();
        let same = f.home.join("same");
        fs::copy(f.home.join("config.yaml"), &same).unwrap();
        fs::rename(same, f.home.join("config.yaml")).unwrap();
        assert!(save(&f.home, stale).is_err());
        let mut expired = f.review(c.clone()).unwrap();
        expired.expires = Instant::now();
        assert!(save(&f.home, expired).is_err());
        f.act(c.clone());
        assert!(f.review(c).is_err());
        assert!(f
            .review(ProviderChange::AddModel {
                id: A.into(),
                model: "fixture".into()
            })
            .is_err());
        for bad in [
            "../alias",
            "nero-managed-local-sk-secret",
            "nero-managed-local-nous",
            "NERO-MANAGED-LOCAL-BETA",
            "local",
        ] {
            assert!(f
                .review(ProviderChange::AddProvider {
                    id: bad.into(),
                    port: 1,
                    model: "fixture".into()
                })
                .is_err());
        }
        for bad in [
            "https://host/model",
            "sk-secret",
            "qwen-cloud",
            "../secret",
            "fixture-secret-do-not-project",
        ] {
            assert!(f
                .review(ProviderChange::AddModel {
                    id: A.into(),
                    model: bad.into()
                })
                .is_err());
        }
        assert!(f
            .review(ProviderChange::AddProvider {
                id: B.into(),
                port: 0,
                model: "fixture".into()
            })
            .is_err());
        assert!(f
            .review(ProviderChange::RemoveModel {
                id: A.into(),
                model: "fixture".into()
            })
            .is_err());
    }
    #[test]
    fn managed_provider_catalog_unknown_managed_fields_and_permissive_config_fail_closed() {
        let f = Fixture::new();
        f.add(A, 11434, "fixture");
        let mut value: Value = serde_yaml::from_slice(&f.read()).unwrap();
        value["llm_providers"][A]["unrecognized"] = key("preserve this");
        crate::private_file::write_private_file(
            &f.home.join("config.yaml"),
            serde_yaml::to_string(&value).unwrap().as_bytes(),
        )
        .unwrap();
        assert!(providers(&f.home).is_err());
        fs::set_permissions(
            f.home.join("config.yaml"),
            fs::Permissions::from_mode(0o640),
        )
        .unwrap();
        assert!(providers(&f.home).is_err());
    }
}

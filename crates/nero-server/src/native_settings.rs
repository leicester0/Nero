//! Explicit owner-private selected-profile settings projection. This never
//! loads dotenv/environment overrides, probes a provider, scans skill files,
//! or exposes paths, credentials, raw config, prompts, or endpoint URLs.
use crate::native_chat::{configured_native_route, profile_stamp, ProfileStamp};
use nero_agent::session_scope::{open_existing_http_db,SessionDbIdentity};
use nero_config::{GatewayConfig, SkillsSettings};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Clone)]
pub struct NativeSettings {
    pub model: String,
    pub provider: String,
    pub model_note: &'static str,
    pub policy_note: &'static str,
    pub enabled: Vec<String>,
    pub disabled: Vec<String>,
    pub withheld: usize,
}
impl NativeSettings {
    pub fn unavailable() -> Self {
        Self {
            model: "Unavailable".into(),
            provider: "Unavailable".into(),
            model_note: "Private selected-profile settings unavailable. No provider was contacted.",
            policy_note: "Skill policy unavailable; do not infer any enabled skills.",
            enabled: vec![],
            disabled: vec![],
            withheld: 0,
        }
    }
    pub fn load(home: &Path) -> Self {
        read(home, None).unwrap_or_else(|_| Self::unavailable())
    }
    pub(crate) fn load_web(home: &Path, loaded: &GatewayConfig) -> Self {
        read(home, Some(loaded)).unwrap_or_else(|_| Self::unavailable())
    }
}

/// Conservative label policy. Paths, URLs, query strings, environment
/// references, obvious credential tokens and high-entropy long strings are
/// not labels. Explicit stored credential values/identifiers are withheld
/// even if they happen to match an otherwise safe model or skill name.
fn safe_label(value: &str, configs: &[GatewayConfig]) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || value.starts_with('.')
        || value.contains("..")
        || [
            "sk-",
            "sk_",
            "ghp_",
            "gho_",
            "ghu_",
            "ghs_",
            "ghr_",
            "github_pat_",
            "xox",
            "akia",
            "eyj",
            "bearer",
            "token",
            "secret",
            "password",
            "apikey",
            "api_key",
        ]
        .iter()
        .any(|p| lower.starts_with(p))
        || (value.len() > 24 && value.bytes().all(|b| b.is_ascii_alphanumeric()))
        || configs.iter().any(|cfg| {
            cfg.llm_providers.values().any(|p| {
                p.api_key.as_deref() == Some(value)
                    || p.oauth_client_id.as_deref() == Some(value)
                    || p.credential_pool.iter().any(|v| v == value)
            })
        })
    {
        return None;
    }
    Some(value.into())
}

/// Shared ephemeral owner-private read. No stored config values leave this
/// module; compatibility callers use the policy only within a scoped read.
pub(crate) struct PrivateProfile {
    pub(crate) stamp: ProfileStamp,
    pub(crate) identity: SessionDbIdentity,
    primary: Option<GatewayConfig>,
    configs: Vec<GatewayConfig>,
    pub(crate) skills: Option<SkillsSettings>,
}
impl PrivateProfile {
    pub(crate) fn allowed_name(&self,name:&str)->bool {
        safe_label(name,&self.configs).is_some() && self.skills.as_ref().is_some_and(|s|s.is_skill_enabled(name,Some("local")))
    }
    pub(crate) fn choices(&self)->Vec<String> {
        self.skills.as_ref().map(|s|s.enabled.iter().filter(|n|self.allowed_name(n)).take(32).cloned().collect()).unwrap_or_default()
    }
}
pub(crate) fn read_private_profile(home:&Path,loaded:Option<&GatewayConfig>)->Result<PrivateProfile,()> {
    let stamp = profile_stamp(home).map_err(|_| ())?;
    let (_, identity) = open_existing_http_db(home, false).map_err(|_| ())?;
    let mut policy = serde_json::json!({});
    let mut cfgs = Vec::new();
    let mut primary = None;
    let mut policy_invalid = false;
    for file in ["gateway.json", "config.yaml", "cli-config.yaml"] {
        let Some(bytes) =
            nero_config::private_file::read_private_file(&home.join(file)).map_err(|_| ())?
        else {
            continue;
        };
        if bytes.len() > 2 * 1024 * 1024 {
            return Err(());
        }
        let parsed: serde_yaml::Value = serde_yaml::from_slice(&bytes).map_err(|_| ())?;
        if parsed.is_null() {
            continue;
        }
        let map = parsed.as_mapping().ok_or(())?;
        if let Some(layer) = map.get(serde_yaml::Value::String("skills".into())) {
            if layer.is_null() {
                policy = serde_json::json!({});
            } else if serde_yaml::from_value::<SkillsSettings>(layer.clone()).is_err()
                || !layer.is_mapping()
            {
                policy_invalid = true;
            } else {
                let overlay = serde_json::to_value(layer).map_err(|_| ())?;
                nero_config::deep_merge(&mut policy, &overlay);
            }
        }
        // Native text desktop uses the exact primary config, not the legacy
        // CLI/system environment merge. Do not silently treat overlays as
        // active native model selection.
        if let Ok(config) = serde_yaml::from_value::<GatewayConfig>(parsed) {
            if file == "config.yaml" {
                primary = Some(config.clone());
            }
            cfgs.push(config);
        } else {
            // A malformed typed layer must not hide a credential field from
            // the conservative label-withholding check.
            return Err(());
        }
    }
    if let Some(loaded) = loaded {
        cfgs.push(loaded.clone());
    }
    let (_, current) = open_existing_http_db(home, false).map_err(|_| ())?;
    if identity != current || profile_stamp(home).map_err(|_| ())? != stamp {
        return Err(());
    }

    let skills=serde_json::from_value::<SkillsSettings>(policy).ok().filter(|skills|
        !policy_invalid && skills.policy_available && loaded.is_none_or(|c|c.skills==*skills));
    Ok(PrivateProfile{stamp,identity,primary,configs:cfgs,skills})
}

fn read(home:&Path,loaded:Option<&GatewayConfig>)->Result<NativeSettings,()> {
    let PrivateProfile{primary,configs:cfgs,skills,..}=read_private_profile(home,loaded)?;
    let mut summary = NativeSettings::unavailable();
    summary.model = "Not configured for native text".into();
    summary.provider = "Not configured".into();
    summary.model_note = "No explicit compatible native text model in the selected saved profile.";
    if let Some(primary) = primary.filter(|c| nero_config::validate_config(c).is_ok()) {
        if let Some((provider, model)) = configured_native_route(&primary) {
            let matches = loaded.is_none_or(|running| {
                running.model == primary.model
                    && running.llm_providers.get(provider) == primary.llm_providers.get(provider)
                    && running.proxy == primary.proxy
                    && running.smart_model_routing == primary.smart_model_routing
                    && configured_native_route(running) == Some((provider, model))
            });
            if matches {
                summary.provider =
                    safe_label(provider, &cfgs).unwrap_or_else(|| "Identifier withheld".into());
                summary.model =
                    safe_label(model, &cfgs).unwrap_or_else(|| "Identifier withheld".into());
                summary.model_note="Explicit native text route configured locally. Connectivity and credentials have not been tested.";
            } else {
                summary.model = "Loaded route differs".into();
                summary.provider = "Withheld".into();
                summary.model_note="Loaded web runtime does not match the selected saved native text route. Review or reload the profile.";
            }
        }
    }
    let Some(skills)=skills else {
        summary.policy_note="Saved skill policy invalid or differs from loaded web runtime. No effective entries displayed.";
        return Ok(summary);
    };
    let mut candidates = BTreeSet::new();
    candidates.extend(skills.enabled.iter().map(String::as_str));
    candidates.extend(skills.disabled.iter().map(String::as_str));
    candidates.extend(
        skills
            .platform_disabled
            .get("local")
            .into_iter()
            .flatten()
            .map(String::as_str),
    );
    for name in candidates {
        let Some(label) = safe_label(name, &cfgs) else {
            summary.withheld += 1;
            continue;
        };
        if skills.is_skill_enabled(name, Some("local")) {
            summary.enabled.push(label);
        } else {
            summary.disabled.push(label);
        }
    }
    summary.policy_note="Effective saved local policy entries only. Disabled rules take precedence; unlisted skills are allowed by default, with reserved manual names handled by policy. Not an installed-skill or execution inventory. Native text chat does not run skills.";
    Ok(summary)
}

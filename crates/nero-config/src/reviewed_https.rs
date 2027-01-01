//! Held HTTPS route metadata. No persisted catalog, credential resolution,
//! connection, selector or authorization; the namespace is reserved until
//! an actual owner-reviewed authenticated transport is integrated.
const PREFIX: &str = "nero-managed-https-";

pub fn managed_https_namespace(id: &str) -> bool {
    id.trim().to_ascii_lowercase().starts_with(PREFIX)
}

/// Canonical only: ordinary public DNS names, HTTPS default port and /v1.
/// DNS/IP admission is a separate mandatory transport check.
fn host_name(base: &str) -> Option<&str> {
    let host = base.strip_prefix("https://")?.strip_suffix("/v1")?;
    if host.len() > 253
        || !host.contains('.')
        || !host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
        || host.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || label.starts_with("xn--")
                || !crate::local_model_setup::safe_configured_label(label, false)
        })
        || !host
            .rsplit('.')
            .next()?
            .bytes()
            .all(|b| b.is_ascii_lowercase())
        || [
            "localhost",
            "local",
            "internal",
            "home",
            "lan",
            "onion",
            "test",
            "invalid",
            "example",
        ]
        .contains(&host.rsplit('.').next()?)
        || crate::retired_provider::retired_provider_endpoint(base)
    {
        return None;
    }
    let parsed = url::Url::parse(base).ok()?;
    (matches!(parsed.host(), Some(url::Host::Domain(domain)) if domain == host)
        && parsed.as_str() == base
        && parsed.port_or_known_default() == Some(443))
    .then_some(host)
}

fn safe_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && model.split('/').all(|part| {
            crate::local_model_setup::safe_configured_label(part, true)
                // Existing picker labels are deliberately conservative, plus
                // refuse recognizable embedded credential prefixes here.
                && !sensitive_label(part)
        })
}

fn sensitive_label(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    [
        "sk-",
        "sk_",
        "github_pat_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "xoxb-",
        "xoxp-",
        "aiza",
        "akia",
        "eyj",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

/// Unserializable, opaque canonical metadata only. An instance is NOT an
/// approval, connection result or credential. No arbitrary reference names.
#[derive(Clone, PartialEq, Eq)]
pub struct HeldHttpsRoute {
    provider: String,
    model: String,
    host: String,
    base: String,
    credential_ref: String,
}
impl HeldHttpsRoute {
    pub fn from_supplied_metadata(alias: &str, base: &str, model: &str) -> Option<Self> {
        if alias.is_empty()
            || alias.len() > 32
            || !alias.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            || !alias
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !alias
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || !crate::local_model_setup::safe_configured_label(alias, false)
            || sensitive_label(alias)
            || crate::retired_provider::retired_provider_name(alias)
            || !safe_model(model)
        {
            return None;
        }
        let host = host_name(base)?;
        if host.split('.').any(sensitive_label) {
            return None;
        }
        // Dash-to-underscore is injective for the permitted alias alphabet.
        // This is a generated name only, never a value or lookup.
        let credential_ref = format!(
            "NERO_MANAGED_HTTPS_{}_API_KEY",
            alias.to_ascii_uppercase().replace('-', "_")
        );
        Some(Self {
            provider: format!("{PREFIX}{alias}"),
            model: model.into(),
            host: host.into(),
            base: base.into(),
            credential_ref,
        })
    }
    pub fn provider(&self) -> &str {
        &self.provider
    }
    pub fn model(&self) -> &str {
        &self.model
    }
    pub fn host(&self) -> &str {
        &self.host
    }
    pub fn base(&self) -> &str {
        &self.base
    }
    pub fn credential_ref(&self) -> &str {
        &self.credential_ref
    }
    pub fn completion_endpoint(&self) -> String {
        format!("{}/chat/completions", self.base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn held_https_route_exact_canonical_and_generated_reference_only() {
        let r = HeldHttpsRoute::from_supplied_metadata(
            "provider-a",
            "https://api.provider.com/v1",
            "vendor/model-v2",
        )
        .unwrap();
        assert_eq!(r.provider(), "nero-managed-https-provider-a");
        assert_eq!(r.credential_ref(), "NERO_MANAGED_HTTPS_PROVIDER_A_API_KEY");
        assert_eq!(r.model(), "vendor/model-v2");
        assert_eq!(r.host(), "api.provider.com");
        assert_eq!(
            r.completion_endpoint(),
            "https://api.provider.com/v1/chat/completions"
        );
        assert!(managed_https_namespace(" NERO-MANAGED-HTTPS-REMOVED "));
        assert!(!managed_https_namespace("nero-managed-local-example"));
        for a in [
            "provider_a",
            "ProviderA",
            "nous",
            "token-store",
            "owner-sk_live_synthetic",
            "a-",
            "",
        ] {
            assert!(HeldHttpsRoute::from_supplied_metadata(a, r.base(), r.model()).is_none());
        }
        for base in [
            "http://api.provider.com/v1",
            "https://API.provider.com/v1",
            "https://api.provider.com:443/v1",
            "https://api.provider.com/v1/",
            "https://api.provider.com/v1?secret=1",
            "https://api.provider.com/v1#frag",
            "https://owner@api.provider.com/v1",
            "https://api.provider.com/v1%2f",
            "https://127.0.0.1/v1",
            "https://[::1]/v1",
            "https://2130706433/v1",
            "https://api.local/v1",
            "https://api.provider.com./v1",
            "https://api.nousresearch.com/v1",
            "https://api.xn--fixture.com/v1",
            "https://prefix-ghp_synthetic.com/v1",
        ] {
            assert!(
                HeldHttpsRoute::from_supplied_metadata("provider-a", base, r.model()).is_none()
            );
        }
        for model in [
            "../model",
            "vendor//model",
            "https://provider.com",
            "vendor/sk_live_synthetic",
            "prefix-AIzaSynthetic",
            "vendor/model with space",
        ] {
            assert!(
                HeldHttpsRoute::from_supplied_metadata("provider-a", r.base(), model).is_none()
            );
        }
    }
    #[test]
    fn held_https_namespace_config_cannot_activate() {
        let mut c = crate::GatewayConfig::default();
        c.model = Some("nero-managed-https-removed:fixture".into());
        assert!(crate::validate_config(&c).is_err());
        assert!(crate::reviewed_local::reviewed_local_destination(&c).is_none());
        c.model = None;
        c.llm_providers.insert(
            "NERO-MANAGED-HTTPS-REMOVED".into(),
            crate::LlmProviderConfig::default(),
        );
        assert!(crate::validate_config(&c).is_err());
    }
}

#[cfg(unix)]
mod credentials;
#[cfg(unix)]
pub use credentials::{HeldCredentialError, HeldCredentialReview, HeldCredentialScope};

mod catalog;
pub(crate) use catalog::held_catalog_valid;
pub use catalog::NativeHttpsCatalog;
#[cfg(unix)]
pub use catalog::{
    remote_catalog, review_remote_change, save_remote_change_if, RemoteCatalogReview,
    RemoteCatalogSaved, RemoteCatalogSelection, RemoteChange, RemoteProviderView, RemoteSetupError,
};

#[cfg(unix)]
mod credential_management;
#[cfg(unix)]
pub use credential_management::{
    review_remote_credential, save_remote_credential_if, RemoteCredentialAction,
    RemoteCredentialChange, RemoteCredentialError, RemoteCredentialProjection,
    RemoteCredentialReview, RemoteCredentialSaved,
};

mod chat_choice;
pub(crate) use chat_choice::held_chat_choice_valid;
pub use chat_choice::ReviewedHttpsChatChoice;
#[cfg(unix)]
pub use chat_choice::{
    https_chat_choice_status, review_clear_https_chat_choice, review_https_chat_choice,
    save_https_chat_choice_if, HttpsChatChoiceError, HttpsChatChoiceReview, HttpsChatChoiceSaved,
    HttpsChatChoiceStatus, HttpsChatChoiceView,
};

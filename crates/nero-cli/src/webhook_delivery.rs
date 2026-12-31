//! Cron completion → `webhooks.json` HTTP delivery (shared by gateway sidecar and tests).

use std::path::Path;
use std::time::Duration;

use nero_core::AgentError;
use nero_cron::CronCompletionEvent;
use serde::{Deserialize, Serialize};

/// Local webhook registry shape (same as `nero webhook` CLI).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WebhookStore {
    pub webhooks: Vec<WebhookRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookRecord {
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub created_at: String,
}

pub fn load_webhook_store(path: &Path) -> Result<WebhookStore, AgentError> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WebhookStore::default())
        }
        Err(_) => return Err(AgentError::Io("Could not inspect webhook registry".into())),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 256 * 1024 {
        return Err(AgentError::Config("Unsafe webhook registry file".into()));
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| AgentError::Io(format!("read {}: {}", path.display(), e)))?;
    serde_json::from_str(&raw)
        .map_err(|e| AgentError::Io(format!("parse {}: {}", path.display(), e)))
}

pub fn save_webhook_store(path: &Path, store: &WebhookStore) -> Result<(), AgentError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AgentError::Io(format!("mkdir: {}", e)))?;
    }
    let raw = serde_json::to_string_pretty(store)
        .map_err(|e| AgentError::Io(format!("serialize webhooks: {}", e)))?;
    std::fs::write(path, raw)
        .map_err(|e| AgentError::Io(format!("write {}: {}", path.display(), e)))
}

/// Validate the currently supported native gateway's local HTTP receiver.
/// Only explicit numeric loopback addresses are allowed; no DNS resolution,
/// redirects, proxy transit, embedded credentials, or unverified remote
/// delivery. Broader external delivery is a separate acceptance gate.
fn local_receiver(raw: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(raw).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']);
    let ip: std::net::IpAddr = host.parse().ok()?;
    if !ip.is_loopback()
        || !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.port().is_none()
    {
        return None;
    }
    Some(url)
}

/// Freeze the exact operator-configured receiver list at gateway startup.
/// No late registry change can redirect a scheduled payload.
pub struct LocalWebhookReceivers {
    urls: Vec<reqwest::Url>,
    client: reqwest::Client,
}

impl LocalWebhookReceivers {
    pub fn load(path: &Path) -> Result<Self, AgentError> {
        let store = load_webhook_store(path)?;
        if store.webhooks.len() > 32 {
            return Err(AgentError::Config(
                "Too many local webhook receivers".into(),
            ));
        }
        let mut urls = Vec::new();
        for record in store.webhooks {
            let url = local_receiver(&record.url).ok_or_else(|| {
                AgentError::Config("Only explicitly configured numeric-loopback webhook receivers are supported by the native gateway".into())
            })?;
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
        Ok(Self {
            urls,
            client: webhook_http_client()?,
        })
    }

    pub async fn deliver(&self, event: &CronCompletionEvent) -> Result<(), AgentError> {
        let body = serde_json::to_value(event)
            .map_err(|_| AgentError::Io("Webhook serialization failed".into()))?;
        for url in &self.urls {
            // Never log the URL, headers, payload, response body or network
            // error details: a receiver URL may contain private query data.
            match self.client.post(url.clone()).json(&body).send().await {
                Ok(resp) if resp.status().is_success() => {
                    tracing::info!("Cron completion webhook delivered")
                }
                Ok(resp) => {
                    tracing::warn!(status = %resp.status(), "Cron completion webhook non-success")
                }
                Err(_) => tracing::warn!("Cron completion webhook request failed"),
            }
        }
        Ok(())
    }
}

/// POST a completion to an explicitly configured local receiver.
pub async fn deliver_cron_completion_to_webhooks(
    webhooks_json: &Path,
    event: &CronCompletionEvent,
    _client: &reqwest::Client,
) -> Result<(), AgentError> {
    // The legacy client parameter is retained for source compatibility; the
    // receiver owns the safety-configured client instead of borrowing one
    // that could follow redirects or use a proxy.
    LocalWebhookReceivers::load(webhooks_json)?
        .deliver(event)
        .await
}

/// Default HTTP client for gateway cron webhook sidecar. Local receivers
/// cannot redirect this client to an external host or via an environment proxy.
pub fn webhook_http_client() -> Result<reqwest::Client, AgentError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|_| AgentError::Io("Webhook HTTP client initialization failed".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receiver_accepts_only_explicit_numeric_loopback_without_userinfo() {
        assert!(local_receiver("http://127.0.0.1:1234/hook").is_some());
        assert!(local_receiver("http://[::1]:1234/hook").is_some());
        for denied in [
            "http://localhost:1234/hook",
            "https://example.invalid:443/hook",
            "http://169.254.169.254:1234/hook",
            "http://user:pass@127.0.0.1:1234/hook",
            "ftp://127.0.0.1:1234/hook",
            "http://127.0.0.1/hook",
        ] {
            assert!(local_receiver(denied).is_none(), "{denied}");
        }
    }
}

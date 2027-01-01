//! Shared explicit selected local reviewed-agent destination admission.
//! No credentials, network, fallback, proxy, or provider dispatch.
use crate::GatewayConfig;

pub struct ReviewedLocalDestination {
    pub route: String,
    pub model: String,
    pub base: String,
    pub endpoint: String,
}

pub fn reviewed_local_destination(config: &GatewayConfig) -> Option<ReviewedLocalDestination> {
    if !config.native_reviewed_agent
        || config.streaming.enabled
        || config.smart_model_routing.enabled
        || config.proxy.is_some()
    {
        return None;
    }
    let route = config.model.as_deref()?;
    let (name, model) = route.split_once(':')?;
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || model.is_empty()
        || model.len() > 128
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'/'))
        || crate::reviewed_https::managed_https_namespace(name)
        || crate::retired_provider::retired_provider_name(name)
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "anthropic" | "bedrock" | "copilot" | "openai-codex"
        )
    {
        return None;
    }
    let p = config.llm_providers.get(name)?;
    if p.api_key.is_some()
        || p.command.is_some()
        || !p.args.is_empty()
        || p.oauth_token_url.is_some()
        || p.oauth_client_id.is_some()
        || !p.credential_pool.is_empty()
        || !p.provider_order.is_empty()
        || p.extra_body.is_some()
        || p.rate_limit.is_some()
        || p.max_tokens == Some(0)
        || p.temperature
            .is_some_and(|v| !v.is_finite() || !(0.0..=2.0).contains(&v))
    {
        return None;
    }
    let configured = p.base_url.as_deref()?;
    let url = url::Url::parse(configured).ok()?;
    let port = url.port().filter(|p| *p != 0)?;
    let base = format!("http://127.0.0.1:{port}/v1");
    if configured != base && configured != format!("{base}/") {
        return None;
    }
    Some(ReviewedLocalDestination {
        route: route.into(),
        model: model.into(),
        endpoint: format!("{base}/chat/completions"),
        base,
    })
}

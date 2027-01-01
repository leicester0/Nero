//! Held transport foundation. No production caller, credentials, route
//! admission, UI, provider request or model dispatch. The future owner
//! reviewed host must recheck its exact private scope before/after DNS and
//! transport. Only IPv4 global unicast is supported in this first policy.
#![allow(dead_code)]
use nero_config::reviewed_https::HeldHttpsRoute;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq, Eq)]
enum PinError {
    Refused,
    Unavailable,
}

fn permitted_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    // Conservative exclusion of IANA special ranges and non-unicast.
    // No IPv6/transition, multicast, localhost, link-local, private,
    // documentation, benchmark, carrier-grade NAT or reserved blocks.
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && (b == 168 || (b == 0 && (c == 0 || c == 2)) || (b == 88 && c == 99)))
        || (a == 198 && ((18..=19).contains(&b) || (b == 51 && c == 100)))
        || (a == 203 && b == 0 && c == 113))
}

/// Validate the entire resolution result, not merely a successful first
/// address. Pick one verified address deterministically: no fallback/retry.
fn select_pin(rows: impl IntoIterator<Item = SocketAddr>) -> Result<SocketAddr, PinError> {
    let mut pin = None;
    let mut count = 0usize;
    for addr in rows {
        count += 1;
        if count > 32
            || addr.port() != 443
            || !matches!(addr.ip(),IpAddr::V4(ip) if permitted_ipv4(ip))
        {
            return Err(PinError::Refused);
        }
        pin = Some(pin.map_or(addr, |previous: SocketAddr| previous.min(addr)));
    }
    pin.ok_or(PinError::Refused)
}

/// Original hostname remains the URL and SNI/certificate name; resolver
/// override pins that single verified address. No alternate endpoint,
/// proxy, trust override or redirect. No request is made by this builder.
struct PinnedHttps {
    client: reqwest::Client,
    endpoint: String,
    deadline: Instant,
}
impl PinnedHttps {
    fn from_dns(
        route: &HeldHttpsRoute,
        rows: impl IntoIterator<Item = SocketAddr>,
        deadline: Instant,
    ) -> Result<Self, PinError> {
        let pin = select_pin(rows)?;
        Self::from_validated_pin(route, pin, deadline, reqwest::Client::builder())
    }

    // Only the production public-IP validator above or the private cfg(test)
    // synthetic loopback fixture supplies pin/builder. No external callers,
    // user trust overrides, or unused alternate credential paths.
    fn from_validated_pin(
        route: &HeldHttpsRoute,
        pin: SocketAddr,
        deadline: Instant,
        builder: reqwest::ClientBuilder,
    ) -> Result<Self, PinError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || remaining > Duration::from_secs(40) {
            return Err(PinError::Refused);
        }
        let client = builder
            .https_only(true)
            .http1_only()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(remaining.min(Duration::from_secs(8)))
            .timeout(remaining)
            .resolve(route.host(), pin)
            .build()
            .map_err(|_| PinError::Unavailable)?;
        Ok(Self {
            client,
            endpoint: route.completion_endpoint(),
            deadline,
        })
    }

    // Future trusted host must guard the exact approval/credential/session
    // before constructing this fixed-endpoint request and throughout its
    // response/commit. No credential or dispatch API in this held slice.
    fn completion_request(&self) -> Result<reqwest::RequestBuilder, PinError> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(PinError::Refused);
        }
        Ok(self.client.post(&self.endpoint).timeout(remaining))
    }
}

/// Held complete-response helper. No partial data escapes on timeout,
/// cancellation, unexpected content type/status, or overlimit. The future
/// active owner host must separately guard exact admission and DB commit.
async fn receive_complete(
    response: reqwest::Response,
    deadline: Instant,
) -> Result<Vec<u8>, PinError> {
    use futures::StreamExt;
    const LIMIT: usize = 64 * 1024;
    if !response.status().is_success()
        || response.content_length().is_some_and(|n| n > LIMIT as u64)
        || response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .map(str::trim)
            != Some("application/json")
    {
        return Err(PinError::Unavailable);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(PinError::Refused);
    }
    tokio::time::timeout(remaining, async move {
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(next) = stream.next().await {
            let chunk = next.map_err(|_| PinError::Unavailable)?;
            if bytes.len().saturating_add(chunk.len()) > LIMIT {
                return Err(PinError::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| PinError::Unavailable)?
}

/// Strict held Chat Completions text-only response parser. Reject duplicate
/// keys anywhere, alternate model, incomplete/tool/refusal variants and
/// recognizable secrets. Required private selected-bearer echo predicate
/// permits the future host to reject the exact credential without exposing
/// it here. No partial result and no ignored ambiguous choice.
fn parse_text_response(
    bytes: &[u8],
    expected_model: &str,
    excludes_bearer: impl Fn(&str) -> bool,
) -> Result<String, PinError> {
    use serde_json::Value;
    const LIMIT: usize = 64 * 1024;
    if bytes.is_empty() || bytes.len() > LIMIT {
        return Err(PinError::Unavailable);
    }
    let super::UniqueJson(value) =
        serde_json::from_slice(bytes).map_err(|_| PinError::Unavailable)?;
    fn only_keys(value: &Value, allowed: &[&str]) -> bool {
        value
            .as_object()
            .is_some_and(|m| m.keys().all(|k| allowed.contains(&k.as_str())))
    }
    if !only_keys(
        &value,
        &[
            "id",
            "object",
            "created",
            "model",
            "choices",
            "usage",
            "system_fingerprint",
            "service_tier",
        ],
    ) || value.get("model").and_then(Value::as_str) != Some(expected_model)
        || value
            .get("object")
            .is_some_and(|v| v.as_str() != Some("chat.completion"))
    {
        return Err(PinError::Unavailable);
    }
    let choices = value
        .get("choices")
        .and_then(Value::as_array)
        .filter(|v| v.len() == 1)
        .ok_or(PinError::Unavailable)?;
    let choice = &choices[0];
    if !only_keys(choice, &["index", "message", "finish_reason", "logprobs"])
        || choice.get("index").is_some_and(|v| v.as_u64() != Some(0))
        || choice.get("finish_reason").and_then(Value::as_str) != Some("stop")
        || choice.get("logprobs").is_some_and(|v| !v.is_null())
    {
        return Err(PinError::Unavailable);
    }
    let msg = choice.get("message").ok_or(PinError::Unavailable)?;
    if !only_keys(
        msg,
        &["role", "content", "tool_calls", "function_call", "refusal"],
    ) || msg.get("role").and_then(Value::as_str) != Some("assistant")
        || msg
            .get("tool_calls")
            .is_some_and(|v| !v.is_null() && !v.as_array().is_some_and(Vec::is_empty))
        || msg.get("function_call").is_some_and(|v| !v.is_null())
        || msg.get("refusal").is_some_and(|v| !v.is_null())
    {
        return Err(PinError::Unavailable);
    }
    let text = msg
        .get("content")
        .and_then(Value::as_str)
        .ok_or(PinError::Unavailable)?;
    if !super::valid_text(text, 32 * 1024)
        || !excludes_bearer(text)
        || nero_tools::credential_guard::detect_secrets(text).is_some()
    {
        return Err(PinError::Unavailable);
    }
    Ok(text.into())
}

#[cfg(unix)]
mod chat_turn;
#[cfg(test)]
mod fixture_der;
#[cfg(test)]
mod tls_fixture;

/// Future reviewed explicit send only. Absolute DNS name prevents search
/// suffix expansion. Timeout covers lookup and whole inherited send budget.
/// This function is intentionally unused; introducing its first caller
/// requires exact owner-reviewed scope/cancellation/credential admission.
async fn prepare(route: &HeldHttpsRoute, deadline: Instant) -> Result<PinnedHttps, PinError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() || remaining > Duration::from_secs(40) {
        return Err(PinError::Refused);
    }
    let name = format!("{}.", route.host());
    let rows = tokio::time::timeout(
        remaining.min(Duration::from_secs(8)),
        tokio::net::lookup_host((name.as_str(), 443)),
    )
    .await
    .map_err(|_| PinError::Unavailable)?
    .map_err(|_| PinError::Unavailable)?;
    PinnedHttps::from_dns(route, rows, deadline)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }
    #[test]
    fn held_https_pin_rejects_mixed_private_special_ipv6_and_unbounded_dns() {
        let good = addr("8.8.8.8:443");
        // Pure addresses only: no DNS/network performed.
        for bad in [
            "0.1.2.3:443",
            "10.1.2.3:443",
            "127.0.0.1:443",
            "100.64.0.1:443",
            "169.254.169.254:443",
            "172.16.0.1:443",
            "192.168.0.1:443",
            "192.0.0.9:443",
            "192.0.2.1:443",
            "192.88.99.1:443",
            "198.18.0.1:443",
            "198.51.100.1:443",
            "203.0.113.1:443",
            "224.0.0.1:443",
            "240.0.0.1:443",
            "255.255.255.255:443",
            "[::ffff:8.8.8.8]:443",
            "[2001:4860:4860::8888]:443",
            "8.8.8.8:444",
        ] {
            assert_eq!(select_pin([good, addr(bad)]), Err(PinError::Refused));
            assert_eq!(select_pin([addr(bad), good]), Err(PinError::Refused));
        }
        assert_eq!(select_pin([]), Err(PinError::Refused));
        assert_eq!(select_pin([good; 33]), Err(PinError::Refused));
        assert_eq!(
            select_pin([good, addr("1.1.1.1:443")]),
            Ok(addr("1.1.1.1:443"))
        );
    }
    #[test]
    fn held_https_pin_builds_exact_https_request_without_sending() {
        let route = HeldHttpsRoute::from_supplied_metadata(
            "fixture",
            "https://api.provider.com/v1",
            "vendor/model",
        )
        .unwrap();
        let client = PinnedHttps::from_dns(
            &route,
            [addr("8.8.8.8:443")],
            Instant::now() + Duration::from_secs(20),
        )
        .unwrap();
        let request = client.completion_request().unwrap().build().unwrap();
        assert_eq!(request.url().as_str(), route.completion_endpoint());
        assert_eq!(request.method(), reqwest::Method::POST);
        assert!(!request
            .headers()
            .contains_key(reqwest::header::AUTHORIZATION));
        assert!(PinnedHttps::from_dns(
            &route,
            [addr("127.0.0.1:443")],
            Instant::now() + Duration::from_secs(20)
        )
        .is_err());
        assert!(PinnedHttps::from_dns(&route, [addr("8.8.8.8:443")], Instant::now()).is_err());
    }
}

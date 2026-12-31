//! Optional Bearer API key, IP allowlist, and per-IP rate limiting for the
//! local-only `nero-server`. Bound transport requires direct loopback Host,
//! peer and same-origin browser checks independently of credentials/CORS.
//!
//! Environment:
//! - `NERO_HTTP_API_KEY` — if set, require `Authorization: Bearer <key>` for all routes except `/health`, and `/metrics` unless `NERO_HTTP_METRICS_REQUIRE_AUTH=1`. Raw owner config GET/reveal explicitly requires a configured header key even on loopback.
//! - `NERO_HTTP_ALLOWED_IPS` — comma-separated client IPs (e.g. `127.0.0.1,::1`). When non-empty, only these IPs may access routes other than `/health` (metrics follow the same rule unless exempt below).
//! - `NERO_HTTP_RATE_LIMIT_PER_MINUTE` — max requests per client IP per rolling 60s window (0 = disabled).
//! - `NERO_HTTP_METRICS_REQUIRE_AUTH` — set to `1` to protect `/metrics` with the same Bearer rules.
//!
//! Policy admin routes (`/v1/policy/*`):
//! - `NERO_POLICY_ADMIN_TOKEN` — preferred shared secret; mutating routes require header `X-Nero-Policy-Admin: <same value>` (same env var for CLI `/policy`).
//! - `NERO_HTTP_POLICY_ADMIN_KEY` — legacy alias for the same secret if `NERO_POLICY_ADMIN_TOKEN` is unset.
//! - `NERO_HTTP_POLICY_REQUIRE_ADMIN=1` — reject policy mutations with 503 unless an admin secret is configured (see above).
//! - `NERO_HTTP_POLICY_ALLOWED_ACTORS` — comma-separated allowlist for JSON field `actor` on policy mutations; when non-empty, unknown actors get 403.
//! - `NERO_HTTP_POLICY_EXPORT_REQUIRE_ADMIN=1` — require `X-Nero-Policy-Admin` on `GET /v1/policy/export` (requires admin secret env to be set).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::header::{self, AUTHORIZATION};
use axum::http::{HeaderMap, Request, Response, StatusCode};
use axum::middleware::Next;
use axum::response::IntoResponse;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct HttpSecurity {
    pub api_key: Option<Arc<str>>,
    /// True only for actual socket listeners; the in-process router preserves
    /// direct fixture calls but no bound listener may omit peer metadata.
    pub bound_local_listener: bool,
    pub metrics_require_auth: bool,
    pub rate_limit_per_minute: u32,
    /// When `Some` and non-empty, client IP must be in this set (not applied to `/health`).
    pub allowed_ips: Option<Vec<IpAddr>>,
}

/// Guards policy lifecycle HTTP APIs (admin token + actor allowlist).
#[derive(Clone, Default)]
pub struct PolicyGuardConfig {
    /// When set, mutating routes require `X-Nero-Policy-Admin` matching this value.
    pub admin_key: Option<Arc<str>>,
    /// When true and `admin_key` is missing, policy mutations return 503.
    pub require_admin: bool,
    /// When non-empty, JSON `actor` must be one of these (trimmed, exact match).
    pub allowed_actors: Vec<String>,
    /// When true, `GET /v1/policy/export` requires a valid `X-Nero-Policy-Admin` header.
    pub export_require_admin: bool,
}

impl PolicyGuardConfig {
    pub fn from_env() -> Self {
        let admin_key = std::env::var("NERO_POLICY_ADMIN_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("NERO_HTTP_POLICY_ADMIN_KEY")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .map(|s| Arc::from(s.into_boxed_str()));
        let require_admin = std::env::var("NERO_HTTP_POLICY_REQUIRE_ADMIN")
            .ok()
            .as_deref()
            == Some("1");
        let export_require_admin = std::env::var("NERO_HTTP_POLICY_EXPORT_REQUIRE_ADMIN")
            .ok()
            .as_deref()
            == Some("1");
        let allowed_actors: Vec<String> = std::env::var("NERO_HTTP_POLICY_ALLOWED_ACTORS")
            .ok()
            .map(|s| {
                s.split(',')
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            admin_key,
            require_admin,
            allowed_actors,
            export_require_admin,
        }
    }

    /// Validate `actor` for policy mutation bodies.
    pub fn check_actor(&self, actor: &str) -> Result<(), &'static str> {
        let actor = actor.trim();
        if actor.is_empty() {
            return Err("actor must be non-empty");
        }
        if !self.allowed_actors.is_empty() && !self.allowed_actors.iter().any(|a| a == actor) {
            return Err("actor not in NERO_HTTP_POLICY_ALLOWED_ACTORS");
        }
        Ok(())
    }

    /// Require admin header for mutating policy routes.
    pub fn check_mutation_admin(&self, headers: &HeaderMap) -> Result<(), &'static str> {
        if self.require_admin && self.admin_key.is_none() {
            return Err("NERO_HTTP_POLICY_REQUIRE_ADMIN is set but NERO_POLICY_ADMIN_TOKEN (or NERO_HTTP_POLICY_ADMIN_KEY) is empty");
        }
        if let Some(ref key) = self.admin_key {
            let got = header_policy_admin(headers);
            if got != Some(key.as_ref()) {
                return Err("missing or invalid X-Nero-Policy-Admin");
            }
        }
        Ok(())
    }

    /// Optional admin for read-only export.
    pub fn check_export_admin(&self, headers: &HeaderMap) -> Result<(), &'static str> {
        if !self.export_require_admin {
            return Ok(());
        }
        let Some(ref key) = self.admin_key else {
            return Err("NERO_HTTP_POLICY_EXPORT_REQUIRE_ADMIN is set but NERO_POLICY_ADMIN_TOKEN (or NERO_HTTP_POLICY_ADMIN_KEY) is empty");
        };
        let got = header_policy_admin(headers);
        if got != Some(key.as_ref()) {
            return Err("missing or invalid X-Nero-Policy-Admin");
        }
        Ok(())
    }
}

fn header_policy_admin(headers: &HeaderMap) -> Option<&str> {
    const NAME: &str = "x-nero-policy-admin";
    headers
        .get(NAME)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

impl HttpSecurity {
    pub fn from_env() -> Self {
        let api_key = std::env::var("NERO_HTTP_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| Arc::from(s.into_boxed_str()));
        let metrics_require_auth = std::env::var("NERO_HTTP_METRICS_REQUIRE_AUTH")
            .ok()
            .as_deref()
            == Some("1");
        let rate_limit_per_minute = std::env::var("NERO_HTTP_RATE_LIMIT_PER_MINUTE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let allowed_ips = parse_allowed_ips_from_env();
        Self {
            api_key,
            bound_local_listener: false,
            metrics_require_auth,
            rate_limit_per_minute,
            allowed_ips,
        }
    }
}

fn parse_allowed_ips_from_env() -> Option<Vec<IpAddr>> {
    let raw = std::env::var("NERO_HTTP_ALLOWED_IPS").ok()?;
    let ips = parse_allowed_ips(&raw);
    if ips.is_empty() {
        None
    } else {
        Some(ips)
    }
}

/// Parse a comma-separated IP list (for tests and tooling).
pub fn parse_allowed_ips(raw: &str) -> Vec<IpAddr> {
    raw.split(',')
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .collect()
}

#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<HashMap<String, Vec<Instant>>>>,
    per_minute: u32,
}

impl RateLimiter {
    pub fn new(per_minute: u32) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            per_minute,
        }
    }

    pub async fn allow(&self, key: String) -> bool {
        if self.per_minute == 0 {
            return true;
        }
        let mut g = self.inner.lock().await;
        let now = Instant::now();
        let window = Duration::from_secs(60);
        let v = g.entry(key).or_default();
        v.retain(|t| now.duration_since(*t) < window);
        if v.len() as u32 >= self.per_minute {
            return false;
        }
        v.push(now);
        true
    }
}

fn client_key(req: &Request<Body>) -> String {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Only actual WebSocket upgrade routes accept URL tokens for browser API
/// compatibility. No REST capability accepts a token in a URL.
fn is_ws_upgrade(req: &Request<Body>) -> bool {
    let path = req.uri().path();
    let id = path
        .strip_prefix("/v1/ws/")
        .or_else(|| path.strip_prefix("/v1/ws-stream/"));
    req.method() == axum::http::Method::GET
        && id.is_some_and(nero_agent::session_scope::valid_http_session_id)
        && req
            .headers()
            .get(header::UPGRADE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        && req
            .headers()
            .get(header::CONNECTION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(',')
                    .any(|s| s.trim().eq_ignore_ascii_case("upgrade"))
            })
}
fn query_bearer_token(req: &Request<Body>) -> Option<String> {
    if !is_ws_upgrade(req) {
        return None;
    }
    let mut tokens = req.uri().query()?.split('&').filter_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == "token" && !value.trim().is_empty()).then_some(value)
    });
    let token = tokens.next()?;
    if tokens.next().is_some() {
        return None;
    }
    Some(token.to_owned())
}

/// Strict local direct origin, independent of optional bearer and CORS.
/// Canonical loopback Host denies rebinding; Origin and Fetch Metadata deny
/// browser cross-origin REST and WebSocket requests. CLI may omit Origin.
fn local_socket_allowed(req: &Request<Body>) -> bool {
    if !client_ip(req).is_some_and(|ip| ip.is_loopback()) {
        return false;
    }
    let headers = req.headers();
    if [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-forwarded-port",
        "x-real-ip",
    ]
    .iter()
    .any(|h| headers.contains_key(*h))
    {
        return false;
    }
    if headers.get_all(header::HOST).iter().count() != 1
        || headers.get_all(header::ORIGIN).iter().count() > 1
        || headers.get_all("sec-fetch-site").iter().count() > 1
    {
        return false;
    }
    let Some(raw) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Ok(authority) = raw.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let host = authority.host();
    if !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
        return false;
    }
    let Some(suffix) = raw.strip_prefix(host) else {
        return false;
    };
    if !suffix.is_empty()
        && !suffix.strip_prefix(':').is_some_and(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>().ok().is_some_and(|n| n > 0)
        })
    {
        return false;
    }
    if req.uri().authority().is_some_and(|a| a.as_str() != raw)
        || req.uri().scheme_str().is_some_and(|s| s != "http")
    {
        return false;
    }
    if headers
        .get(header::ORIGIN)
        .is_some_and(|v| v.to_str().ok() != Some(format!("http://{raw}").as_str()))
    {
        return false;
    }
    if headers.get("sec-fetch-site").is_some_and(|v| {
        !v.to_str()
            .ok()
            .is_some_and(|s| matches!(s, "same-origin" | "none"))
    }) {
        return false;
    }
    true
}

fn client_ip(req: &Request<Body>) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

fn ip_allowed(security: &HttpSecurity, req: &Request<Body>) -> bool {
    let Some(ref allow) = security.allowed_ips else {
        return true;
    };
    if allow.is_empty() {
        return true;
    }
    let Some(ip) = client_ip(req) else {
        return false;
    };
    allow.contains(&ip)
}

pub async fn request_guard(
    security: Arc<HttpSecurity>,
    rate: Arc<RateLimiter>,
    req: Request<Body>,
    next: Next,
) -> Response<Body> {
    // Bound serving always sets ConnectInfo; missing peer on that path is a
    // hard denial, even if a bearer key is correctly supplied. Trusted
    // in-process callers may omit socket metadata; supplied peers still
    // require the same boundary.
    if (security.bound_local_listener || client_ip(&req).is_some()) && !local_socket_allowed(&req) {
        nero_telemetry::record_http_reject();
        return (
            StatusCode::FORBIDDEN,
            "Direct same-origin loopback connection required",
        )
            .into_response();
    }
    if req.method() == axum::http::Method::OPTIONS {
        return next.run(req).await;
    }

    let path = req.uri().path();
    if path == "/health" {
        return next.run(req).await;
    }
    if path == "/metrics" && !security.metrics_require_auth {
        if !ip_allowed(&security, &req) {
            nero_telemetry::record_http_reject();
            return (StatusCode::FORBIDDEN, "client IP not in allowlist").into_response();
        }
        return next.run(req).await;
    }

    if !ip_allowed(&security, &req) {
        nero_telemetry::record_http_reject();
        return (StatusCode::FORBIDDEN, "client IP not in allowlist").into_response();
    }

    let raw_secret_read = (matches!(path, "/api/config" | "/api/config/raw")
        && (req.method() == axum::http::Method::GET || req.method() == axum::http::Method::HEAD))
        || (path == "/api/env/reveal" && req.method() == axum::http::Method::POST);
    // Loopback prevents remote/rebinding access, but an untrusted local
    // process can still reach an optional-key listener. Raw configuration
    // and credential reveal explicitly require a configured header bearer.
    if raw_secret_read
        && security
            .api_key
            .as_ref()
            .is_none_or(|key| key.trim().is_empty())
    {
        nero_telemetry::record_http_reject();
        return (
            StatusCode::UNAUTHORIZED,
            "Raw owner configuration requires a configured local Authorization: Bearer key",
        )
            .into_response();
    }
    if let Some(key) = security.api_key.as_ref() {
        let header_token = req
            .headers()
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer ").map(str::trim));
        let token = header_token
            .map(std::string::ToString::to_string)
            .or_else(|| {
                if raw_secret_read {
                    None
                } else {
                    query_bearer_token(&req)
                }
            });
        let ok = token.as_deref() == Some(key.as_ref());
        if !ok {
            nero_telemetry::record_http_reject();
            return (
                StatusCode::UNAUTHORIZED,
                "missing or invalid Authorization: Bearer token",
            )
                .into_response();
        }
    }

    let ck = client_key(&req);
    if !rate.allow(ck).await {
        nero_telemetry::record_http_reject();
        return (StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded").into_response();
    }

    let mut response = next.run(req).await;
    if raw_secret_read {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn parse_allowed_ips_trims() {
        let v = parse_allowed_ips(" 127.0.0.1 , ::1 ");
        assert_eq!(v.len(), 2);
        assert!(v.contains(&"127.0.0.1".parse().unwrap()));
        assert!(v.contains(&"::1".parse().unwrap()));
    }

    #[test]
    fn policy_guard_admin_header() {
        let mut p = PolicyGuardConfig::default();
        p.admin_key = Some(Arc::from("secret-token"));
        let mut ok = HeaderMap::new();
        ok.insert(
            axum::http::HeaderName::from_static("x-nero-policy-admin"),
            HeaderValue::from_static("secret-token"),
        );
        assert!(p.check_mutation_admin(&ok).is_ok());

        let bad = HeaderMap::new();
        assert!(p.check_mutation_admin(&bad).is_err());
    }

    #[test]
    fn policy_guard_actor_allowlist() {
        let p = PolicyGuardConfig {
            admin_key: None,
            require_admin: false,
            allowed_actors: vec!["ops".to_string(), "trainer".to_string()],
            export_require_admin: false,
        };
        assert!(p.check_actor("ops").is_ok());
        assert!(p.check_actor("trainer").is_ok());
        assert!(p.check_actor("hacker").is_err());
    }
}

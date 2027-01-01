//! Explicitly reviewed, discovery-only local MCP HTTP boundary.
//!
//! This is a dormant backend for a future trusted owner-host integration,
//! not an AgentLoop tool/CLI/HTTP route. A host must display the exact endpoint
//! and separately obtain owner approval before minting a grant. A grant is
//! tied to one live registry entry, expires, is consumed by value, and cannot
//! be deserialized. No credentials, ambient settings or tool calls are used.
//! Loopback is an address constraint, NOT authentication of the peer process.
use crate::{client::McpClient, transport::McpTransport, McpError};
use async_trait::async_trait;
use nero_core::ToolSchema;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

const CAP: usize = 64 * 1024;
const DEADLINE: Duration = Duration::from_secs(5);
const REVIEW_TTL: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DiscoveryError {
    #[error("Local MCP endpoint or registration is invalid.")]
    Invalid,
    #[error("Exact local MCP owner review is absent, stale, or expired.")]
    Review,
    #[error("Local MCP discovery failed or exceeded its supported response bounds.")]
    Unavailable,
    #[error("Local MCP discovery exceeded its deadline.")]
    Timeout,
}

/// Bounded high-confidence token-shape screen for ASCII metadata identifiers.
/// Deliberately scans *embedded* tokens too: underscores and dashes may be
/// part of a credential or a peer-chosen prefix. Not a general secret
/// classifier; peer metadata remains untrusted and is not sent to models.
fn contains_credential_shape(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let opaque = |prefix: &str, minimum: usize| {
        lower.match_indices(prefix).any(|(start, _)| {
            lower[start + prefix.len()..]
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                .count()
                >= minimum
        })
    };
    let identifiers = [
        ("ghp_", 20),
        ("gho_", 20),
        ("ghu_", 20),
        ("ghs_", 20),
        ("ghr_", 20),
        ("github_pat_", 20),
        ("xoxb-", 12),
        ("xoxp-", 12),
        ("xoxa-", 12),
        ("xoxr-", 12),
        ("xoxs-", 12),
        ("sk_live_", 16),
        ("sk_test_", 16),
        ("rk_live_", 16),
        ("rk_test_", 16),
        ("sk-", 20),
        ("aiza", 35),
        ("akia", 16),
        ("asia", 16),
    ];
    // Existing broad leading-prefix refusals are preserved. JWT-like
    // identifiers embedded inside longer names also fail closed.
    ["sk-", "ghp_", "gho_", "xox", "akia", "eyj"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || identifiers.iter().any(|(prefix, min)| opaque(prefix, *min))
        || lower.match_indices("eyj").any(|(start, _)| {
            let mut parts = lower[start..].split('.');
            matches!((parts.next(), parts.next(), parts.next()),
                (Some(a), Some(b), Some(c))
                    if a.len() >= 4 && b.starts_with("eyj") && b.len() >= 4 && !c.is_empty())
        })
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !contains_credential_shape(name)
}

fn endpoint_port(url: &str) -> Option<u16> {
    let port = url
        .strip_prefix("http://127.0.0.1:")?
        .strip_suffix("/mcp")?
        .parse::<u16>()
        .ok()?;
    (port != 0 && url == format!("http://127.0.0.1:{port}/mcp")).then_some(port)
}

struct Entry {
    endpoint: String,
    identity: Arc<()>,
}

/// A process-local registry intended to be owned exclusively by one trusted
/// profile host. It does not load or persist legacy MCP configuration. Do not
/// expose registration or approval as a model/tool or unauthenticated route.
#[derive(Default)]
pub struct ReviewedRegistry {
    entries: BTreeMap<String, Entry>,
}

/// An exact owner-visible proposal; cloning/serialization not provided.
pub struct Review {
    name: String,
    endpoint: String,
    identity: Arc<()>,
    expires: Instant,
}
impl Review {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

/// One-use host grant. No free-form link, token string, or approval boolean
/// accepted by discover(); only trusted host code can mint it after confirmation.
pub struct ApprovedDiscovery(Review);

impl ReviewedRegistry {
    /// Register or replace a local endpoint in this host registry. A replace
    /// invalidates all previous proposals/grants, including identical URLs.
    pub fn register(&mut self, name: &str, endpoint: &str) -> Result<(), DiscoveryError> {
        if !safe_name(name)
            || endpoint_port(endpoint).is_none()
            || (self.entries.len() >= 16 && !self.entries.contains_key(name))
        {
            return Err(DiscoveryError::Invalid);
        }
        self.entries.insert(
            name.into(),
            Entry {
                endpoint: endpoint.into(),
                identity: Arc::new(()),
            },
        );
        Ok(())
    }

    pub fn unregister(&mut self, name: &str) {
        self.entries.remove(name);
    }

    /// Prepare the exact endpoint for a trusted host's explicit owner review.
    /// No connection is created or request sent.
    pub fn prepare(&self, name: &str) -> Result<Review, DiscoveryError> {
        let entry = self.entries.get(name).ok_or(DiscoveryError::Invalid)?;
        Ok(Review {
            name: name.into(),
            endpoint: entry.endpoint.clone(),
            identity: entry.identity.clone(),
            expires: Instant::now() + REVIEW_TTL,
        })
    }

    fn valid(&self, review: &Review) -> bool {
        Instant::now() < review.expires
            && self.entries.get(&review.name).is_some_and(|entry| {
                entry.endpoint == review.endpoint && Arc::ptr_eq(&entry.identity, &review.identity)
            })
    }

    /// TRUSTED HOST ONLY: call after an actual owner approves this exact
    /// proposal. A denial should drop the Review instead. No network access.
    pub fn confirm_owner_review(
        &self,
        review: Review,
    ) -> Result<ApprovedDiscovery, DiscoveryError> {
        if !self.valid(&review) {
            return Err(DiscoveryError::Review);
        }
        Ok(ApprovedDiscovery(review))
    }

    /// Consume one exact approved grant; immutable borrow prevents changing
    /// this registry throughout the finite operation. No continuing connection,
    /// invocation capability, or registry side-effects are returned.
    pub async fn discover(
        &self,
        grant: ApprovedDiscovery,
    ) -> Result<Vec<ToolMetadata>, DiscoveryError> {
        let review = grant.0;
        if !self.valid(&review) {
            return Err(DiscoveryError::Review);
        }
        let transport = DiscoveryTransport::new(&review.endpoint)?;
        let remaining = review.expires.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(DiscoveryError::Review);
        }
        let tools = tokio::time::timeout(
            DEADLINE.min(remaining),
            McpClient::discover_reviewed_transport(Box::new(transport)),
        )
        .await
        .map_err(|_| DiscoveryError::Timeout)?
        .map_err(|_| DiscoveryError::Unavailable)?;
        if !self.valid(&review) {
            return Err(DiscoveryError::Review);
        }
        metadata(tools)
    }
}

/// Bounded schema summary; not a full JSON Schema, no raw descriptions,
/// defaults, instructions, values, or tool invocation authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMetadata {
    pub name: String,
    pub fields: Vec<FieldMetadata>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldMetadata {
    pub name: String,
    pub kind: FieldKind,
    pub required: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    String,
    Number,
    Integer,
    Boolean,
    Object,
    Array,
    Null,
}

fn metadata(tools: Vec<ToolSchema>) -> Result<Vec<ToolMetadata>, DiscoveryError> {
    let bad = DiscoveryError::Unavailable;
    if tools.len() > 64 {
        return Err(bad);
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for tool in tools {
        if !safe_name(&tool.name)
            || !seen.insert(tool.name.clone())
            || tool.parameters.schema_type.as_deref() != Some("object")
        {
            return Err(bad);
        }
        let required = tool.parameters.required.unwrap_or_default();
        let set: BTreeSet<_> = required.iter().collect();
        if set.len() != required.len() || required.len() > 32 {
            return Err(bad);
        }
        let props = tool.parameters.properties.unwrap_or_default();
        if props.len() > 32 || required.iter().any(|k| !props.contains_key(k)) {
            return Err(bad);
        }
        let fields = props
            .into_iter()
            .map(|(name, v)| {
                if !safe_name(&name) {
                    return Err(bad);
                }
                let kind = match v.get("type").and_then(Value::as_str) {
                    Some("string") => FieldKind::String,
                    Some("number") => FieldKind::Number,
                    Some("integer") => FieldKind::Integer,
                    Some("boolean") => FieldKind::Boolean,
                    Some("object") => FieldKind::Object,
                    Some("array") => FieldKind::Array,
                    Some("null") => FieldKind::Null,
                    _ => return Err(bad),
                };
                Ok(FieldMetadata {
                    required: required.contains(&name),
                    name,
                    kind,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        out.push(ToolMetadata {
            name: tool.name,
            fields,
        });
    }
    Ok(out)
}

// Same duplicate-key rejecting serde Visitor pattern as native_chat's
// bounded SSE parser. Limit applied to bytes before deserialization; no raw
// parser diagnostics cross the discovery error boundary.
struct UniqueJson(Value);
impl<'de> serde::Deserialize<'de> for UniqueJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct UniqueVisitor;
        impl<'de> serde::de::Visitor<'de> for UniqueVisitor {
            type Value = UniqueJson;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("unambiguous JSON")
            }
            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Bool(value)))
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Number(value.into())))
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Number(value.into())))
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(value)
                    .map(|n| UniqueJson(Value::Number(n)))
                    .ok_or_else(|| E::custom("invalid JSON number"))
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::String(value.to_owned())))
            }
            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::String(value)))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(UniqueJson(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(UniqueJson(Value::Array(values)))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut entries: A,
            ) -> Result<Self::Value, A::Error> {
                let mut map = serde_json::Map::new();
                while let Some((key, UniqueJson(value))) =
                    entries.next_entry::<String, UniqueJson>()?
                {
                    if map.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom("duplicate JSON object key"));
                    }
                }
                Ok(UniqueJson(Value::Object(map)))
            }
        }
        deserializer.deserialize_any(UniqueVisitor)
    }
}

fn refused() -> McpError {
    McpError::ConnectionError("Reviewed discovery refused.".into())
}

/// One private fixed-sequence JSON-over-HTTP transport. No arbitrary GET,
/// redirects, SSE-selected URLs, credentials, sessions, retries or stdio.
/// The legacy transport remains unchanged for unrelated callers.
struct DiscoveryTransport {
    endpoint: String,
    client: reqwest::Client,
    step: u8,
    started: bool,
    pending: Option<Value>,
}
impl DiscoveryTransport {
    fn new(endpoint: &str) -> Result<Self, DiscoveryError> {
        if endpoint_port(endpoint).is_none() {
            return Err(DiscoveryError::Invalid);
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(0)
            .connect_timeout(Duration::from_secs(2))
            .timeout(DEADLINE)
            .http1_only()
            .build()
            .map_err(|_| DiscoveryError::Unavailable)?;
        Ok(Self {
            endpoint: endpoint.into(),
            client,
            step: 0,
            started: false,
            pending: None,
        })
    }
}

#[async_trait]
impl McpTransport for DiscoveryTransport {
    async fn start(&mut self) -> Result<(), McpError> {
        if self.started {
            return Err(refused());
        }
        self.started = true;
        Ok(())
    }
    async fn send(&mut self, message: Value) -> Result<(), McpError> {
        if !self.started || self.pending.is_some() {
            return Err(refused());
        }
        let (method, id) = match self.step {
            0 => ("initialize", Some(1u64)),
            1 => ("notifications/initialized", None),
            2 => ("tools/list", Some(2u64)),
            _ => return Err(refused()),
        };
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || message.get("method").and_then(Value::as_str) != Some(method)
            || (id.is_some() && message.get("id").and_then(Value::as_u64) != id)
            || (id.is_none() && message.get("id").is_some())
        {
            return Err(refused());
        }
        let params = message.get("params").ok_or_else(refused)?;
        if (self.step == 0
            && (params.get("protocolVersion").and_then(Value::as_str) != Some("2024-11-05")
                || params.get("capabilities") != Some(&json!({}))))
            || (self.step > 0 && *params != json!({}))
        {
            return Err(refused());
        }
        let mut response = self
            .client
            .post(&self.endpoint)
            .header("Accept", "application/json, text/event-stream")
            .json(&message)
            .send()
            .await
            .map_err(|_| refused())?;
        // Sessionful and SSE endpoints are intentionally not in this slice.
        if response.headers().contains_key("mcp-session-id") || response.status().is_redirection() {
            return Err(refused());
        }
        if response.content_length().is_some_and(|n| n > CAP as u64) {
            return Err(refused());
        }
        if id.is_none() {
            if response.status() != reqwest::StatusCode::ACCEPTED {
                return Err(refused());
            }
        } else if response.status() != reqwest::StatusCode::OK
            || response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(';').next())
                .map(str::trim)
                != Some("application/json")
        {
            return Err(refused());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| refused())? {
            if chunk.len() > CAP.saturating_sub(bytes.len()) {
                return Err(refused());
            }
            bytes.extend_from_slice(&chunk);
        }
        if let Some(id) = id {
            let UniqueJson(reply) = serde_json::from_slice(&bytes).map_err(|_| refused())?;
            if reply.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                || reply.get("id").and_then(Value::as_u64) != Some(id)
                || reply.get("error").is_some()
                || reply.get("method").is_some()
            {
                return Err(refused());
            }
            let result = reply
                .get("result")
                .and_then(Value::as_object)
                .ok_or_else(refused)?;
            if self.step == 0 {
                if result.get("protocolVersion").and_then(Value::as_str) != Some("2024-11-05")
                    || !result
                        .get("capabilities")
                        .and_then(|v| v.get("tools"))
                        .is_some_and(Value::is_object)
                {
                    return Err(refused());
                }
            } else if result.get("nextCursor").is_some_and(|v| !v.is_null())
                || !result
                    .get("tools")
                    .and_then(Value::as_array)
                    .is_some_and(|v| v.len() <= 64)
            {
                return Err(refused());
            }
            self.pending = Some(reply);
        } else if !bytes.is_empty() {
            return Err(refused());
        }
        self.step += 1;
        Ok(())
    }
    async fn receive(&mut self) -> Result<Value, McpError> {
        self.pending.take().ok_or_else(refused)
    }
    async fn close(&mut self) -> Result<(), McpError> {
        self.pending = None;
        self.started = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    async fn request(stream: &mut TcpStream) -> Value {
        let mut buf = Vec::new();
        let mut one = [0; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut one).await.unwrap();
            buf.push(one[0]);
            assert!(buf.len() < 4096);
        }
        let header = String::from_utf8(buf).unwrap();
        let lower = header.to_ascii_lowercase();
        assert!(header.starts_with("POST /mcp HTTP/1.1\r\n"));
        assert!(
            !lower.contains("authorization:")
                && !lower.contains("cookie:")
                && !lower.contains("proxy-authorization:")
        );
        assert!(!lower.contains("mcp-session-id:"));
        let len: usize = lower
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(len < 4096);
        let mut body = vec![0; len];
        stream.read_exact(&mut body).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }
    async fn reply(stream: &mut TcpStream, status: &str, headers: &str, body: &[u8]) {
        stream
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        stream.write_all(body).await.unwrap();
    }
    fn init() -> Value {
        json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}})
    }
    fn list() -> Value {
        json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"fixture_tool","description":"untrusted description not returned","inputSchema":{"type":"object","properties":{"count":{"type":"integer","default":412},"text":{"type":"string","description":"untrusted hint"}},"required":["count"]}}]}})
    }
    async fn setup() -> (ReviewedRegistry, TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
        let mut registry = ReviewedRegistry::default();
        registry.register("fixture", &endpoint).unwrap();
        (registry, listener, endpoint)
    }
    fn approve(r: &ReviewedRegistry) -> ApprovedDiscovery {
        r.confirm_owner_review(r.prepare("fixture").unwrap())
            .unwrap()
    }
    async fn complete_fixture(listener: TcpListener, listing: Value) {
        complete_raw_fixture(listener, listing.to_string()).await;
    }
    async fn complete_raw_fixture(listener: TcpListener, listing: String) {
        let (mut s, _) = listener.accept().await.unwrap();
        let req = request(&mut s).await;
        assert_eq!(req["method"], "initialize");
        assert_eq!(req["id"], 1);
        assert_eq!(req["params"]["capabilities"], json!({}));
        reply(
            &mut s,
            "200 OK",
            "Content-Type: application/json\r\n",
            init().to_string().as_bytes(),
        )
        .await;
        drop(s);
        let (mut s, _) = listener.accept().await.unwrap();
        let req = request(&mut s).await;
        assert_eq!(req["method"], "notifications/initialized");
        assert!(req.get("id").is_none());
        reply(&mut s, "202 Accepted", "", b"").await;
        drop(s);
        let (mut s, _) = listener.accept().await.unwrap();
        let req = request(&mut s).await;
        assert_eq!(req["method"], "tools/list");
        assert_eq!(req["id"], 2);
        reply(
            &mut s,
            "200 OK",
            "Content-Type: application/json\r\n",
            listing.as_bytes(),
        )
        .await;
        drop(s);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn actual_reviewed_initialize_notification_and_tools_list() {
        let (r, l, endpoint) = setup().await;
        let review = r.prepare("fixture").unwrap();
        assert_eq!(review.endpoint(), endpoint);
        assert_eq!(review.name(), "fixture");
        assert!(tokio::time::timeout(Duration::from_millis(30), l.accept())
            .await
            .is_err());
        let grant = r.confirm_owner_review(review).unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(30), l.accept())
            .await
            .is_err());
        let task = tokio::spawn(complete_fixture(l, list()));
        let got = r.discover(grant).await.unwrap();
        assert_eq!(
            got,
            vec![ToolMetadata {
                name: "fixture_tool".into(),
                fields: vec![
                    FieldMetadata {
                        name: "count".into(),
                        kind: FieldKind::Integer,
                        required: true
                    },
                    FieldMetadata {
                        name: "text".into(),
                        kind: FieldKind::String,
                        required: false
                    },
                ]
            }]
        );
        assert!(!format!("{got:?}").contains("untrusted"));
        task.await.unwrap();
    }
    #[tokio::test]
    async fn invalid_stale_expired_cross_registry_and_denied_review_never_connect() {
        let (mut r, l, endpoint) = setup().await;
        for url in [
            "http://localhost:123/mcp",
            "http://127.0.0.2:123/mcp",
            "https://127.0.0.1:123/mcp",
            "http://127.0.0.1:0001/mcp",
            "http://127.0.0.1:123/mcp?x=y",
            "http://127.0.0.1:123/mcp/",
            "http://u@127.0.0.1:123/mcp",
            "http://127.0.0.1:0/mcp",
        ] {
            assert_eq!(r.register("wrong", url), Err(DiscoveryError::Invalid));
        }
        drop(r.prepare("fixture").unwrap()); // denied, no grant
        let stale = approve(&r);
        r.register("fixture", &endpoint).unwrap();
        assert_eq!(r.discover(stale).await, Err(DiscoveryError::Review));
        let mut expired = r.prepare("fixture").unwrap();
        expired.expires = Instant::now();
        assert!(matches!(
            r.confirm_owner_review(expired),
            Err(DiscoveryError::Review)
        ));
        let mut expired = approve(&r);
        expired.0.expires = Instant::now();
        assert_eq!(r.discover(expired).await, Err(DiscoveryError::Review));
        let mut other = ReviewedRegistry::default();
        other.register("fixture", &endpoint).unwrap();
        assert_eq!(
            other.discover(approve(&r)).await,
            Err(DiscoveryError::Review)
        );
        let removed = approve(&r);
        r.unregister("fixture");
        assert_eq!(r.discover(removed).await, Err(DiscoveryError::Review));
        assert!(tokio::time::timeout(Duration::from_millis(50), l.accept())
            .await
            .is_err());
    }
    #[tokio::test]
    async fn rejects_remote_chosen_redirect_without_following() {
        let (r, l, endpoint) = setup().await;
        let task = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            request(&mut s).await;
            reply(
                &mut s,
                "307 Temporary Redirect",
                &format!("Location: {endpoint}\r\n"),
                b"",
            )
            .await;
            drop(s);
            assert!(tokio::time::timeout(Duration::from_millis(100), l.accept())
                .await
                .is_err());
        });
        assert_eq!(
            r.discover(approve(&r)).await,
            Err(DiscoveryError::Unavailable)
        );
        task.await.unwrap();
    }
    #[tokio::test]
    async fn refuses_bad_init_id_capabilities_session_and_size_before_next_request() {
        for case in 0..6 {
            let (r, l, _) = setup().await;
            let task = tokio::spawn(async move {
                let (mut s, _) = l.accept().await.unwrap();
                request(&mut s).await;
                let mut value = init();
                let mut header = "Content-Type: application/json\r\n".to_string();
                match case {
                    0 => value["id"] = json!(999),
                    1 => value["result"]["capabilities"] = json!({}),
                    2 => value["result"]["protocolVersion"] = json!("2099-01-01"),
                    3 => header.push_str("Mcp-Session-Id: fixture-untrusted\r\n"),
                    4 => value["result"]["serverInfo"]["name"] = json!("a".repeat(CAP)),
                    5 => value["method"] = json!("sampling/createMessage"),
                    _ => unreachable!(),
                }
                reply(&mut s, "200 OK", &header, value.to_string().as_bytes()).await;
                drop(s);
                assert!(tokio::time::timeout(Duration::from_millis(50), l.accept())
                    .await
                    .is_err());
            });
            assert_eq!(
                r.discover(approve(&r)).await,
                Err(DiscoveryError::Unavailable),
                "case {case}"
            );
            task.await.unwrap();
        }
    }
    #[tokio::test]
    async fn refuses_pagination_invalid_schema_and_duplicate_names_no_partial_result() {
        for case in 0..6 {
            let (r, l, _) = setup().await;
            let mut value = list();
            match case {
                0 => value["result"]["nextCursor"] = json!("more"),
                1 => value["result"]["tools"][0]["inputSchema"]["required"] = json!(["unknown"]),
                2 => {
                    let tool = value["result"]["tools"][0].clone();
                    value["result"]["tools"].as_array_mut().unwrap().push(tool);
                }
                3 => {
                    value["result"]["tools"][0]["inputSchema"]["properties"]["count"]["type"] =
                        json!("unsupported")
                }
                4 => value["id"] = json!(42),
                5 => value["result"]["tools"][0]["name"] = json!("invalid name"),
                _ => unreachable!(),
            }
            let task = tokio::spawn(complete_fixture(l, value));
            assert_eq!(
                r.discover(approve(&r)).await,
                Err(DiscoveryError::Unavailable),
                "case {case}"
            );
            task.await.unwrap();
        }
    }
    #[tokio::test]
    async fn refuses_embedded_credential_shape_in_tool_or_field_without_echo() {
        let tokens = [
            format!("prefix_sk_live_{}_tail", "A".repeat(20)),
            format!("prefix_github_pat_{}_tail", "B".repeat(30)),
            format!("prefix_AIza{}.tail", "C".repeat(35)),
            format!("prefix_AKIA{}_tail", "D".repeat(16)),
            format!("prefix_ghp_{}_tail", "E".repeat(36)),
            "prefix_eyJheader.eyJpayload.signature".into(),
        ];
        for token in tokens {
            assert!(!safe_name(&token));
            for in_field in [false, true] {
                let (r, l, _) = setup().await;
                let mut value = list();
                if in_field {
                    value["result"]["tools"][0]["inputSchema"]["properties"][&token] =
                        json!({"type":"string"});
                } else {
                    value["result"]["tools"][0]["name"] = json!(token);
                }
                let task = tokio::spawn(complete_fixture(l, value));
                let error = r.discover(approve(&r)).await.unwrap_err();
                assert_eq!(error, DiscoveryError::Unavailable);
                assert!(!format!("{error:?} {error}").contains(&token));
                task.await.unwrap();
            }
        }
        assert!(safe_name("find_api_key_metadata"));
        assert!(safe_name("github_pat_status"));
        assert!(safe_name("stripe_sk_live_mode"));
    }

    #[tokio::test]
    async fn rejects_duplicate_json_keys_at_top_level_and_nested_escaped_aliases() {
        // Duplicate response ID and ambiguous nested property names (including
        // escaped equivalent keys) must not collapse into a valid Value.
        let raw_cases = [
            r#"{"jsonrpc":"2.0","id":99,"id":2,"result":{"tools":[]}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[],"tools":[]}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"fixture","inputSchema":{"type":"object","properties":{"count":{"type":"integer"},"c\u006funt":{"type":"string"}}}}]}}"#,
        ];
        for raw in raw_cases {
            let (r, l, _) = setup().await;
            let task = tokio::spawn(complete_raw_fixture(l, raw.into()));
            assert_eq!(
                r.discover(approve(&r)).await,
                Err(DiscoveryError::Unavailable)
            );
            task.await.unwrap();
        }
        // The strict parser also rejects ambiguity in initialize or ignored
        // nested values. This is the same parser used by the actual transport.
        for raw in [
            r#"{"id":1,"id":1}"#,
            r#"{"capabilities":{"tools":{},"tools":{}}}"#,
            r#"[{"a":null,"a":null}]"#,
        ] {
            assert!(serde_json::from_str::<UniqueJson>(raw).is_err());
        }
    }

    #[tokio::test]
    async fn streaming_body_bound_without_content_length() {
        let (r, l, _) = setup().await;
        let task = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            request(&mut s).await;
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").await.unwrap();
            let chunk = vec![b'a'; CAP / 2 + 1];
            for _ in 0..2 {
                s.write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                    .await
                    .unwrap();
                s.write_all(&chunk).await.unwrap();
                s.write_all(b"\r\n").await.unwrap();
            }
            // Even if the peer never finishes the chunked body, reading past
            // the bound must fail now, not await the final frame.
            let mut b = [0; 1];
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), s.read(&mut b))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
        });
        assert_eq!(
            r.discover(approve(&r)).await,
            Err(DiscoveryError::Unavailable)
        );
        task.await.unwrap();
    }

    #[tokio::test]
    async fn bounded_timeout_even_if_peer_hangs() {
        let (r, l, _) = setup().await;
        let mut grant = approve(&r);
        grant.0.expires = Instant::now() + Duration::from_millis(250);
        let task = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            request(&mut s).await;
            let mut b = [0; 1];
            // Client's deadline drops the response future and connection.
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), s.read(&mut b))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
        });
        assert_eq!(r.discover(grant).await, Err(DiscoveryError::Timeout));
        task.await.unwrap();
    }
}

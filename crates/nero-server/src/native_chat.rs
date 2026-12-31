//! Explicit, tool-free native text conversation mode.
//!
//! No AgentLoop/LocalAgentService, tool execution, plugins, memory, system/tool
//! records, implicit provider routing, external-process providers, or model
//! overrides. The configured OpenAI-compatible base URL is the sole destination.
//! A form is authorized for the exact local profile, HTTP session, and snapshot:
//! one-use in-process ticket + cross-process SQLite claim + atomic final CAS.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use axum::http::StatusCode;
use futures::StreamExt;
use nero_agent::session_scope::{
    append_http_turn, open_existing_http_db, require_http_session, snapshot_http_session,
    HttpSessionSnapshot, ScopeError, SessionDbIdentity,
};
use nero_config::GatewayConfig;
use reqwest::Url;
use rusqlite::{params, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};

pub const MAX_PROMPT_BYTES: usize = 8 * 1024;
const MAX_HISTORY_BYTES: usize = 48 * 1024;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_REPLY_BYTES: usize = 32 * 1024;
const MAX_TICKETS: usize = 256;
const TICKET_TTL: Duration = Duration::from_secs(300);

use crate::native_workspace::ChatComposer;

#[derive(Clone, Copy)]
pub struct ChatFailure {
    pub status: StatusCode,
    pub message: &'static str,
}

impl ChatFailure {
    fn bad(message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message,
        }
    }
    fn conflict() -> Self {
        Self { status: StatusCode::CONFLICT, message: "Conversation or profile changed, or another turn is in progress. Open the conversation again before retrying." }
    }
    fn unavailable() -> Self {
        Self { status: StatusCode::SERVICE_UNAVAILABLE, message: "The local native conversation store or explicitly configured text provider is unavailable." }
    }
    fn private_profile_required() -> Self {
        Self { status: StatusCode::SERVICE_UNAVAILABLE, message: "Native text requires a private, owner-controlled profile. Review profile directory permissions (0700) and sensitive files (0600), then refresh. Nero will not change existing file permissions." }
    }
    fn upstream() -> Self {
        Self { status: StatusCode::BAD_GATEWAY, message: "The configured model did not return a verified text answer. No messages were saved. It may have received this request." }
    }
}
fn scope_error(err: ScopeError) -> ChatFailure {
    match err {
        ScopeError::NotFound => ChatFailure {
            status: StatusCode::NOT_FOUND,
            message: "Native HTTP conversation not found.",
        },
        ScopeError::Invalid => ChatFailure::bad("Native conversation was not accepted."),
        ScopeError::Unavailable => ChatFailure::unavailable(),
        ScopeError::Conflict => ChatFailure::conflict(),
    }
}

/// Only metadata, never configuration or credential file bytes.
#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProfileStamp {
    config: Option<FileStamp>,
    env: Option<FileStamp>,
    cli_config: Option<FileStamp>,
    gateway: Option<FileStamp>,
}
#[cfg(unix)]
fn file_stamp(path: &Path, owner: u32) -> Result<Option<FileStamp>, ChatFailure> {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ChatFailure::unavailable()),
        Ok(meta)
            if meta.file_type().is_file()
                && meta.nlink() == 1
                && meta.uid() == owner
                && meta.mode() & 0o077 == 0 =>
        {
            Ok(Some(FileStamp {
                len: meta.len(),
                modified: meta.modified().ok(),
                dev: meta.dev(),
                ino: meta.ino(),
            }))
        }
        Ok(_) => Err(ChatFailure::private_profile_required()),
    }
}
#[cfg(unix)]
pub(crate) fn profile_stamp(home: &Path) -> Result<ProfileStamp, ChatFailure> {
    use std::os::unix::fs::MetadataExt;
    let root = std::fs::symlink_metadata(home).map_err(|_| ChatFailure::unavailable())?;
    let owner = unsafe { libc::geteuid() };
    if !root.is_dir()
        || root.file_type().is_symlink()
        || root.uid() != owner
        || root.mode() & 0o077 != 0
    {
        return Err(ChatFailure::private_profile_required());
    }
    Ok(ProfileStamp {
        config: file_stamp(&home.join("config.yaml"), owner)?,
        env: file_stamp(&home.join(".env"), owner)?,
        cli_config: file_stamp(&home.join("cli-config.yaml"), owner)?,
        gateway: file_stamp(&home.join("gateway.json"), owner)?,
    })
}
#[cfg(not(unix))]
pub(crate) fn profile_stamp(_home: &Path) -> Result<ProfileStamp, ChatFailure> {
    Err(ChatFailure::private_profile_required())
}

/// Shared native web and desktop text-only context. No raw config output or
/// public request override. The desktop binds the exact explicit profile file
/// at load time; the web binds the already loaded immutable server config.
#[derive(Clone)]
pub struct NativeTextContext {
    home: PathBuf,
    config: Arc<GatewayConfig>,
    loaded_stamp: Option<ProfileStamp>,
}
impl NativeTextContext {
    pub(crate) fn from_loaded_server(home: PathBuf, config: Arc<GatewayConfig>) -> Self {
        Self {
            home,
            config,
            loaded_stamp: None,
        }
    }

    /// Selected-profile config only. Do not invoke ambient .env discovery or
    /// fall back to a hosted provider. Open no-follow, bound file size, and
    /// verify file ownership/identity before parsing credentials in memory.
    #[cfg(unix)]
    pub fn from_explicit_profile(home: PathBuf) -> Result<Self, ChatFailure> {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        // Shared helper enforces regular owned profile/store, no symlink
        // ancestors or unsafe sidecars. This also verifies an existing DB.
        let before = profile_stamp(&home)?;
        let (_, identity) = open_existing_http_db(&home, false).map_err(scope_error)?;
        let expected = before
            .config
            .as_ref()
            .ok_or_else(ChatFailure::unavailable)?;
        if expected.len > 2 * 1024 * 1024 {
            return Err(ChatFailure::unavailable());
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(home.join("config.yaml"))
            .map_err(|_| ChatFailure::unavailable())?;
        let meta = file.metadata().map_err(|_| ChatFailure::unavailable())?;
        let owner = std::fs::symlink_metadata(&home)
            .map_err(|_| ChatFailure::unavailable())?
            .uid();
        if !meta.file_type().is_file()
            || meta.nlink() != 1
            || meta.uid() != owner
            || meta.mode() & 0o077 != 0
        {
            return Err(ChatFailure::private_profile_required());
        }
        if meta.dev() != expected.dev || meta.ino() != expected.ino || meta.len() != expected.len {
            return Err(ChatFailure::unavailable());
        }
        let mut bytes = Vec::new();
        file.take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ChatFailure::unavailable())?;
        if bytes.len() > 2 * 1024 * 1024 {
            return Err(ChatFailure::unavailable());
        }
        let config: GatewayConfig =
            serde_yaml::from_slice(&bytes).map_err(|_| ChatFailure::unavailable())?;
        nero_config::validate_config(&config).map_err(|_| ChatFailure::unavailable())?;
        if provider(&config).is_none() {
            return Err(ChatFailure::unavailable());
        }
        let (_, current) = open_existing_http_db(&home, false).map_err(scope_error)?;
        if current != identity || profile_stamp(&home)? != before {
            return Err(ChatFailure::conflict());
        }
        Ok(Self {
            home,
            config: Arc::new(config),
            loaded_stamp: Some(before),
        })
    }
    #[cfg(not(unix))]
    pub fn from_explicit_profile(_home: PathBuf) -> Result<Self, ChatFailure> {
        Err(ChatFailure::unavailable())
    }
    fn stamp(&self) -> Result<ProfileStamp, ChatFailure> {
        let current = profile_stamp(&self.home)?;
        if self
            .loaded_stamp
            .as_ref()
            .is_some_and(|old| old != &current)
        {
            return Err(ChatFailure::conflict());
        }
        Ok(current)
    }
}
/// No Debug or Serialize: may contain the explicitly configured credential.
struct TextProvider<'a> {
    route: String,
    model: String,
    url: Url,
    key_spec: Option<&'a str>,
    max_tokens: u32,
    temperature: Option<f32>,
}
fn explicit_key(value: &str) -> Option<String> {
    // Only an explicitly named environment reference, never default/fallback
    // provider environment lookup or another provider's credential.
    let key = if let Some(name) = value.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        std::env::var(name).ok()?
    } else {
        value.to_owned()
    };
    if key.trim().is_empty() || key.len() > 8192 || key.chars().any(char::is_control) {
        None
    } else {
        Some(key)
    }
}
fn provider(config: &GatewayConfig) -> Option<TextProvider<'_>> {
    let route = config.model.as_deref()?;
    let (name, model) = route.split_once(':')?;
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || model.is_empty()
        || model.len() > 200
        || model.chars().any(|c| c.is_whitespace() || c.is_control())
        || nero_config::retired_provider::retired_provider_name(name)
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "anthropic" | "bedrock" | "copilot" | "openai-codex"
        )
        || config.smart_model_routing.enabled
        || config.proxy.is_some()
    {
        return None;
    }
    let configured = config.llm_providers.get(name)?;
    // Do not silently discard custom routing, rate limits, subprocess or OAuth
    // behavior, credential rotation, or extra provider request constraints.
    if configured.command.is_some()
        || !configured.args.is_empty()
        || configured.oauth_token_url.is_some()
        || configured.oauth_client_id.is_some()
        || !configured.credential_pool.is_empty()
        || !configured.provider_order.is_empty()
        || configured.extra_body.is_some()
        || configured.rate_limit.is_some()
    {
        return None;
    }
    let base = configured.base_url.as_deref()?;
    if nero_config::retired_provider::retired_provider_endpoint(base) {
        return None;
    }
    let mut url = Url::parse(base).ok()?;
    let direct_loopback = matches!(
        url.host_str(),
        Some("127.0.0.1" | "[::1]" | "::1" | "localhost")
    );
    if url.cannot_be_a_base()
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || (url.scheme() == "http" && direct_loopback))
    {
        return None;
    }
    // Validate only the credential reference on GET. Resolve the exact
    // value only inside complete(), after explicit scoped POST authorization.
    let key_spec = match configured.api_key.as_deref() {
        Some(value)
            if !value.trim().is_empty()
                && value.len() <= 8192
                && !value.chars().any(char::is_control) =>
        {
            Some(value)
        }
        None if direct_loopback => None,
        _ => return None,
    };
    // Configured base is a base URL, never a request-supplied endpoint.
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .push("chat")
        .push("completions");
    let max_tokens = configured.max_tokens.unwrap_or(2048).min(2048);
    if max_tokens == 0 {
        return None;
    }
    if configured
        .temperature
        .is_some_and(|v| !v.is_finite() || !(0.0..=2.0).contains(&v))
    {
        return None;
    }
    Some(TextProvider {
        route: route.to_owned(),
        model: model.to_owned(),
        url,
        key_spec,
        max_tokens,
        temperature: configured.temperature,
    })
}

struct Ticket {
    home: PathBuf,
    profile: ProfileStamp,
    identity: SessionDbIdentity,
    revision: [u8; 32],
    owner: Weak<GatewayConfig>,
    session: String,
    expires: Instant,
}
fn book() -> &'static Mutex<HashMap<String, Ticket>> {
    static BOOK: OnceLock<Mutex<HashMap<String, Ticket>>> = OnceLock::new();
    BOOK.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn composer(
    context: &NativeTextContext,
    id: &str,
    snapshot: &HttpSessionSnapshot,
) -> Option<ChatComposer> {
    let provider = provider(&context.config)?;
    let profile = context.stamp().ok()?;
    let mut book = book().lock().ok()?;
    let now = Instant::now();
    book.retain(|_, ticket| ticket.expires > now);
    if book.len() >= MAX_TICKETS {
        if let Some(old) = book
            .iter()
            .min_by_key(|(_, t)| t.expires)
            .map(|(key, _)| key.clone())
        {
            book.remove(&old);
        }
    }
    let token = uuid::Uuid::new_v4().to_string();
    book.insert(
        token.clone(),
        Ticket {
            home: context.home.clone(),
            profile,
            identity: snapshot.identity.clone(),
            revision: snapshot.revision,
            owner: Arc::downgrade(&context.config),
            session: id.to_owned(),
            expires: now + TICKET_TTL,
        },
    );
    // Show destination origin + selected model; never raw key/config or query.
    Some(ChatComposer {
        ticket: token,
        destination: format!(
            "{} · {}",
            provider.url.origin().ascii_serialization(),
            provider.route
        ),
    })
}

pub(crate) fn configured_native_route(config:&GatewayConfig)->Option<(&str,&str)> {
    // Validation only; provider() does not resolve credentials or make a request.
    provider(config)?;
    config.model.as_deref()?.split_once(':')
}

fn take_ticket(context: &NativeTextContext, id: &str, token: &str) -> Result<Ticket, ChatFailure> {
    if token.len() != 36 || uuid::Uuid::parse_str(token).is_err() {
        return Err(ChatFailure::conflict());
    }
    let mut book = book().lock().map_err(|_| ChatFailure::unavailable())?;
    let ticket = book.get(token).ok_or_else(ChatFailure::conflict)?;
    if ticket.expires <= Instant::now()
        || ticket.session != id
        || ticket.home != context.home
        || !ticket
            .owner
            .upgrade()
            .is_some_and(|owner| Arc::ptr_eq(&owner, &context.config))
    {
        return Err(ChatFailure::conflict());
    }
    // One-use even if the later provider request fails. Refresh explicitly for
    // a fresh ticket; no automatic retry of a potentially billed request.
    book.remove(token).ok_or_else(ChatFailure::conflict)
}

/// SQLite cross-process single-turn claim. Created only on explicit POST.
/// Never hold a SQLite write lock across inference. CAS append rechecks the
/// exact initial revision; unrelated writes are not lost or overwritten.
struct Claim {
    home: PathBuf,
    identity: SessionDbIdentity,
    session: String,
    claim_id: String,
}
impl Claim {
    fn acquire(ticket: &Ticket) -> Result<Self, ChatFailure> {
        let (mut conn, identity) =
            open_existing_http_db(&ticket.home, true).map_err(scope_error)?;
        if identity != ticket.identity {
            return Err(ChatFailure::conflict());
        }
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ChatFailure::unavailable())?;
        require_http_session(&tx, &ticket.session).map_err(scope_error)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS nero_native_turn_claims (
             session_id TEXT PRIMARY KEY, claim_id TEXT NOT NULL, expires_at INTEGER NOT NULL
        )",
        )
        .map_err(|_| ChatFailure::unavailable())?;
        let now = chrono::Utc::now().timestamp();
        tx.execute(
            "DELETE FROM nero_native_turn_claims WHERE session_id=?1 AND expires_at <= ?2",
            params![ticket.session, now],
        )
        .map_err(|_| ChatFailure::unavailable())?;
        let claim_id = uuid::Uuid::new_v4().to_string();
        let inserted=tx.execute("INSERT OR IGNORE INTO nero_native_turn_claims(session_id,claim_id,expires_at) VALUES(?1,?2,?3)",
             params![ticket.session,claim_id,now+90]).map_err(|_|ChatFailure::unavailable())?;
        if inserted != 1 {
            return Err(ChatFailure::conflict());
        }
        tx.commit().map_err(|_| ChatFailure::unavailable())?;
        Ok(Self {
            home: ticket.home.clone(),
            identity,
            session: ticket.session.clone(),
            claim_id,
        })
    }
    fn still_owned(&self) -> Result<(), ChatFailure> {
        let (conn, identity) = open_existing_http_db(&self.home, false).map_err(scope_error)?;
        if identity != self.identity {
            return Err(ChatFailure::conflict());
        }
        let owned=conn.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE session_id=?1 AND claim_id=?2 AND expires_at>?3)",
            params![self.session,self.claim_id,chrono::Utc::now().timestamp()],|row|row.get::<_,bool>(0)).map_err(|_|ChatFailure::unavailable())?;
        if !owned {
            return Err(ChatFailure::conflict());
        }
        Ok(())
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        // Never clean up a replacement or foreign store; expiry handles crashes.
        if let Ok((conn, identity)) = open_existing_http_db(&self.home, true) {
            if identity == self.identity {
                let _ = conn.execute(
                    "DELETE FROM nero_native_turn_claims WHERE session_id=?1 AND claim_id=?2",
                    params![self.session, self.claim_id],
                );
            }
        }
    }
}

#[derive(Deserialize)]
pub struct SendForm {
    pub ticket: String,
    pub text: String,
    pub tabs: Option<String>,
    pub active: Option<i64>,
}

fn valid_text(text: &str, max: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= max
        && !text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
}

pub fn visible(snapshot: &HttpSessionSnapshot) -> Vec<crate::native_workspace::VisibleMessage> {
    let mut messages: Vec<_> = snapshot
        .messages
        .iter()
        .rev()
        .filter(|m| matches!(m.role.as_str(), "user" | "assistant"))
        .take(50)
        .map(|m| crate::native_workspace::VisibleMessage {
            id: m.id,
            assistant: m.role == "assistant",
            text: m
                .content
                .as_deref()
                .unwrap_or("")
                .chars()
                .take(20_000)
                .collect(),
        })
        .collect();
    messages.reverse();
    messages
}
fn prompt_history(snapshot: &HttpSessionSnapshot, user: &str) -> Vec<Value> {
    let mut remaining = MAX_HISTORY_BYTES;
    let mut history = Vec::new();
    // Only visible text, no system/tool metadata or hidden history. Limit prior
    // context by both visible-message count and byte budget, newest first.
    for m in visible(snapshot).into_iter().rev() {
        if m.text.is_empty() {
            continue;
        }
        if !valid_text(&m.text, remaining) {
            break;
        }
        remaining -= m.text.len();
        history.push(json!({"role":if m.assistant{"assistant"}else{"user"},"content":m.text}));
    }
    history.reverse();
    history.push(json!({"role":"user","content":user}));
    history
}
async fn complete(
    provider: &TextProvider<'_>,
    messages: Vec<Value>,
) -> Result<String, ChatFailure> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(40));
    if matches!(
        provider.url.host_str(),
        Some("127.0.0.1" | "[::1]" | "::1" | "localhost")
    ) {
        // Explicitly local configured endpoints must never leave the machine
        // via an ambient HTTP proxy, and localhost must resolve to loopback.
        builder = builder.no_proxy();
        if provider.url.host_str() == Some("localhost") {
            builder = builder.resolve(
                "localhost",
                std::net::SocketAddr::from((
                    [127, 0, 0, 1],
                    provider.url.port_or_known_default().unwrap_or(80),
                )),
            );
        }
    }
    let client = builder.build().map_err(|_| ChatFailure::unavailable())?;
    let mut body = json!({"model":provider.model,"messages":messages,"max_tokens":provider.max_tokens,"stream":false});
    if let Some(temp) = provider.temperature {
        body["temperature"] = json!(temp);
    }
    // No tools/functions, extra body, provider fallback or retry.
    let mut request = client.post(provider.url.clone()).json(&body);
    if let Some(spec) = provider.key_spec {
        let key = explicit_key(spec).ok_or_else(ChatFailure::unavailable)?;
        request = request.bearer_auth(key);
    }
    let response = request.send().await.map_err(|_| ChatFailure::upstream())?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE_BYTES as u64)
    {
        return Err(ChatFailure::upstream());
    }
    let mut data = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(next) = stream.next().await {
        let chunk = next.map_err(|_| ChatFailure::upstream())?;
        if data.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(ChatFailure::upstream());
        }
        data.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&data).map_err(|_| ChatFailure::upstream())?;
    let choices = value
        .get("choices")
        .and_then(Value::as_array)
        .filter(|c| c.len() == 1)
        .ok_or_else(ChatFailure::upstream)?;
    let choice = &choices[0];
    let m = choice.get("message").ok_or_else(ChatFailure::upstream)?;
    if choice.get("finish_reason").and_then(Value::as_str) != Some("stop")
        || m.get("role").and_then(Value::as_str) != Some("assistant")
        || m.get("function_call").is_some_and(|v| !v.is_null())
        || m.get("tool_calls")
            .is_some_and(|v| !v.is_null() && !v.as_array().is_some_and(Vec::is_empty))
    {
        return Err(ChatFailure::upstream());
    }
    let text = m
        .get("content")
        .and_then(Value::as_str)
        .filter(|s| valid_text(s, MAX_REPLY_BYTES))
        .ok_or_else(ChatFailure::upstream)?;
    Ok(text.to_owned())
}

fn verify_snapshot(ticket: &Ticket) -> Result<HttpSessionSnapshot, ChatFailure> {
    if profile_stamp(&ticket.home)? != ticket.profile {
        return Err(ChatFailure::conflict());
    }
    let snapshot = snapshot_http_session(&ticket.home, &ticket.session).map_err(scope_error)?;
    if snapshot.identity != ticket.identity || snapshot.revision != ticket.revision {
        return Err(ChatFailure::conflict());
    }
    Ok(snapshot)
}

pub async fn submit(
    context: &NativeTextContext,
    id: &str,
    form: &SendForm,
) -> Result<(), ChatFailure> {
    submit_with_cancel(context, id, form, None).await
}

/// Best-effort desktop cancellation: prevents a not-yet-issued request or
/// not-yet-committed turn from proceeding after the owner closes/switches
/// profile. A provider may already have received the request. Atomic CAS still
/// protects the exact session if cancellation races a committed turn.
pub async fn submit_with_cancel(
    context: &NativeTextContext,
    id: &str,
    form: &SendForm,
    cancel: Option<&AtomicBool>,
) -> Result<(), ChatFailure> {
    let check_cancel = || {
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            Err(ChatFailure{status:StatusCode::CONFLICT,message:"Native text send was cancelled before saving. The provider may have received the request."})
        } else {
            Ok(())
        }
    };
    check_cancel()?;
    if !valid_text(&form.text, MAX_PROMPT_BYTES) {
        return Err(ChatFailure::bad(
            "Enter a non-empty message of up to 8 KiB.",
        ));
    }
    context.stamp()?;
    let ticket = take_ticket(context, id, &form.ticket)?;
    let configured = provider(&context.config).ok_or_else(ChatFailure::unavailable)?;
    // Refuse stale ownership/revision before any provider request and again
    // after acquiring the exclusive per-session claim.
    drop(verify_snapshot(&ticket)?);
    let claim = Claim::acquire(&ticket)?;
    let snapshot = verify_snapshot(&ticket)?;
    let history = prompt_history(&snapshot, &form.text);
    drop(snapshot);
    check_cancel()?;
    let answer = if let Some(flag) = cancel {
        tokio::select! {
            answer=complete(&configured,history)=>answer?,
            _=async{
                while !flag.load(Ordering::Acquire){tokio::time::sleep(Duration::from_millis(100)).await;}
            }=>return Err(ChatFailure{status:StatusCode::CONFLICT,message:"Native text send was cancelled before saving. The provider may have received the request."}),
        }
    } else {
        complete(&configured, history).await?
    };
    check_cancel()?;
    claim.still_owned()?;
    // A profile change or concurrent session write invalidates the answer.
    // The provider may have answered, but never append it to a wrong session.
    drop(verify_snapshot(&ticket)?);
    check_cancel()?;
    append_http_turn(
        &ticket.home,
        id,
        &ticket.identity,
        &ticket.revision,
        &form.text,
        &answer,
        Some(&configured.route),
    )
    .map_err(scope_error)?;
    drop(claim);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_mode_requires_explicit_compatible_destination() {
        let mut cfg = GatewayConfig::default();
        assert!(provider(&cfg).is_none());
        cfg.model = Some("fixture:local".into());
        cfg.llm_providers.insert(
            "fixture".into(),
            nero_config::LlmProviderConfig {
                base_url: Some("http://127.0.0.1:8888/v1/".into()),
                ..Default::default()
            },
        );
        let route = provider(&cfg).unwrap();
        assert_eq!(
            route.url.as_str(),
            "http://127.0.0.1:8888/v1/chat/completions"
        );
        for bad in [
            "http://external.example/v1",
            "https://a.nousresearch.com/v1",
            "https://user:secret@example.com/v1",
            "https://example.com/v1?token=private",
            "https://example.com/v1#private",
        ] {
            cfg.llm_providers.get_mut("fixture").unwrap().base_url = Some(bad.into());
            assert!(provider(&cfg).is_none());
        }
        let provider_config = cfg.llm_providers.get_mut("fixture").unwrap();
        provider_config.base_url = Some("http://127.0.0.1:8888/v1".into());
        provider_config.command = Some("not-executed".into());
        assert!(provider(&cfg).is_none());
    }
    #[test]
    fn text_payload_bounds() {
        assert!(valid_text("question\nline", MAX_PROMPT_BYTES));
        assert!(!valid_text(" ", MAX_PROMPT_BYTES));
        assert!(!valid_text("hidden\0payload", MAX_PROMPT_BYTES));
        assert!(!valid_text(
            &"a".repeat(MAX_PROMPT_BYTES + 1),
            MAX_PROMPT_BYTES
        ));
    }
}

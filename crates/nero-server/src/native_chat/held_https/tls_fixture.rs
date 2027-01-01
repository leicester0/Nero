//! Actual synthetic TLS fixture. All sockets bind 127.0.0.1, test-only
//! private root trust/pin, deny fallback DNS. No real credential or provider.
use super::{fixture_der::*, *};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Notify,
    task::JoinHandle,
};

const HOST: &str = "api.nero-fixture.example.com";
const BASE: &str = "https://api.nero-fixture.example.com/v1";
const BODY: &[u8] = br#"{"model":"vendor/model","messages":[{"role":"user","content":"fixture"}]}"#;
const REPLY: &[u8] =
    br#"{"model":"vendor/model","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"fixture"}}]}"#;
#[derive(Clone, Copy)]
pub(super) enum Mode {
    Ok,
    TextPayload(&'static [u8]),
    GatedReply,
    Redirect,
    DropBeforeHeaders,
    PausedHeaders,
    PartialBody,
    Oversize,
}

#[derive(Default)]
struct Counters {
    tcp: AtomicUsize,
    requests: AtomicUsize,
    exact: AtomicUsize,
    dns: AtomicUsize,
    arrival: Notify,
    paused: Notify,
    closed: Notify,
    release: Notify,
}

struct DenyDns(Arc<Counters>);
impl reqwest::dns::Resolve for DenyDns {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        self.0.dns.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(std::io::Error::other("synthetic DNS fallback refused").into()) })
    }
}

pub(super) struct Fixture {
    addr: SocketAddr,
    count: Arc<Counters>,
    task: JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn start(mode: Mode, wrong_san: bool) -> Self {
        Self::start_inner(mode, wrong_san, None).await
    }
    pub(super) async fn authenticated(mode: Mode, body: serde_json::Value) -> Self {
        Self::start_inner(mode, false, Some(body)).await
    }
    async fn start_inner(
        mode: Mode,
        wrong_san: bool,
        expected_authenticated_body: Option<serde_json::Value>,
    ) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(if wrong_san {
                WRONG_SAN_LEAF.to_vec()
            } else {
                FIXTURE_LEAF.to_vec()
            })],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(PUBLIC_TEST_LEAF_KEY.to_vec())),
        )
        .unwrap();
        let tls = tokio_rustls::TlsAcceptor::from(Arc::new(server));
        let count = Arc::new(Counters::default());
        let shared = count.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                shared.tcp.fetch_add(1, Ordering::SeqCst);
                let Ok(Ok(mut stream)) =
                    tokio::time::timeout(Duration::from_secs(3), tls.accept(socket)).await
                else {
                    continue;
                };
                let sni = stream.get_ref().1.server_name() == Some(HOST);
                // Bounded raw HTTP/1.1 fixture parsing. No secrets logged.
                let request = tokio::time::timeout(Duration::from_secs(2), async {
                    let mut headers = Vec::new();
                    while !headers.ends_with(b"\r\n\r\n") {
                        if headers.len() >= 8192 {
                            return None;
                        }
                        headers.push(stream.read_u8().await.ok()?);
                    }
                    let text = std::str::from_utf8(&headers).ok()?;
                    let mut lines = text.split("\r\n");
                    let exact_line = lines.next() == Some("POST /v1/chat/completions HTTP/1.1");
                    let mut length = None;
                    let mut host = false;
                    let mut auth = None;
                    for line in lines {
                        let Some((name, value)) = line.split_once(':') else {
                            continue;
                        };
                        if name.eq_ignore_ascii_case("content-length") {
                            if length.is_some() {
                                return None;
                            }
                            length = Some(value.trim().parse::<usize>().ok()?);
                        }
                        if name.eq_ignore_ascii_case("host") {
                            host = value.trim() == HOST;
                        }
                        if name.eq_ignore_ascii_case("authorization") {
                            if auth.is_some() {
                                return None;
                            }
                            auth = Some(value.trim() == "Bearer SYNTHETIC_ONLY_fixture_token");
                        }
                    }
                    let length = length?;
                    if length > 8192 {
                        return None;
                    }
                    let mut body = vec![0; length];
                    stream.read_exact(&mut body).await.ok()?;
                    let valid = match &expected_authenticated_body {
                        Some(expected) => {
                            auth == Some(true)
                                && serde_json::from_slice::<serde_json::Value>(&body)
                                    .is_ok_and(|value| &value == expected)
                        }
                        None => auth.is_none() && body == BODY,
                    };
                    Some(exact_line && sni && host && valid)
                })
                .await;
                let Ok(Some(exact)) = request else {
                    continue;
                };
                shared.requests.fetch_add(1, Ordering::SeqCst);
                if exact {
                    shared.exact.fetch_add(1, Ordering::SeqCst);
                }
                shared.arrival.notify_one();
                match mode {
                    Mode::DropBeforeHeaders => {}
                    Mode::PausedHeaders | Mode::PartialBody => {
                        if matches!(mode, Mode::PartialBody) {
                            let _=stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{").await;
                            let _ = stream.flush().await;
                        }
                        shared.paused.notify_one();
                        // Client cancellation should retire its connection.
                        // The timeout bounds a broken fixture, not a retry.
                        let mut byte = [0];
                        if matches!(
                            tokio::time::timeout(Duration::from_secs(3), stream.read(&mut byte))
                                .await,
                            Ok(Ok(0)) | Ok(Err(_))
                        ) {
                            shared.closed.notify_one();
                        }
                    }
                    Mode::Redirect => {
                        let _=stream.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        let _ = stream.shutdown().await;
                    }
                    Mode::Ok | Mode::TextPayload(_) | Mode::GatedReply => {
                        if matches!(mode, Mode::GatedReply) {
                            shared.paused.notify_one();
                            if tokio::time::timeout(
                                Duration::from_secs(3),
                                shared.release.notified(),
                            )
                            .await
                            .is_err()
                            {
                                continue;
                            }
                        }
                        let reply = match mode {
                            Mode::TextPayload(bytes) => bytes,
                            _ => REPLY,
                        };
                        let header=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",reply.len());
                        let _ = stream.write_all(header.as_bytes()).await;
                        let _ = stream.write_all(reply).await;
                        let _ = stream.shutdown().await;
                    }
                    Mode::Oversize => {
                        let _=stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n10001\r\n").await;
                        let _ = stream.write_all(&vec![b'x'; 65537]).await;
                        let _ = stream.write_all(b"\r\n0\r\n\r\n").await;
                        let _ = stream.shutdown().await;
                    }
                }
            }
        });
        Self { addr, count, task }
    }

    fn pinned(&self, trust: bool, proxy: Option<SocketAddr>, budget: Duration) -> PinnedHttps {
        assert!(self.addr.ip().is_loopback());
        let route =
            HeldHttpsRoute::from_supplied_metadata("fixture", BASE, "vendor/model").unwrap();
        self.pinned_exact(&route, Instant::now() + budget, trust, proxy)
    }
    pub(super) fn authenticated_pin(
        &self,
        route: &HeldHttpsRoute,
        deadline: Instant,
    ) -> PinnedHttps {
        self.pinned_exact(route, deadline, true, None)
    }
    fn pinned_exact(
        &self,
        route: &HeldHttpsRoute,
        deadline: Instant,
        trust: bool,
        proxy: Option<SocketAddr>,
    ) -> PinnedHttps {
        assert!(self.addr.ip().is_loopback());
        assert!(route.base() == BASE && route.host() == HOST);
        // No production override, no global trust or environment change.
        // Exact fixture root only; every unpinned hostname fails before DNS.
        let mut builder = reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            .dns_resolver(Arc::new(DenyDns(self.count.clone())));
        if trust {
            builder =
                builder.add_root_certificate(reqwest::Certificate::from_der(FIXTURE_CA).unwrap());
        }
        if let Some(proxy) = proxy {
            assert!(proxy.ip().is_loopback());
            builder = builder.proxy(reqwest::Proxy::all(format!("http://{proxy}")).unwrap());
        }
        PinnedHttps::from_validated_pin(route, self.addr, deadline, builder).unwrap()
    }
    pub(super) fn assert_counts(&self, requests: usize, exact: usize) {
        assert_eq!(self.count.tcp.load(Ordering::SeqCst), 1);
        assert_eq!(self.count.requests.load(Ordering::SeqCst), requests);
        assert_eq!(self.count.exact.load(Ordering::SeqCst), exact);
        assert_eq!(self.count.dns.load(Ordering::SeqCst), 0);
    }
    pub(super) fn assert_zero(&self) {
        assert_eq!(self.count.tcp.load(Ordering::SeqCst), 0);
        assert_eq!(self.count.requests.load(Ordering::SeqCst), 0);
        assert_eq!(self.count.dns.load(Ordering::SeqCst), 0);
    }
    pub(super) async fn wait_paused(&self) {
        tokio::time::timeout(Duration::from_secs(3), self.count.paused.notified())
            .await
            .unwrap();
    }
    pub(super) fn release(&self) {
        self.count.release.notify_one();
    }
    pub(super) async fn wait_closed(&self) {
        tokio::time::timeout(Duration::from_secs(3), self.count.closed.notified())
            .await
            .unwrap();
    }
}

async fn exchange(pinned: PinnedHttps) -> Result<Vec<u8>, PinError> {
    let response = pinned
        .completion_request()?
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(BODY.to_vec())
        .send()
        .await
        .map_err(|_| PinError::Unavailable)?;
    receive_complete(response, pinned.deadline).await
}

#[tokio::test]
async fn held_https_tls_actual_pin_sni_certificate_and_proxy_no_fallback() {
    let fixture = Fixture::start(Mode::Ok, false).await;
    let proxy = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let client = fixture.pinned(
        true,
        Some(proxy.local_addr().unwrap()),
        Duration::from_secs(4),
    );
    assert_eq!(exchange(client).await.unwrap(), REPLY);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), proxy.accept())
            .await
            .is_err()
    );
    fixture.assert_counts(1, 1);
    // Real TLS invalid root and separately wrong hostname both fail before
    // the HTTP body/header, even though the loopback TCP socket was opened.
    for (trust, wrong_san) in [(false, false), (true, true)] {
        let fixture = Fixture::start(Mode::Ok, wrong_san).await;
        assert_eq!(
            exchange(fixture.pinned(trust, None, Duration::from_secs(4))).await,
            Err(PinError::Unavailable)
        );
        fixture.assert_counts(0, 0);
    }
}

#[tokio::test]
async fn held_https_tls_actual_redirect_drop_and_overlimit_no_retry() {
    for mode in [Mode::Redirect, Mode::DropBeforeHeaders, Mode::Oversize] {
        let fixture = Fixture::start(mode, false).await;
        assert_eq!(
            exchange(fixture.pinned(true, None, Duration::from_secs(4))).await,
            Err(PinError::Unavailable)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        fixture.assert_counts(1, 1);
    }
}

#[tokio::test]
async fn held_https_tls_actual_cancel_preheaders_and_partial_response() {
    for mode in [Mode::PausedHeaders, Mode::PartialBody] {
        let fixture = Fixture::start(mode, false).await;
        let task = tokio::spawn(exchange(fixture.pinned(
            true,
            None,
            Duration::from_secs(20),
        )));
        tokio::time::timeout(Duration::from_secs(3), fixture.count.paused.notified())
            .await
            .unwrap();
        task.abort();
        assert!(tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap_err()
            .is_cancelled());
        tokio::time::timeout(Duration::from_secs(3), fixture.count.closed.notified())
            .await
            .unwrap();
        fixture.assert_counts(1, 1);
    }
}

#[tokio::test]
async fn held_https_tls_actual_strict_text_response_no_model_tool_duplicate_or_credential_echo() {
    const BAD:&[&[u8]]=&[
        br#"{"model":"vendor/other","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"fixture"}}]}"#,
        br#"{"model":"vendor/model","model":"vendor/model","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"fixture"}}]}"#,
        br#"{"model":"vendor/model","choices":[{"finish_reason":"length","message":{"role":"assistant","content":"partial"}}]}"#,
        br#"{"model":"vendor/model","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"fixture","tool_calls":[{"id":"fixture"}]}}]}"#,
        br#"{"model":"vendor/model","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"fixture","tool_calls":[{"id":"fixture"}],"tool_\u0063alls":null}}]}"#,
        br#"{"model":"vendor/model","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"SYNTHETIC_ONLY_fixture_token"}}]}"#,
        br#"{"model":"vendor/model","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"fixture","refusal":"no"}}]}"#,
        br#"{"model":"vendor/model","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"fixture"}}]} trailing"#,
    ];
    let excludes = |text: &str| !text.contains("SYNTHETIC_ONLY_fixture_token");
    let fixture = Fixture::start(Mode::Ok, false).await;
    let bytes = exchange(fixture.pinned(true, None, Duration::from_secs(4)))
        .await
        .unwrap();
    assert_eq!(
        parse_text_response(&bytes, "vendor/model", excludes).unwrap(),
        "fixture"
    );
    fixture.assert_counts(1, 1);
    for payload in BAD {
        let fixture = Fixture::start(Mode::TextPayload(payload), false).await;
        let bytes = exchange(fixture.pinned(true, None, Duration::from_secs(4)))
            .await
            .unwrap();
        assert_eq!(
            parse_text_response(&bytes, "vendor/model", excludes),
            Err(PinError::Unavailable)
        );
        fixture.assert_counts(1, 1);
    }
}

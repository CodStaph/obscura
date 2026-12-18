//! Real WebSocket transport for page JS (`new WebSocket()` with actual I/O).
//!
//! tungstenite owns the RFC 6455 state machine: handshake, framing, client
//! masking, fragmentation reassembly, control frames and close codes. This
//! module adds what the engine needs around it:
//!
//! - a tokio-rustls TLS layer for `wss://` sharing the HTTP client's trust
//!   model (same vendored rustls provider, same `SSL_CERT_FILE`/`SSL_CERT_DIR`
//!   roots plus webpki defaults),
//! - the SSRF gate on the resolved address, same rules as fetch,
//! - bounded queues so a page that never reads cannot grow the heap without
//!   bound, and `send()` from JS gets backpressure instead of an unbounded
//!   buffer,
//! - a pump task that decouples socket I/O from the JS side.
//!
//! The JS-facing shim and ops live in `obscura-js`; this module is transport
//! only and has no V8 dependency.

use std::fmt::Debug;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http::header::HeaderValue;
use http::Request as HttpRequest;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message};
use tokio_tungstenite::tungstenite::Utf8Bytes;
use tokio_tungstenite::{client_async_with_config, WebSocketStream};
use url::Url;

use crate::client::configured_root_paths;
use obscura_ssrf::{env_allows_private_network, is_forbidden_ip};

/// TCP + TLS + WS handshake budget. A nonresponsive host must not hold a JS
/// op open forever; Chrome gives a page roughly this much before failing.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Client-side WebSocket failure. `SsrfBlocked` is the SSRF gate;
/// everything else is a transport or URL problem.
#[derive(Debug, thiserror::Error)]
pub enum WsError {
    #[error("WebSocket error: {0}")]
    Transport(String),
    #[error("WebSocket protocol error: {0}")]
    Protocol(String),
    #[error("WebSocket blocked: {0}")]
    SsrfBlocked(String),
    #[error("WebSocket handshake error: {0}")]
    Handshake(String),
}

/// One inbound WebSocket event, as the ops/JS layer consumes it.
#[derive(Debug, Clone, PartialEq)]
pub enum WsFrame {
    Text(String),
    Binary(Vec<u8>),
    Close {
        code: u16,
        reason: String,
    },
    /// Transport failure (protocol error, abrupt drop, oversized frame).
    /// The JS layer maps this to an `error` event followed by
    /// `close(1006)`.
    Error(String),
}

/// Default port for `ws://` when the URL carries none.
/// Sink for a post-handshake WebSocket stream (plain or TLS). Two non-auto
/// traits cannot share one trait object, so they ride behind this wrapper.
trait WsSink: AsyncRead + AsyncWrite + Unpin + Debug {}
impl<T: AsyncRead + AsyncWrite + Unpin + Debug> WsSink for T {}

/// Outbound command from the handle side into the recv loop.
#[derive(Debug)]
pub enum Command {
    Send { binary: bool, data: Vec<u8> },
    Close { code: u16, reason: String },
    Abort,
}

/// A live connection. Ops drive the I/O directly: `send`/`close` queue a
/// command (they never touch the stream, so a parked recv cannot block
/// them — the socket is full-duplex), and `recv` owns the stream for its
/// whole wait, flushing the command queue before and after every read.
/// deno_core's event loop drives the recv op; no spawned pump task is
/// involved (those are not driven, so socket wakeups never reached them).
#[derive(Debug)]
pub struct WsConnection {
    commands: tokio::sync::mpsc::Sender<Command>,
    commands_rx: tokio::sync::Mutex<Option<tokio::sync::mpsc::Receiver<Command>>>,
    ws: tokio::sync::Mutex<Option<WebSocketStream<Box<dyn WsSink>>>>,
}

impl WsConnection {
    /// Queue a data frame for sending.
    pub async fn send(&self, binary: bool, data: Vec<u8>) -> Result<(), WsError> {
        self.commands
            .send(Command::Send { binary, data })
            .await
            .map_err(|_| WsError::Transport("WebSocket connection is closed".into()))
    }

    /// Wait for the next inbound frame. Queued commands are raced against
    /// the read, so a send issued while this op parks still reaches the
    /// socket before the peer's reply is awaited.
    pub async fn recv(&self) -> Option<WsFrame> {
        let mut ws = {
            let mut slot = self.ws.lock().await;
            match slot.take() {
                Some(ws) => ws,
                None => return None,
            }
        };
        let mut rx = {
            let mut slot = self.commands_rx.lock().await;
            match slot.take() {
                Some(rx) => rx,
                None => {
                    self.put_back(ws).await;
                    return None;
                }
            }
        };
        let frame = loop {
            while let Ok(command) = rx.try_recv() {
                if let Err(err) = self.send_command(&mut ws, command).await {
                    self.put_back(ws).await;
                    *self.commands_rx.lock().await = Some(rx);
                    return Some(WsFrame::Error(err.to_string()));
                }
            }
            tokio::select! {
                incoming = ws.next() => {
                    match incoming {
                        Some(Ok(Message::Text(text))) => break WsFrame::Text(text.to_string()),
                        Some(Ok(Message::Binary(data))) => break WsFrame::Binary(data.to_vec()),
                        Some(Ok(Message::Close(frame))) => {
                            // Chrome reports a missing code as 1005.
                            let (code, reason) = match frame {
                                Some(frame) => (u16::from(frame.code), frame.reason.to_string()),
                                None => (1005, String::new()),
                            };
                            break WsFrame::Close { code, reason };
                        }
                        Some(Ok(_)) => continue, // ping/pong answered inside tungstenite
                        Some(Err(err)) => break WsFrame::Error(err.to_string()),
                        None => break WsFrame::Error("connection closed without a close frame".into()),
                    }
                }
                command = rx.recv() => {
                    match command {
                        Some(command) => {
                            if let Err(err) = self.send_command(&mut ws, command).await {
                                break WsFrame::Error(err.to_string());
                            }
                            continue;
                        }
                        None => break WsFrame::Error("connection closed".into()),
                    }
                }
            }
        };
        self.put_back(ws).await;
        *self.commands_rx.lock().await = Some(rx);
        Some(frame)
    }

    /// Start the close handshake. With a recv in flight the queued close is
    /// flushed by its next read cycle; without one, send it directly.
    pub async fn close(&self, code: u16, reason: &str) -> Result<(), WsError> {
        // Queue the close; the recv loop (always in flight behind the shim)
        // flushes it on its next read cycle, same as a data frame.
        self.commands
            .send(Command::Close {
                code,
                reason: reason.to_string(),
            })
            .await
            .map_err(|_| WsError::Transport("WebSocket connection is closed".into()))
    }

    /// Drop the socket immediately, no close frame.
    pub async fn abort(&self) {
        if let Ok(mut slot) = self.ws.try_lock() {
            slot.take();
        }
        let _ = self.commands.send(Command::Abort).await;
    }

    /// Send one command.
    /// Send one command.
    async fn send_command(
        &self,
        ws: &mut WebSocketStream<Box<dyn WsSink>>,
        command: Command,
    ) -> Result<(), WsError> {
        match command {
            Command::Send { binary, data } => {
                let message = if binary {
                    Message::Binary(data.into())
                } else {
                    Message::Text(Utf8Bytes::from(String::from_utf8_lossy(&data).into_owned()))
                };
                ws.send(message)
                    .await
                    .map_err(|e| WsError::Transport(e.to_string()))?;
            }
            Command::Close { code, reason } => {
                ws.send(Message::Close(Some(CloseFrame {
                    code: CloseCode::from(code),
                    reason: reason.into(),
                })))
                .await
                .map_err(|e| WsError::Transport(e.to_string()))?;
            }
            Command::Abort => return Err(WsError::Transport("connection aborted".into())),
        }
        Ok(())
    }

    async fn put_back(&self, ws: WebSocketStream<Box<dyn WsSink>>) {
        if let Ok(mut slot) = self.ws.try_lock() {
            *slot = Some(ws);
        }
    }
}

/// Connect to `target` (`ws://`/`wss://` URL) and return a live connection.
///

fn host_str(host: &url::Host<&str>) -> String {
    match host {
        url::Host::Domain(domain) => (*domain).to_string(),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => ip.to_string(),
    }
}

/// The socket handed to the WS handshake: plain TCP or a TLS stream. Rust
/// trait objects allow only one non-auto trait, so the two tokio traits are
/// connection, so the dyn hop is not a hot path.

/// Resolve `host:port` and reject the connection when any resolved address
/// is loopback / RFC1918 / link-local and private networks are not allowed.
async fn resolve_and_gate(
    host: url::Host<&str>,
    port: u16,
    allow_private_network: bool,
) -> Result<SocketAddr, WsError> {
    let allow = allow_private_network || env_allows_private_network();
    let addrs: Vec<SocketAddr> = match host {
        url::Host::Ipv4(ip) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
        url::Host::Ipv6(ip) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
        url::Host::Domain(domain) => tokio::net::lookup_host((domain, port))
            .await
            .map_err(|err| WsError::Transport(format!("DNS lookup failed: {err}")))?
            .collect(),
    };
    for addr in &addrs {
        gate_ip(addr.ip(), allow)?;
    }
    addrs
        .first()
        .copied()
        .ok_or_else(|| WsError::Transport("no resolved address".into()))
}

fn gate_ip(ip: IpAddr, allow: bool) -> Result<(), WsError> {
    if !allow && is_forbidden_ip(ip) {
        return Err(WsError::SsrfBlocked(format!(
            "Access to private/internal IP address {ip} is not allowed"
        )));
    }
    Ok(())
}

/// rustls client config: the webpki bundled roots (same list reqwest's
/// rustls-tls uses, so `wss://` and fetch share one trust model) plus any
/// `SSL_CERT_FILE` / `SSL_CERT_DIR` PEMs. Built once; the env vars are read
/// at first use, which matches how the HTTP client treats them.
fn tls_client_config() -> Result<Arc<ClientConfig>, WsError> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    Ok(CONFIG
        .get_or_init(|| {
            let mut roots = RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            for path in configured_root_paths() {
                let bytes = match std::fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        tracing::warn!(%error, path = %path.display(), "failed to read CA certificate file");
                        continue;
                    }
                };
                add_pem_bundle(&mut roots, &bytes);
            }
            Arc::new(
                ClientConfig::builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            )
        })
        .clone())
}

/// Add every PEM certificate block in `bytes` to `roots`. A bundle file may
/// hold several certificates; rustls wants them individually. PEM is parsed
/// by hand (base64 between the BEGIN/END markers) so the WS layer does not
/// need another pem dependency.
fn add_pem_bundle(roots: &mut RootCertStore, bytes: &[u8]) {
    use base64::Engine as _;
    use tokio_rustls::rustls::pki_types::CertificateDer;
    let text = String::from_utf8_lossy(bytes);
    for block in text.split("-----END CERTIFICATE-----") {
        let trimmed = block.trim_start();
        if !trimmed.starts_with("-----BEGIN CERTIFICATE-----") {
            continue;
        }
        let body = trimmed
            .trim_start_matches("-----BEGIN CERTIFICATE-----")
            .trim();
        if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(body) {
            let _ = roots.add(CertificateDer::from_slice(&der));
        }
    }
}

/// The socket pump. Owns the tungstenite stream, forwards inbound frames to
/// the JS side, and executes outbound commands. Runs until the socket
/// closes, the peer closes, or the handle side aborts.
///
/// Commands are drained before each `select!` instead of inside a select
/// branch: two branches both borrowing the stream would not compile, and
/// draining first keeps `send()` latency at one loop iteration while reads
/// stay concurrent.
/// Connect to `target` (`ws://`/`wss://` URL) and return a live connection.
///
/// `allow_private_network` follows the same BrowserContext policy injection
/// point as fetch; the environment variable opt-in also applies.
pub async fn connect(
    target: &str,
    protocols: &[&str],
    allow_private_network: bool,
) -> Result<WsConnection, WsError> {
    let url = Url::parse(target).map_err(|err| WsError::Handshake(format!("{target}: {err}")))?;
    let scheme = url.scheme();
    if scheme != "ws" && scheme != "wss" {
        return Err(WsError::Handshake(format!(
            "scheme '{scheme}' is not ws or wss"
        )));
    }
    let host = url
        .host()
        .ok_or_else(|| WsError::Handshake("URL has no host".into()))?;
    let port = url
        .port_or_known_default()
        .unwrap_or(if scheme == "wss" { 443 } else { 80 });
    let domain = host_str(&host);

    // Resolve once, gate every address, then connect to the checked address.
    let sock_addr = resolve_and_gate(host, port, allow_private_network).await?;
    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(sock_addr))
        .await
        .map_err(|_| WsError::Handshake("WebSocket handshake timed out".into()))?
        .map_err(|err| WsError::Transport(format!("TCP connect failed: {err}")))?;
    let _ = tcp.set_nodelay(true);

    let stream: Box<dyn WsSink> = if scheme == "wss" {
        let connector = TlsConnector::from(tls_client_config()?);
        let server_name = tokio_rustls::rustls::pki_types::ServerName::try_from(domain.clone())
            .map_err(|err| WsError::Transport(format!("invalid TLS server name: {err}")))?;
        let tls = tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(server_name, tcp))
            .await
            .map_err(|_| WsError::Handshake("WebSocket TLS handshake timed out".into()))?
            .map_err(|err| WsError::Transport(format!("TLS handshake failed: {err}")))?;
        Box::new(tls)
    } else {
        Box::new(tcp)
    };

    // tungstenite 0.26 expects the CALLER to supply the handshake headers;
    // it only derives the accept key from the provided Sec-WebSocket-Key.
    let mut request = HttpRequest::builder()
        .uri(url.as_str())
        .body(())
        .map_err(|err| WsError::Transport(format!("bad handshake request: {err}")))?;
    let key = generate_key();
    let host_header = HeaderValue::from_str(&format!("{domain}:{port}"))
        .map_err(|err| WsError::Transport(format!("bad host header: {err}")))?;
    let key_header = HeaderValue::from_str(&key)
        .map_err(|err| WsError::Transport(format!("bad key header: {err}")))?;
    request.headers_mut().insert("Host", host_header);
    request
        .headers_mut()
        .insert("Connection", HeaderValue::from_static("Upgrade"));
    request
        .headers_mut()
        .insert("Upgrade", HeaderValue::from_static("websocket"));
    request
        .headers_mut()
        .insert("Sec-WebSocket-Version", HeaderValue::from_static("13"));
    request
        .headers_mut()
        .insert("Sec-WebSocket-Key", key_header);
    if !protocols.is_empty() {
        let protocol = HeaderValue::from_str(&protocols.join(", "))
            .map_err(|err| WsError::Transport(format!("bad subprotocol header: {err}")))?;
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", protocol);
    }

    // Max sizes stay at tungstenite defaults (64 MiB message / 16 MiB
    // frame); the write buffer stays default too.
    let (commands_tx, commands_rx) = tokio::sync::mpsc::channel::<Command>(64);
    let (ws, _response) = tokio::time::timeout(
        CONNECT_TIMEOUT,
        client_async_with_config(request, stream, None),
    )
    .await
    .map_err(|_| WsError::Handshake("WebSocket handshake timed out".into()))?
    .map_err(|err| WsError::Transport(err.to_string()))?;

    Ok(WsConnection {
        commands: commands_tx,
        commands_rx: tokio::sync::Mutex::new(Some(commands_rx)),
        ws: tokio::sync::Mutex::new(Some(ws)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// One-shot echo server (tungstenite): answers every data frame with the
    /// same frame, then exits. When `flush_close` is true, flushes tungstenite's
    /// auto-reply close frame so the client sees a close handshake; when
    /// false, drops the stream without a reply (abrupt EOF).
    async fn echo_server(listener: TcpListener, flush_close: bool) {
        let (stream, _addr) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        loop {
            let msg = ws.next().await;
            match msg {
                Some(Ok(Message::Text(text))) => {
                    ws.send(Message::Text(text)).await.unwrap();
                }
                Some(Ok(Message::Binary(data))) => {
                    ws.send(Message::Binary(data)).await.unwrap();
                }
                Some(Ok(Message::Close(_))) => {
                    if flush_close {
                        // tungstenite 0.26 queues the auto-reply; flush it
                        // before dropping so the client sees a close handshake.
                        let _ = ws.flush().await;
                    }
                    break;
                }
                _ => break,
            }
        }
    }

    /// Bind a one-shot echo server and return its address.
    async fn spawn_echo(flush_close: bool) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(echo_server(listener, flush_close));
        addr
    }

    fn ws_url(addr: SocketAddr) -> String {
        format!("ws://{addr}/")
    }

    #[tokio::test]
    async fn text_and_binary_round_trip() {
        let addr = spawn_echo(true).await;
        let conn = connect(&ws_url(addr), &[], true).await.unwrap();
        conn.send(false, b"hello".to_vec()).await.unwrap();
        let frame = conn.recv().await.unwrap();
        assert_eq!(frame, WsFrame::Text("hello".into()));

        conn.send(true, vec![0, 255, 128]).await.unwrap();
        let frame = conn.recv().await.unwrap();
        assert_eq!(frame, WsFrame::Binary(vec![0, 255, 128]));

        conn.close(1000, "bye").await.unwrap();
        let frame = conn.recv().await.unwrap();
        assert!(matches!(frame, WsFrame::Close { code: 1000, reason } if reason == "bye"));
    }

    #[tokio::test]
    async fn peer_drop_without_close_reply_is_an_error() {
        // The server answers the close frame by exiting without a reply:
        // EOF without a close frame maps to error + close(1006) in Chrome.
        let addr = spawn_echo(false).await;
        let conn = connect(&ws_url(addr), &[], true).await.unwrap();
        conn.close(1000, "bye").await.unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(2), conn.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(frame, WsFrame::Error(_)));
    }

    #[tokio::test]
    async fn aborted_connection_terminates_without_a_close_frame() {
        let addr = spawn_echo(true).await;
        let conn = connect(&ws_url(addr), &[], true).await.unwrap();
        conn.abort().await;
        // After an abort the stream is gone; recv resolves None.
        let none = tokio::time::timeout(Duration::from_secs(2), conn.recv())
            .await
            .unwrap()
            .is_none();
        assert!(none);
    }

    #[tokio::test]
    async fn private_addresses_are_blocked_by_default() {
        let err = connect("ws://127.0.0.1:1/", &[], false).await.unwrap_err();
        assert!(matches!(err, WsError::SsrfBlocked(_)));
    }

    #[tokio::test]
    async fn private_addresses_pass_with_the_opt_in() {
        // Port 1 is closed, so the connect fails at the socket layer — the
        // point is that it got past the SSRF gate.
        let err = connect("ws://127.0.0.1:1/", &[], true).await.unwrap_err();
        assert!(!matches!(err, WsError::SsrfBlocked(_)));
    }

    #[tokio::test]
    async fn non_ws_schemes_are_rejected() {
        let err = connect("http://127.0.0.1/", &[], true).await.unwrap_err();
        assert!(matches!(err, WsError::Handshake(_)));
    }
}

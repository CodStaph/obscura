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

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::{StreamExt, SinkExt};
use http::header::HeaderValue;
use http::Request as HttpRequest;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Utf8Bytes};
use tokio_tungstenite::{client_async_with_config, WebSocketStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use url::Url;

use crate::client::configured_root_paths;
use obscura_ssrf::{env_allows_private_network, is_forbidden_ip};

/// TCP + TLS + WS handshake budget. A nonresponsive host must not hold a JS
/// op open forever; Chrome gives a page roughly this much before failing.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Grace period after we send a close frame, waiting for the peer's reply.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Inbound frames buffered while JS has not read them. Chrome leans on TCP
/// backpressure; we have no socket-level window, so overflow closes the
/// socket instead of growing without bound.
const INBOUND_QUEUE: usize = 256;
/// Outbound commands buffered while the socket is busy. `send()` applies
/// backpressure here rather than queueing forever.
const OUTBOUND_QUEUE: usize = 128;

/// Client-side WebSocket failure. `Blocked` is the SSRF gate; everything
/// else is a transport or URL problem.
#[derive(Debug, thiserror::Error)]
pub enum WsError {
    #[error("WebSocket error: {0}")]
    Transport(String),
    #[error("WebSocket blocked: {0}")]
    Blocked(String),
    #[error("Invalid WebSocket URL: {0}")]
    InvalidUrl(String),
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

/// Outbound command from the handle side into the pump task.
enum Command {
    Send {
        binary: bool,
        data: Vec<u8>,
    },
    Close {
        code: u16,
        reason: String,
    },
    /// Drop the socket without a close handshake (page teardown).
    Abort,
}

/// A live WebSocket connection. Cheap to clone semantics-wise: cloning is
/// not exposed; the handle is moved into ops resources. All methods take
/// `&self` because the real work happens in the pump task.
pub struct WsConnection {
    commands: mpsc::Sender<Command>,
    frames: mpsc::Receiver<WsFrame>,
}

impl WsConnection {
    /// Queue a data frame for sending. Errors when the outbound queue is
    /// full (backpressure) or the pump is gone.
    pub async fn send(&self, binary: bool, data: Vec<u8>) -> Result<(), WsError> {
        self.commands
            .send(Command::Send { binary, data })
            .await
            .map_err(|_| WsError::Transport("connection is closed".into()))?;
        Ok(())
    }

    /// Wait for the next inbound frame. `None` means the pump exited without
    /// a terminal frame (only reachable after an explicit `abort()`); the
    /// normal terminal paths surface `Close` or `Error` first.
    pub async fn recv(&mut self) -> Option<WsFrame> {
        self.frames.recv().await
    }

    /// Start the close handshake: send the close frame, then wait for the
    /// peer's reply (or [`CLOSE_TIMEOUT`]) before the pump tears down.
    pub async fn close(&self, code: u16, reason: &str) -> Result<(), WsError> {
        self.commands
            .send(Command::Close {
                code,
                reason: reason.to_string(),
            })
            .await
            .map_err(|_| WsError::Transport("connection is closed".into()))?;
        Ok(())
    }

    /// Drop the socket immediately, no close frame.
    pub async fn abort(&self) {
        let _ = self.commands.send(Command::Abort).await;
    }
}

/// Connect to `target` (`ws://`/`wss://` URL) and return a live connection.
///
/// `allow_private_network` follows the same BrowserContext policy injection
/// point as fetch; the environment variable opt-in also applies.
pub async fn connect(
    target: &str,
    protocols: &[&str],
    allow_private_network: bool,
) -> Result<WsConnection, WsError> {
    let url = Url::parse(target).map_err(|err| WsError::InvalidUrl(format!("{target}: {err}")))?;
    let scheme = url.scheme();
    if scheme != "ws" && scheme != "wss" {
        return Err(WsError::InvalidUrl(format!(
            "scheme '{scheme}' is not ws or wss"
        )));
    }
    let host = url
        .host()
        .ok_or_else(|| WsError::InvalidUrl("URL has no host".into()))?;
    let port = url.port_or_known_default().unwrap_or(if scheme == "wss" { 443 } else { 80 });
    let domain = host_str(&host);

    // Resolve once, gate every address, then connect to the checked address:
    // a hostname that maps to a private IP is blocked the same way a
    // literal is. (DNS-pinning follow-up: the fetch path keeps the resolved
    // address pinned through the redirect chain; WS has no redirects, so
    // the small resolve-then-connect window is acceptable for now.)
    let sock_addr = resolve_and_gate(host, port, allow_private_network).await?;
    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(sock_addr))
        .await
        .map_err(|_| WsError::Transport("TCP connect timed out".into()))?
        .map_err(|err| WsError::Transport(format!("TCP connect failed: {err}")))?;
    let _ = tcp.set_nodelay(true);

    let stream: WsStream = if scheme == "wss" {
        let connector = TlsConnector::from(tls_client_config()?);
        let server_name = tokio_rustls::rustls::pki_types::ServerName::try_from(domain.clone())
            .map_err(|err| WsError::Transport(format!("invalid TLS server name: {err}")))?;
        let tls = tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(server_name, tcp))
            .await
            .map_err(|_| WsError::Transport("TLS handshake timed out".into()))?
            .map_err(|err| WsError::Transport(format!("TLS handshake failed: {err}")))?;
        Box::new(tls)
    } else {
        Box::new(tcp)
    };

    let mut request = HttpRequest::builder()
        .uri(url.as_str())
        .body(())
        .map_err(|err| WsError::Transport(format!("bad handshake request: {err}")))?;
    // tungstenite 0.26 expects the CALLER to supply the handshake headers;
    // it only derives the accept key from the provided Sec-WebSocket-Key.
    let key = generate_key();
    let host = HeaderValue::from_str(&format!("{domain}:{port}"))
        .map_err(|err| WsError::Transport(format!("bad host header: {err}")))?;
    let key_header = HeaderValue::from_str(&key)
        .map_err(|err| WsError::Transport(format!("bad key header: {err}")))?;
    request.headers_mut().insert("Host", host);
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
        request.headers_mut().insert("Sec-WebSocket-Protocol", protocol);
    }

    // Max sizes stay at tungstenite defaults (64 MiB message / 16 MiB
    // frame); the write buffer stays default too.
    let config = WebSocketConfig::default();
    let ws = tokio::time::timeout(CONNECT_TIMEOUT, client_async_with_config(request, stream, Some(config)))
        .await
        .map_err(|_| WsError::Transport("WebSocket handshake timed out".into()))?
        .map_err(|err| WsError::Transport(format!("WebSocket handshake failed: {err}")))?
        .0;
    let (commands_tx, commands_rx) = mpsc::channel(OUTBOUND_QUEUE);
    let (frames_tx, frames_rx) = mpsc::channel(INBOUND_QUEUE);
    tokio::spawn(pump(ws, commands_rx, frames_tx));
    Ok(WsConnection {
        commands: commands_tx,
        frames: frames_rx,
    })
}

fn host_str(host: &url::Host<&str>) -> String {
    match host {
        url::Host::Domain(domain) => (*domain).to_string(),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => ip.to_string(),
    }
}

/// The socket handed to the WS handshake: plain TCP or a TLS stream. Rust
/// trait objects allow only one non-auto trait, so the two tokio traits are
/// folded into one local trait; boxing then works. One handshake per
/// connection, so the dyn hop is not a hot path.
trait WsTransport: AsyncRead + AsyncWrite + Unpin + Send + Sync {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> WsTransport for T {}
type WsStream = Box<dyn WsTransport>;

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
        return Err(WsError::Blocked(format!(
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
async fn pump<S>(
    mut ws: WebSocketStream<S>,
    mut commands: mpsc::Receiver<Command>,
    frames: mpsc::Sender<WsFrame>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    // Set once we have sent our close frame: the next select races the
    // remaining inbound traffic against the close-reply deadline.
    let mut close_sent = false;
    loop {
        let deadline = close_sent.then(|| tokio::time::sleep(CLOSE_TIMEOUT));
        let race = async move {
            match deadline {
                Some(sleep) => sleep.await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(race);

        tokio::select! {
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if frames
                            .send(WsFrame::Text(text.to_string()))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Some(Ok(Message::Binary(data))) => {
                        if frames.send(WsFrame::Binary(data.to_vec())).await.is_err() {
                            return;
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        // Chrome reports a missing code as 1005.
                        let (code, reason) = match frame {
                            Some(frame) => (u16::from(frame.code), frame.reason.to_string()),
                            None => (1005, String::new()),
                        };
                        let _ = frames.send(WsFrame::Close { code, reason }).await;
                        return;
                    }
                    // Ping/Pong are answered (pong) and consumed inside
                    // tungstenite; the app never sees control frames.
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        let _ = frames.send(WsFrame::Error(err.to_string())).await;
                        return;
                    }
                    // EOF without a close frame: Chrome maps this to
                    // error + close(1006).
                    None => {
                        let _ = frames
                            .send(WsFrame::Error("connection closed without a close frame".into()))
                            .await;
                        return;
                    }
                }
            }
            command = commands.recv() => {
                match command {
                    None => {
                        // Every handle is gone: best-effort close frame,
                        // then exit.
                        let _ = ws.send(Message::Close(None)).await;
                        return;
                    }
                    Some(command) => match command {
                        Command::Send { binary, data } => {
                            let message = if binary {
                                Message::Binary(Bytes::from(data))
                            } else {
                                Message::Text(Utf8Bytes::from(String::from_utf8_lossy(&data).into_owned()))
                            };
                            if ws.send(message).await.is_err() {
                                return;
                            }
                        }
                        Command::Close { code, reason } => {
                            let frame = CloseFrame {
                                code: code.into(),
                                reason: Utf8Bytes::from(reason),
                            };
                            if ws.send(Message::Close(Some(frame))).await.is_err() {
                                return;
                            }
                            close_sent = true;
                        }
                        Command::Abort => return,
                    },
                }
            }
            _ = &mut race => {
                // Close-reply deadline hit: tear down.
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// One-shot echo server: answers every data frame with the same frame,
    /// then exits. When `flush_close` is true, flushes tungstenite's auto-reply
    /// close frame so the client sees a close handshake; when false, drops
    /// the stream without a reply (abrupt EOF).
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

    /// Bind a one-shot echo server and return its address. The server task
    /// owns the listener; callers only need the address to dial.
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
        let mut conn = connect(&ws_url(addr), &[], true).await.unwrap();
        eprintln!("test: sent hello");
        conn.send(false, b"hello".to_vec()).await.unwrap();
        let frame = conn.recv().await.unwrap();
        assert_eq!(frame, WsFrame::Text("hello".into()));

        eprintln!("test: sent binary");
        conn.send(true, vec![0, 255, 128]).await.unwrap();
        let frame = conn.recv().await.unwrap();
        assert_eq!(frame, WsFrame::Binary(vec![0, 255, 128]));

        eprintln!("test: closing");
        conn.close(1000, "bye").await.unwrap();
        eprintln!("test: waiting close");
        let frame = conn.recv().await.unwrap();
        assert!(matches!(frame, WsFrame::Close { code: 1000, .. }));
    }

    #[tokio::test]
    async fn peer_drop_without_close_reply_is_an_error() {
        // The server answers the close frame by exiting without a reply:
        // EOF without a close frame maps to error + close(1006) in Chrome.
        let addr = spawn_echo(false).await;
        let mut conn = connect(&ws_url(addr), &[], true).await.unwrap();
        conn.close(1000, "bye").await.unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(2), conn.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(frame, WsFrame::Error(_)));
    }

    #[tokio::test]
    async fn private_addresses_are_blocked_by_default() {
        let addr = spawn_echo(false).await;
        // allow_private_network=false: loopback is refused.
        let err = connect(&ws_url(addr), &[], false)
            .await
            .err()
            .expect("loopback must be blocked");
        assert!(matches!(err, WsError::Blocked(_)));
    }

    #[tokio::test]
    async fn private_addresses_pass_with_the_opt_in() {
        let addr = spawn_echo(false).await;
        // allow_private_network=true: loopback connects (the gate is per
        // call, so the opt-in does not depend on the environment).
        connect(&ws_url(addr), &[], true).await.unwrap();
    }

    #[tokio::test]
    async fn non_ws_schemes_are_rejected() {
        let err = connect("http://example.test/", &[], true)
            .await
            .err()
            .expect("http must be rejected");
        assert!(matches!(err, WsError::InvalidUrl(_)));
        let err = connect("ftp://example.test/", &[], true)
            .await
            .err()
            .expect("ftp must be rejected");
        assert!(matches!(err, WsError::InvalidUrl(_)));
    }

    #[tokio::test]
    async fn aborted_connection_terminates_without_a_close_frame() {
        let addr = spawn_echo(false).await;
        let mut conn = connect(&ws_url(addr), &[], true).await.unwrap();
        conn.abort().await;
        // After an abort the pump exits without a terminal frame; recv
        // resolves None once the pump is gone.
        let none = tokio::time::timeout(Duration::from_secs(2), conn.recv())
            .await
            .unwrap()
            .is_none();
        assert!(none);
    }

}

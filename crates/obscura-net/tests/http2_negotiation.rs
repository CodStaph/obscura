//! HTTP/2 negotiation through the real client stack (reqwest with the
//! `http2` feature enabled in the workspace): a TLS server that offers
//! "h2" via ALPN must be spoken to with HTTP/2, and a server that offers
//! only "http/1.1" must keep working unchanged.

use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::{TlsAcceptor, TlsStream};

/// A self-signed cert for `127.0.0.1`: the client runs with
/// `danger_accept_invalid_certs`, so the trust model is not what is under
/// test; ALPN is.
fn leaf_parts() -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
    let key = rcgen::KeyPair::generate().unwrap();
    let params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
    let cert = params.self_signed(&key).unwrap();
    (
        vec![CertificateDer::from(cert.der().to_vec())],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
    )
}

/// Serve TLS on a random loopback port. `handle` runs once per accepted
/// connection; the negotiated ALPN is reported through `protocol_tx` so the
/// test can assert which protocol the client picked.
async fn spawn_tls_server(
    alpn: &[&[u8]],
    handle: Arc<dyn Fn(TlsStream<TcpStream>) + Send + Sync>,
) -> (u16, tokio::sync::oneshot::Receiver<Option<Vec<u8>>>) {
    let (certs, key) = leaf_parts();
    let mut config = tokio_rustls::rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (protocol_tx, protocol_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let Ok((conn, _addr)) = listener.accept().await else {
            return;
        };
        let Ok(server) = acceptor.accept(conn).await else {
            return;
        };
        let protocol = server.get_ref().1.alpn_protocol().map(|p| p.to_vec());
        let _ = protocol_tx.send(protocol);
        handle(TlsStream::Server(server));
    });
    (port, protocol_rx)
}

/// Minimal HTTP/2 server: one GET, answered with `body`.
async fn serve_h2(mut server: TlsStream<TcpStream>) {
    let mut conn = h2::server::handshake(&mut server).await.unwrap();
    while let Some(Ok((_, mut tx))) = conn.accept().await {
        let response = http::Response::builder()
            .status(200)
            .header("content-type", "text/plain")
            .body(())
            .unwrap();
        let mut resp = tx.send_response(response, false).unwrap();
        resp.send_data("hello over h2".into(), true).unwrap();
    }
}

/// Minimal HTTP/1.1 server: one GET, answered with `body`.
async fn serve_h1(mut server: TlsStream<TcpStream>) {
    // One bounded read: the client waits for the response, so waiting for
    // EOF would deadlock the pair.
    let mut buf = [0u8; 8192];
    let _ = server.read(&mut buf).await;
    let response = "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 19\r\n\r\nhello over http/1.1";
    server.write_all(response.as_bytes()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn client_negotiates_http2_when_the_server_offers_it() {
    let (port, protocol_rx) = spawn_tls_server(
        &[b"h2"],
        Arc::new(|server| {
            tokio::spawn(serve_h2(server));
        }),
    )
    .await;

    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let resp = client
        .get(format!("https://127.0.0.1:{port}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), "hello over h2");

    let protocol = tokio::time::timeout(std::time::Duration::from_secs(5), protocol_rx)
        .await
        .expect("server reported its negotiated protocol")
        .expect("server completed the handshake");
    assert_eq!(protocol.as_deref(), Some(&b"h2"[..]));
}

#[tokio::test(flavor = "current_thread")]
async fn client_falls_back_to_http1_when_the_server_does_not_offer_h2() {
    let (port, _protocol_rx) = spawn_tls_server(
        &[b"http/1.1"],
        Arc::new(|server| {
            tokio::spawn(serve_h1(server));
        }),
    )
    .await;

    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let resp = client
        .get(format!("https://127.0.0.1:{port}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), "hello over http/1.1");
}

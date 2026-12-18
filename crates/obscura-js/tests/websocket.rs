//! End-to-end WebSocket test for page JS: a raw RFC 6455 echo server on
//! loopback, driven through the real ops (`op_ws_connect`/`op_ws_send`/
//! `op_ws_recv`) behind `new WebSocket()`.

#![cfg(feature = "websocket")]

use obscura_js::runtime::ObscuraJsRuntime;
use obscura_net::{CookieJar, ObscuraHttpClient};
use serde_json::json;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Hand-rolled RFC 6455 echo server: answers every text/binary frame with
/// the same frame, then completes the close handshake. No tungstenite in
/// this test binary; the framing is small enough to write directly.
async fn echo_server(listener: TcpListener) {
    let (mut stream, _addr) = listener.accept().await.unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 8192 {
            break;
        }
    }
    let request = String::from_utf8_lossy(&buf);
    let key = request
        .split("\r\n")
        .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "))
        .map(|k| k.trim().as_bytes().to_vec())
        .expect("handshake carries a key");
    let mut hash = [0u8; 20];
    sha1(&key, GUID, &mut hash);
    let accept = base64_standard(&hash);
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(response.as_bytes()).await.unwrap();

    let mut header = [0u8; 2];
    loop {
        stream.read_exact(&mut header).await.unwrap();
        let opcode = header[0] & 0x0f;
        let masked = header[1] & 0x80 != 0;
        let len = (header[1] & 0x7f) as usize;
        let mut length = len;
        if len == 126 {
            let mut ext = [0u8; 2];
            stream.read_exact(&mut ext).await.unwrap();
            length = u16::from_be_bytes(ext) as usize;
        } else if len == 127 {
            let mut ext = [0u8; 8];
            stream.read_exact(&mut ext).await.unwrap();
            length = u64::from_be_bytes(ext) as usize;
        }
        let mut mask = [0u8; 4];
        if masked {
            stream.read_exact(&mut mask).await.unwrap();
        }
        let mut payload = vec![0u8; length];
        stream.read_exact(&mut payload).await.unwrap();
        if masked {
            apply_mask(&mut payload, &mask);
        }
        eprintln!(
            "server: frame opcode={opcode} len={length} header=[{},{}] payload={:?}",
            header[0], header[1], &payload
        );
        if opcode == 8 {
            // Close: reply with an empty close frame and finish.
            stream.write_all(&[0x88, 0x00]).await.unwrap();
            eprintln!("server: close reply sent");
            return;
        }
        if opcode == 9 {
            stream.write_all(&[0x8a, 0x00]).await.unwrap();
            continue;
        }
        if opcode != 1 && opcode != 2 {
            continue;
        }
        let len_byte = if payload.len() < 126 {
            payload.len() as u8
        } else {
            126
        };
        let mut reply = vec![0x80 | opcode, len_byte];
        if payload.len() >= 126 {
            reply.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        reply.extend_from_slice(&payload);
        stream.write_all(&reply).await.unwrap();
        eprintln!("server: replied opcode={opcode}");
    }
}

/// XOR the payload with the 4-byte mask (mask index advances per byte).
fn apply_mask(payload: &mut [u8], mask: &[u8]) {
    for (i, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[i % 4];
    }
}

/// Minimal SHA-1 (RFC 3174) over `key` + GUID, the WebSocket accept hash.
fn sha1(key: &[u8], guid: &[u8], out: &mut [u8; 20]) {
    let mut message = key.to_vec();
    message.extend_from_slice(guid);
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (message.len() as u64) * 8;
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for block in message.chunks(64) {
        let mut w = [0u32; 80];
        for (i, chunk) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out_bytes = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out_bytes[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    *out = out_bytes;
}

/// Base64 (standard alphabet).
fn base64_standard(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

async fn run_echo() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(echo_server(listener));
    format!("ws://{addr}/")
}

#[tokio::test(flavor = "current_thread")]
async fn page_javascript_round_trips_text_and_binary_frames() {
    let url = run_echo().await;

    // Loopback is SSRF-gated; the runtime's client opts in per the browser
    // context policy.
    let mut runtime = ObscuraJsRuntime::with_base_url("http://127.0.0.1/");
    runtime.set_http_client(Arc::new(ObscuraHttpClient::with_full_options(
        Arc::new(CookieJar::new()),
        None,
        true,
    )));

    // Steps are parked on a global so a timeout can still be diagnosed.
    let script = format!(
        r#"(async () => {{
        try {{
          const ws = new WebSocket({url:?});
          const seen = [];
          ws.binaryType = 'arraybuffer';
          ws.onmessage = (e) => seen.push(e.data);
          const steps = [];
          const opened = new Promise((resolve, reject) => {{
            ws.onopen = () => {{ steps.push('opened'); resolve(true); }};
            ws.onerror = () => {{ reject(new Error('error event')); }};
            setTimeout(() => reject(new Error('open timeout')), 3000);
          }});
          await opened;
          ws.send('ping');
          ws.send(new Uint8Array([1, 2, 3]));
          for (let i = 0; i < 200 && seen.length < 2; i++) {{
            await new Promise(r => setTimeout(r, 10));
          }}
          ws.close();
          const closed = new Promise((resolve, reject) => {{
            ws.onclose = (e) => {{ resolve([e.code, e.wasClean]); }};
            setTimeout(() => reject(new Error('close timeout')), 3000);
          }});
          const closeInfo = await closed;
          steps.push('closed');
          return {{
            steps,
            protocol: ws.protocol,
            text: seen[0],
            binary: Array.from(new Uint8Array(seen[1])),
            closeCode: closeInfo[0],
            wasClean: closeInfo[1],
          }};
        }} catch (e) {{
          return {{ error: String(e) }};
        }}
      }})()"#
    );

    let value = runtime
        .evaluate_for_cdp(&script, true, true)
        .await
        .unwrap()
        .value
        .unwrap();

    if value
        != json!({
            "steps": ["opened", "closed"],
            "protocol": "",
            "text": "ping",
            "binary": [1, 2, 3],
            // The raw echo server answers the close with an empty close frame;
            // Chrome reports a close reply without a code as 1005.
            "closeCode": 1005,
            "wasClean": true,
        })
    {
        panic!("unexpected websocket result: {value}");
    }
}

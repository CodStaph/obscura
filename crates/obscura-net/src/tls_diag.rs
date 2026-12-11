//! Diagnosis for TLS certificate verification failures.
//!
//! A trust failure reaches the caller as one collapsed line
//! (`invalid peer certificate: UnknownIssuer`). The datum that actually
//! explains it — which issuer matched nothing in the trust store, and whether
//! an anchor with the same displayed name exists under a different DER
//! encoding — is not in the error, because the verifier only reports a code.
//!
//! `rustls-webpki` builds a path solely from the certificates the server sent
//! plus the trust anchors: it never chases `authorityInfoAccess`
//! (`vendor/rustls-webpki/src/verify_cert.rs`, `build_chain_inner`), and it
//! compares issuer/subject names byte-for-byte
//! (`vendor/rustls-webpki/src/lib.rs`, `public_values_eq`). A cross-signed
//! chain whose parent root is absent from the store therefore fails with
//! `UnknownIssuer` even though Chrome accepts it, and the error says nothing
//! about which root is missing.
//!
//! So on a certificate failure we open one extra handshake against the same
//! endpoint with a verifier that accepts any chain, read the presented chain,
//! and replay the name matching against the anchor set (bundled webpki roots
//! plus `SSL_CERT_FILE` / `SSL_CERT_DIR`). The result is emitted as `warn!`
//! lines that name the missing issuer.
//!
//! Cost control: only certificate failures trigger this, each endpoint is
//! diagnosed at most once per process, the probe is skipped when a proxy is
//! configured (a direct connection would not reach the same server), and it
//! reuses the SSRF deny-set of the real transport.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::Engine;
use tokio::net::TcpStream;
use tokio_rustls::rustls;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::CryptoProvider;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{DigitallySignedStruct, Error as RustlsError, SignatureScheme};
use tokio_rustls::TlsConnector;
use url::Url;

use crate::client::configured_root_paths;
use obscura_ssrf::{env_allows_private_network, is_forbidden_ip};

/// Upper bound for the whole probe: resolve, connect, and one handshake.
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
/// Endpoints remembered for the once-per-process diagnosis, so a scraping loop
/// hitting the same broken host does not open a probe connection every time.
const MAX_DIAGNOSED_ENDPOINTS: usize = 64;

/// Names rustls uses for a rejected peer certificate (`rustls::CertificateError`).
const CERTIFICATE_ERROR_KINDS: &[&str] = &[
    "UnknownIssuer",
    "BadEncoding",
    "ExpiredContext",
    "Expired",
    "NotValidYetContext",
    "NotValidYet",
    "Revoked",
    "UnhandledCriticalExtension",
    "BadSignature",
    "NotValidForNameContext",
    "NotValidForName",
    "InvalidPurposeContext",
    "InvalidPurpose",
    "ApplicationVerificationFailure",
    "Other",
];

/// `Some(kind)` when `error` is a rejected peer certificate rather than a
/// timeout, a refused connection, or a DNS failure.
pub(crate) fn certificate_error_kind(
    error: &(dyn std::error::Error + Send + Sync + 'static),
) -> Option<String> {
    // `source()` hands back a plain `&dyn Error`, so walk it through the
    // narrower trait object even though the entry point is `Send + Sync`.
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = current {
        // `error_chain` (client.rs) already folds the whole `source()` chain
        // into the message, so the marker can sit at any level: rustls says
        // "invalid peer certificate: UnknownIssuer", BoringSSL (the stealth
        // transport) says "certificate verify failed".
        let text = cause.to_string();
        let rejected = text.contains("invalid peer certificate")
            || text.contains("certificate verify failed")
            || text.contains("CERTIFICATE_VERIFY_FAILED");
        if rejected {
            // rustls wraps the causes it has no variant for, e.g.
            // `Other(OtherError(CaUsedAsEndEntity))`.
            let kind = other_reason(&text)
                .or_else(|| {
                    CERTIFICATE_ERROR_KINDS
                        .iter()
                        .copied()
                        .find(|kind| text.contains(kind))
                })
                .unwrap_or("certificate rejected");
            return Some(kind.to_string());
        }
        current = cause.source();
    }
    None
}

/// The inner cause of `Other(OtherError(<cause>))`, so the header line names the
/// real reason instead of just "Other".
fn other_reason(text: &str) -> Option<&str> {
    text.split_once("Other(OtherError(")?
        .1
        .split(')')
        .next()
}

/// Log the full diagnosis for a certificate failure, if `error` is one.
///
/// Returns the emitted lines so tests can assert on them without a subscriber.
pub(crate) async fn log_certificate_failure(
    url: &Url,
    error: &(dyn std::error::Error + Send + Sync + 'static),
    transport: &str,
    allow_private: bool,
    proxy: Option<&str>,
) -> Option<Vec<String>> {
    let kind = certificate_error_kind(error)?;
    let host = url.host_str()?;
    if url.scheme() != "https" {
        return None;
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let endpoint = format!("{host}:{port}");

    if !remember_endpoint(&endpoint) {
        let line = format!(
            "TLS certificate verification failed for {endpoint} ({kind}, {transport}); \
             chain diagnosis already logged for this endpoint"
        );
        tracing::warn!("{line}");
        return Some(vec![line]);
    }

    let lines = diagnose(host, port, &kind, transport, allow_private, proxy).await;
    for line in &lines {
        tracing::warn!("{line}");
    }
    Some(lines)
}

/// True the first time `endpoint` is seen, false afterwards.
fn remember_endpoint(endpoint: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    // A poisoned lock here would only cost a duplicate log line.
    let Ok(mut seen) = seen.lock() else {
        return true;
    };
    if seen.contains(endpoint) {
        return false;
    }
    if seen.len() >= MAX_DIAGNOSED_ENDPOINTS {
        seen.clear();
    }
    seen.insert(endpoint.to_string());
    true
}

/// Build the diagnosis lines for one endpoint. Never fails: an unavailable
/// chain produces an explanation instead of no output.
pub(crate) async fn diagnose(
    host: &str,
    port: u16,
    kind: &str,
    transport: &str,
    allow_private: bool,
    proxy: Option<&str>,
) -> Vec<String> {
    let mut lines = vec![format!(
        "TLS certificate verification failed for {host}:{port} ({kind}, {transport})"
    )];

    if let Some(proxy) = proxy {
        lines.push(format!(
            "  presented chain not probed: traffic goes through a proxy ({proxy}); \
             inspect it with `openssl s_client -showcerts -connect {host}:{port}`"
        ));
        return lines;
    }

    let chain = match probe_presented_chain(host, port, allow_private).await {
        Ok(chain) if !chain.is_empty() => chain,
        Ok(_) => {
            lines.push("  presented chain: empty".to_string());
            return lines;
        }
        Err(reason) => {
            lines.push(format!(
                "  presented chain unavailable ({reason}); \
                 inspect it with `openssl s_client -showcerts -connect {host}:{port}`"
            ));
            return lines;
        }
    };

    let mut anchors = bundled_anchors().to_vec();
    let custom_roots = configured_root_paths();
    let custom = custom_anchors(&custom_roots);
    let custom_count = custom.len();
    anchors.extend(custom);

    lines.push(format!(
        "  presented chain: {} certificate(s)",
        chain.len()
    ));
    for (index, cert) in chain.iter().enumerate() {
        lines.push(format!(
            "  [{index}] subject=\"{}\" issuer=\"{}\" notAfter={}",
            cert.subject, cert.issuer, cert.not_after
        ));
    }

    let bundled = webpki_roots::TLS_SERVER_ROOTS.len();
    match missing_issuer(&chain, &anchors) {
        None => lines.push(format!(
            "  every presented issuer matches a trust anchor ({bundled} bundled roots, \
             {custom_count} custom roots); the rejection is not a missing root \
             (check validity, key usage, or name constraints on the lines above)"
        )),
        Some(index) => {
            let issuer = &chain[index];
            lines.push(format!(
                "  no trust anchor matches the issuer \"{}\" of chain[{index}] \
                 ({bundled} bundled roots, {custom_count} custom roots)",
                issuer.issuer
            ));
            if let Some(anchor) = anchors
                .iter()
                .find(|anchor| anchor.name == issuer.issuer && anchor.der != issuer.issuer_der)
            {
                lines.push(format!(
                    "  an anchor displays the same name (\"{}\") but its DER differs; \
                     rustls-webpki requires byte equality, Chrome/OpenSSL normalize instead",
                    anchor.name
                ));
            }
            if issuer.subject_der == issuer.issuer_der {
                lines.push(format!(
                    "  chain[{index}] is self-signed: the server sent its own root, which is \
                     not in the store"
                ));
            }
            lines.push(format!(
                "  fix: add a trust anchor with subject \"{}\" to SSL_CERT_FILE or \
                 SSL_CERT_DIR (the certificate itself when it is a root, otherwise the root \
                 that issued it)",
                issuer.issuer
            ));
            lines.push(
                "  a store change cannot help when the server was supposed to send that \
                 certificate in its chain: rustls-webpki builds a path only from the presented \
                 chain plus the trust anchors, never fetches authorityInfoAccess, and compares \
                 issuer/subject DER byte-for-byte, so a cross-signed chain needs the parent root \
                 present"
                    .to_string(),
            );
        }
    }

    lines
}

// --- chain probe -----------------------------------------------------------

/// A certificate as the server presented it, reduced to what the user needs to
/// identify the missing root.
struct PresentedCert {
    subject: String,
    issuer: String,
    subject_der: Vec<u8>,
    issuer_der: Vec<u8>,
    not_after: String,
}

/// A trust anchor reduced to its subject DN.
#[derive(Clone)]
struct Anchor {
    name: String,
    der: Vec<u8>,
}

impl AcceptAnyChain {
    fn provider() -> &'static Arc<CryptoProvider> {
        static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
        // Built explicitly instead of `ClientConfig::builder()` so the probe
        // does not depend on which provider (if any) the process installed as
        // its default.
        PROVIDER.get_or_init(|| Arc::new(rustls::crypto::ring::default_provider()))
    }
}

/// Accepts any chain so the handshake gets far enough to expose the
/// certificates the server sends. Handshake signatures are still verified;
/// only the path/name checks are skipped, and the parsed chain is thrown away
/// after being formatted into the log line.
#[derive(Debug)]
struct AcceptAnyChain;

impl ServerCertVerifier for AcceptAnyChain {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &Self::provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &Self::provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        Self::provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Connect to `host:port`, run one handshake, and return the chain the server
/// presented, as parsed certificates. The whole probe shares one deadline so a
/// failing navigation cannot be delayed by more than `PROBE_TIMEOUT`.
async fn probe_presented_chain(
    host: &str,
    port: u16,
    allow_private: bool,
) -> Result<Vec<PresentedCert>, String> {
    match tokio::time::timeout(
        PROBE_TIMEOUT,
        probe_presented_chain_inner(host, port, allow_private),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(format!(
            "probe gave up after {}s",
            PROBE_TIMEOUT.as_secs()
        )),
    }
}

async fn probe_presented_chain_inner(
    host: &str,
    port: u16,
    allow_private: bool,
) -> Result<Vec<PresentedCert>, String> {
    let addrs = resolve_for_probe(host, port, allow_private).await?;
    let mut last_error = format!("no address for {host}:{port}");
    for addr in addrs {
        match probe_addr(host, addr).await {
            Ok(chain) => return Ok(chain),
            Err(reason) => last_error = reason,
        }
    }
    Err(last_error)
}

/// Same SSRF deny-set as the real transport. The probe only ever targets a host
/// the caller just tried to reach, so this cannot reach anything new.
async fn resolve_for_probe(
    host: &str,
    port: u16,
    allow_private: bool,
) -> Result<Vec<SocketAddr>, String> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|error| format!("DNS lookup failed: {error}"))?
        .collect();
    if addrs.is_empty() {
        return Err("DNS lookup returned no address".to_string());
    }
    if !(allow_private || env_allows_private_network()) {
        if let Some(blocked) = addrs.iter().find(|addr| is_forbidden_ip(addr.ip())) {
            return Err(format!(
                "{} is a forbidden address and --allow-private-network is not set",
                blocked.ip()
            ));
        }
    }
    Ok(addrs)
}

async fn probe_addr(host: &str, addr: SocketAddr) -> Result<Vec<PresentedCert>, String> {
    let tcp = TcpStream::connect(addr)
        .await
        .map_err(|error| format!("connect to {addr} failed: {error}"))?;

    let config = rustls::ClientConfig::builder_with_provider(AcceptAnyChain::provider().clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("TLS config failed: {error}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyChain))
        .with_no_client_auth();

    let server_name = ServerName::try_from(host.to_string())
        .map_err(|error| format!("invalid SNI name '{host}': {error}"))?;
    let stream = TlsConnector::from(Arc::new(config))
        .connect(server_name, tcp)
        .await
        .map_err(|error| format!("handshake with {addr} failed: {error}"))?;

    let chain = stream
        .get_ref()
        .1
        .peer_certificates()
        .ok_or_else(|| "server presented no certificate".to_string())?;

    Ok(chain.iter().filter_map(|cert| parse_certificate(cert.as_ref())).collect())
}

// --- trust anchors ---------------------------------------------------------

fn bundled_anchors() -> &'static [Anchor] {
    static ANCHORS: OnceLock<Vec<Anchor>> = OnceLock::new();
    ANCHORS.get_or_init(|| {
        webpki_roots::TLS_SERVER_ROOTS
            .iter()
            .map(|anchor| {
                let der = anchor.subject.as_ref().to_vec();
                Anchor {
                    name: parse_name(&der).unwrap_or_default(),
                    der,
                }
            })
            .collect()
    })
}

fn custom_anchors(paths: &[std::path::PathBuf]) -> Vec<Anchor> {
    let mut anchors = Vec::new();
    for path in paths {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        for der in pem_certificates(&bytes).unwrap_or_else(|| vec![bytes]) {
            let Some(subject_der) = certificate_subject(&der) else {
                continue;
            };
            anchors.push(Anchor {
                name: parse_name(&subject_der).unwrap_or_default(),
                der: subject_der,
            });
        }
    }
    anchors
}

/// Index of the presented certificate whose issuer matches neither another
/// presented certificate nor a trust anchor — the step at which webpki's path
/// build gives up. `None` when the whole chain resolves.
fn missing_issuer(chain: &[PresentedCert], anchors: &[Anchor]) -> Option<usize> {
    let mut index = 0usize;
    for _ in 0..=chain.len() {
        let node = &chain[index];
        if anchors.iter().any(|anchor| anchor.der == node.issuer_der) {
            return None;
        }
        match chain
            .iter()
            .position(|candidate| candidate.subject_der == node.issuer_der)
        {
            // Keep walking up the presented chain.
            Some(next) if next != index => index = next,
            // Self-signed (the server sent its own root) or a dead end.
            _ => return Some(index),
        }
    }
    None
}

// --- DER --------------------------------------------------------------

/// One DER TLV: tag, value, remainder.
fn read_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&length_byte, rest) = rest.split_first()?;
    let (length, rest) = if length_byte < 0x80 {
        (length_byte as usize, rest)
    } else {
        // Long form only, up to 3 length bytes (16 MiB), which is far past any
        // certificate this diagnostic will ever see.
        let count = (length_byte & 0x7f) as usize;
        if count == 0 || count > 3 || rest.len() < count {
            return None;
        }
        let length = rest[..count]
            .iter()
            .fold(0usize, |acc, byte| (acc << 8) | *byte as usize);
        (length, &rest[count..])
    };
    if rest.len() < length {
        return None;
    }
    Some((tag, &rest[..length], &rest[length..]))
}

fn certificate_subject(der: &[u8]) -> Option<Vec<u8>> {
    let (tag, body, _) = read_tlv(der)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, tbs, _) = read_tlv(body)?;
    if tag != 0x30 {
        return None;
    }
    let mut cursor = tbs;
    // [0] version is optional.
    if let Some((0xa0, _, rest)) = read_tlv(cursor) {
        cursor = rest;
    }
    // serialNumber, signature, then issuer, validity, subject.
    let (_, _, rest) = read_tlv(cursor)?; // serialNumber
    cursor = rest;
    let (_, _, rest) = read_tlv(cursor)?; // signature
    cursor = rest;
    let (_, _, rest) = read_tlv(cursor)?; // issuer
    cursor = rest;
    let (_, _, rest) = read_tlv(cursor)?; // validity
    cursor = rest;
    let (tag, subject, _) = read_tlv(cursor)?;
    if tag != 0x30 {
        return None;
    }
    Some(subject.to_vec())
}

fn parse_certificate(der: &[u8]) -> Option<PresentedCert> {
    let (tag, body, _) = read_tlv(der)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, tbs, _) = read_tlv(body)?;
    if tag != 0x30 {
        return None;
    }
    let mut cursor = tbs;
    if let Some((0xa0, _, rest)) = read_tlv(cursor) {
        cursor = rest;
    }
    let (_, _, rest) = read_tlv(cursor)?; // serialNumber
    cursor = rest;
    let (_, _, rest) = read_tlv(cursor)?; // signature
    cursor = rest;
    let (tag, issuer, rest) = read_tlv(cursor)?;
    if tag != 0x30 {
        return None;
    }
    cursor = rest;
    let (tag, validity, rest) = read_tlv(cursor)?;
    if tag != 0x30 {
        return None;
    }
    cursor = rest;
    let (tag, subject, _) = read_tlv(cursor)?;
    if tag != 0x30 {
        return None;
    }

    Some(PresentedCert {
        subject: parse_name(subject).unwrap_or_default(),
        issuer: parse_name(issuer).unwrap_or_default(),
        subject_der: subject.to_vec(),
        issuer_der: issuer.to_vec(),
        not_after: parse_validity_not_after(validity).unwrap_or_default(),
    })
}

/// Render a DER `Name` (the *content* of the RDNSequence SEQUENCE) as
/// `CN=...,O=...`, RFC 4514 order preserved from the DER.
fn parse_name(sequence: &[u8]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cursor = sequence;
    while !cursor.is_empty() {
        let (tag, rdn, rest) = read_tlv(cursor)?;
        cursor = rest;
        if tag != 0x31 {
            continue;
        }
        let mut rdn_cursor = rdn;
        while !rdn_cursor.is_empty() {
            let (_, attribute, rest) = read_tlv(rdn_cursor)?;
            rdn_cursor = rest;
            let (0x06, oid, rest) = read_tlv(attribute)? else {
                continue;
            };
            let Some((value_tag, value, _)) = read_tlv(rest) else {
                continue;
            };
            parts.push(format!("{}={}", oid_label(oid), decode_value(value_tag, value)));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(","))
    }
}

fn parse_validity_not_after(validity: &[u8]) -> Option<String> {
    let (_, _, rest) = read_tlv(validity)?; // notBefore
    let (_, not_after, _) = read_tlv(rest)?;
    Some(String::from_utf8_lossy(not_after).into_owned())
}

fn oid_label(oid: &[u8]) -> String {
    const KNOWN: &[(&[u8], &str)] = &[
        (&[0x55, 0x04, 0x03], "CN"),
        (&[0x55, 0x04, 0x06], "C"),
        (&[0x55, 0x04, 0x07], "L"),
        (&[0x55, 0x04, 0x08], "ST"),
        (&[0x55, 0x04, 0x0a], "O"),
        (&[0x55, 0x04, 0x0b], "OU"),
        (&[0x55, 0x04, 0x05], "serialNumber"),
        (&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x01], "emailAddress"),
        (&[0x09, 0x92, 0x26, 0x89, 0x93, 0xf2, 0x2c, 0x64, 0x01, 0x19], "DC"),
    ];
    if let Some((_, label)) = KNOWN.iter().find(|(known, _)| *known == oid) {
        return (*label).to_string();
    }
    dotted_oid(oid)
}

fn dotted_oid(oid: &[u8]) -> String {
    let Some((&first, rest)) = oid.split_first() else {
        return String::from("<empty oid>");
    };
    let mut text = format!("{}.{}", first / 40, first % 40);
    let mut value: u64 = 0;
    for &byte in rest {
        value = (value << 7) | (byte & 0x7f) as u64;
        if byte & 0x80 == 0 {
            text.push('.');
            text.push_str(&value.to_string());
            value = 0;
        }
    }
    text
}

fn decode_value(tag: u8, value: &[u8]) -> String {
    match tag {
        // UTF8String, PrintableString, IA5String, T61String, VisibleString.
        0x0c | 0x13 | 0x14 | 0x16 | 0x1a => String::from_utf8_lossy(value).into_owned(),
        // BMPString: UTF-16BE.
        0x1e => {
            let units: Vec<u16> = value
                .chunks_exact(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        }
        _ => value.iter().map(|byte| format!("{byte:02x}")).collect(),
    }
}

/// Decode every `-----BEGIN CERTIFICATE-----` block in `bytes`. `None` when the
/// file holds no PEM block, so the caller can fall back to treating it as DER
/// (the same order `configured_root_certificates` uses).
fn pem_certificates(bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let text = std::str::from_utf8(bytes).ok()?;
    let mut blocks = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(BEGIN) {
        let after_begin = &rest[start + BEGIN.len()..];
        let end = after_begin.find(END)?;
        let body: String = after_begin[..end]
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        if let Ok(der) =
            base64::engine::general_purpose::STANDARD.decode(body.as_bytes())
        {
            blocks.push(der);
        }
        rest = &after_begin[end + END.len()..];
    }
    if blocks.is_empty() {
        None
    } else {
        Some(blocks)
    }
}

#[cfg(test)]
#[path = "tls_diag_tests.rs"]
mod tests;

/// Only used by the tests, which need the PEM decoder without the anchor scan.
#[cfg(test)]
pub(crate) fn pem_certificates_for_test(bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
    pem_certificates(bytes)
}

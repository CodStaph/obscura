//! Tests for the TLS certificate-failure diagnosis. Offline: every fixture is
//! a local listener minted by `rcgen`.

use super::*;
use std::sync::Arc;

/// A CA plus a leaf for `127.0.0.1`: the CA PEM and the leaf DER.
fn leaf_parts() -> (String, Vec<u8>) {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Diagnosis Test Root");
    ca_params
        .distinguished_name
        .push(rcgen::DnType::OrganizationName, "Obscura Tests");
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();

    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let mut leaf_params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
    leaf_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "diagnosis.test");
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .unwrap();

    (ca_cert.pem(), leaf_cert.der().to_vec())
}

/// Serve `chain` (leaf first) over TLS on a random loopback port.
async fn tls_fixture(chain: Vec<Vec<u8>>, key_pem: String) -> u16 {
    let certs = chain
        .into_iter()
        .map(tokio_rustls::rustls::pki_types::CertificateDer::from)
        .collect::<Vec<_>>();
    let key = tokio_rustls::rustls::pki_types::PrivateKeyDer::Pkcs8(
        tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer::from(
            rcgen::KeyPair::from_pem(&key_pem).unwrap().serialize_der(),
        ),
    );
    let config = tokio_rustls::rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                // The probe only needs the Certificate message, so a failed or
                // abandoned handshake is expected here.
                let _ = acceptor.accept(stream).await;
            });
        }
    });
    port
}

#[test]
fn parses_utf8_organization_and_common_name() {
    let (_ca_pem, leaf_der) = leaf_parts();
    let cert = parse_certificate(&leaf_der).expect("leaf parses");
    assert_eq!(cert.subject, "CN=diagnosis.test");
    assert_eq!(cert.issuer, "CN=Diagnosis Test Root,O=Obscura Tests");
    assert!(!cert.not_after.is_empty(), "notAfter is reported");
    assert!(!cert.issuer_der.is_empty(), "issuer DER is kept for matching");
}

#[test]
fn rejects_non_certificate_input() {
    assert!(parse_certificate(&[0x30, 0x03, 0x02, 0x01, 0x01]).is_none());
    assert!(parse_certificate(&[]).is_none());
    assert!(parse_name(&[0x30, 0x84, 0xff, 0xff, 0xff, 0xff]).is_none());
}

#[test]
fn pem_blocks_decode_and_der_falls_through() {
    let (ca_pem, _leaf_der) = leaf_parts();
    let blocks = pem_certificates_for_test(ca_pem.as_bytes()).expect("PEM decodes");
    assert_eq!(blocks.len(), 1);
    assert!(pem_certificates_for_test(&blocks[0]).is_none(), "DER is not PEM");
}

#[test]
fn name_matching_walks_the_presented_chain() {
    let (_ca_pem, leaf_der) = leaf_parts();
    let leaf = parse_certificate(&leaf_der).unwrap();
    let anchors = vec![Anchor {
        name: leaf.issuer.clone(),
        der: leaf.issuer_der.clone(),
    }];
    assert_eq!(missing_issuer(std::slice::from_ref(&leaf), &anchors), None);
    assert_eq!(
        missing_issuer(std::slice::from_ref(&leaf), &[]),
        Some(0),
        "without the anchor the leaf's own issuer is the missing one"
    );
}

#[test]
fn certificate_error_kind_reads_the_source_chain() {
    #[derive(Debug)]
    struct Layer(String, Option<Box<Layer>>);

    impl std::fmt::Display for Layer {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str(&self.0)
        }
    }

    impl std::error::Error for Layer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref().map(|layer| layer as &(dyn std::error::Error + 'static))
        }
    }

    let tls = Layer(
        "invalid peer certificate: UnknownIssuer".to_string(),
        None,
    );
    let top = Layer(
        "error sending request for url (https://example.test/) / client error (Connect)".to_string(),
        Some(Box::new(tls)),
    );
    assert_eq!(certificate_error_kind(&top).as_deref(), Some("UnknownIssuer"));

    let expired = Layer("invalid peer certificate: Expired".to_string(), None);
    assert_eq!(certificate_error_kind(&expired).as_deref(), Some("Expired"));

    let wrapped = Layer(
        "invalid peer certificate: Other(OtherError(CaUsedAsEndEntity))".to_string(),
        None,
    );
    assert_eq!(
        certificate_error_kind(&wrapped).as_deref(),
        Some("CaUsedAsEndEntity"),
        "an unclassified rustls cause keeps its inner name"
    );

    let boring = Layer(
        "error sending request: client error (Connect): certificate verify failed".to_string(),
        None,
    );
    assert_eq!(
        certificate_error_kind(&boring).as_deref(),
        Some("certificate rejected"),
        "BoringSSL reports no variant name"
    );

    let timeout = Layer("operation timed out".to_string(), None);
    assert_eq!(certificate_error_kind(&timeout), None);
}

#[tokio::test]
async fn unknown_issuer_diagnosis_names_the_missing_root() {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Missing Diagnosed Root");
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();

    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf_params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .unwrap();

    // Only the leaf is served: the root that issued it is what the store lacks.
    let port = tls_fixture(
        vec![leaf_cert.der().to_vec()],
        leaf_key.serialize_pem(),
    )
    .await;

    let lines = diagnose("127.0.0.1", port, "UnknownIssuer", "rustls", true, None).await;
    let text = lines.join("\n");

    assert!(
        text.contains("presented chain: 1 certificate(s)"),
        "chain line: {text}"
    );
    assert!(
        text.contains("CN=Missing Diagnosed Root"),
        "the missing issuer is named: {text}"
    );
    assert!(
        text.contains("no trust anchor matches the issuer"),
        "matching verdict: {text}"
    );
    assert!(
        text.contains("SSL_CERT_FILE"),
        "the fix is named: {text}"
    );
}

#[tokio::test]
async fn a_missing_intermediate_does_not_get_blamed_on_the_store() {
    // The server sends a leaf issued by an intermediate it did not send, so the
    // missing issuer is the intermediate, not a root the user can install.
    let root_key = rcgen::KeyPair::generate().unwrap();
    let mut root_params = rcgen::CertificateParams::new(Vec::new()).unwrap();
    root_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let root_cert = root_params.self_signed(&root_key).unwrap();

    let intermediate_key = rcgen::KeyPair::generate().unwrap();
    let mut intermediate_params = rcgen::CertificateParams::new(Vec::new()).unwrap();
    intermediate_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    intermediate_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Forgotten Intermediate");
    let intermediate_cert = intermediate_params
        .signed_by(&intermediate_key, &root_cert, &root_key)
        .unwrap();

    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf_params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &intermediate_cert, &intermediate_key)
        .unwrap();

    let port = tls_fixture(vec![leaf_cert.der().to_vec()], leaf_key.serialize_pem()).await;
    let text =
        diagnose("127.0.0.1", port, "UnknownIssuer", "rustls", true, None)
            .await
            .join("\n");

    assert!(
        text.contains("\"CN=Forgotten Intermediate\""),
        "the missing issuer is the intermediate: {text}"
    );
    assert!(
        text.contains("never fetches authorityInfoAccess"),
        "the no-AIA limitation is stated: {text}"
    );
}

#[tokio::test]
async fn a_proxied_failure_skips_the_probe() {
    let text = diagnose(
        "127.0.0.1",
        1,
        "UnknownIssuer",
        "rustls",
        true,
        Some("socks5://127.0.0.1:1080"),
    )
    .await
    .join("\n");
    assert!(text.contains("presented chain not probed"), "{text}");
    assert!(text.contains("socks5://127.0.0.1:1080"), "{text}");
}

#[tokio::test]
async fn an_unreachable_endpoint_explains_instead_of_failing() {
    // Nothing listens on this port: the diagnosis must still be one paragraph.
    let text = diagnose("127.0.0.1", 1, "UnknownIssuer", "rustls", true, None)
        .await
        .join("\n");
    assert!(text.contains("presented chain unavailable"), "{text}");
}

#[tokio::test]
async fn the_same_endpoint_is_diagnosed_once() {
    let url = url::Url::parse("https://example.test/").unwrap();
    let error = {
        #[derive(Debug)]
        struct E(&'static str);
        impl std::fmt::Display for E {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(self.0)
            }
        }
        impl std::error::Error for E {}
        E("invalid peer certificate: UnknownIssuer")
    };
    let proxy = Some("http://127.0.0.1:1");
    let first = log_certificate_failure(&url, &error, "rustls", true, proxy)
        .await
        .expect("a certificate failure is diagnosed");
    assert!(first[0].contains("TLS certificate verification failed"));
    let second = log_certificate_failure(&url, &error, "rustls", true, proxy)
        .await
        .expect("still a certificate failure");
    assert_eq!(
        second.len(),
        1,
        "the second call only repeats the header: {second:?}"
    );
    assert!(second[0].contains("already logged"));
}

// Obscura-local addition (not upstream rustls-webpki).
//
// RSA PKCS#1 v1.5 signature verification for 1024-bit keys. Upstream webpki
// only registers algorithms covering 2048+ bit RSA keys, and neither ring nor
// aws-lc-rs will verify a 1024-bit RSA signature at all, so a certificate
// chain signed by a 1024-bit CA fails verification before any key-size
// check could even run. This module registers three additional algorithms
// (PKCS#1 v1.5 with SHA-256/384/512) whose verification backend is the
// pure-Rust `rsa` crate, which accepts any RSA key size. Obscura uses this
// for internal deployments whose private PKI still runs 1024-bit CAs.
//
// The algorithms are appended to `ALL_VERIFICATION_ALGS`, so every other
// check webpki performs (chain building, validity dates, hostname match,
// trust-anchor matching, EKU) still runs exactly as before; only the
// signature verification itself is extended to 1024-bit keys.

use pki_types::{alg_id, AlgorithmIdentifier, InvalidSignature, SignatureVerificationAlgorithm};
use rsa::pkcs1::DecodeRsaPublicKey;
use rsa::pkcs1v15::VerifyingKey;
use rsa::pkcs8::AssociatedOid;
use rsa::sha2::Digest;
use rsa::signature::Verifier;
use rsa::traits::PublicKeyParts;
use rsa::RsaPublicKey;

/// Key-size window this module accepts: 1024 to 8192 bits. Upstream's
/// 2048_8192 algorithms cover 2048+ via ring, but ring refuses to verify
/// below 2048, so this module (pure-Rust `rsa` crate, which accepts any key
/// size) covers the full 1024-8192 range itself; keys above 8192 stay
/// rejected everywhere.
const MIN_BITS: usize = 1024;
const MAX_BITS: usize = 8192;

struct Rsa1024Algorithm<D> {
    public_key_alg_id: AlgorithmIdentifier,
    signature_alg_id: AlgorithmIdentifier,
    // `PhantomData<fn() -> D>` keeps the struct Send + Sync for any D,
    // unlike `PhantomData<D>`.
    _digest: core::marker::PhantomData<fn() -> D>,
}

// Manual `Debug` instead of derive: the trait requires `Debug` for any `D`,
// and a derive would add a `D: Debug` bound.
impl<D> core::fmt::Debug for Rsa1024Algorithm<D> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Rsa1024Algorithm").finish()
    }
}

impl<D> SignatureVerificationAlgorithm for Rsa1024Algorithm<D>
where
    D: Digest + AssociatedOid,
{
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        self.public_key_alg_id
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        self.signature_alg_id
    }

    fn verify_signature(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        // webpki passes the DER-encoded RSAPublicKey (the BIT STRING contents
        // of the SubjectPublicKeyInfo), not the SPKI wrapper.
        let key = RsaPublicKey::from_pkcs1_der(public_key).map_err(|_| InvalidSignature)?;
        let bits = key.n().bits();
        if !(MIN_BITS..=MAX_BITS).contains(&bits) {
            return Err(InvalidSignature);
        }
        let sig = rsa::pkcs1v15::Signature::try_from(signature).map_err(|_| InvalidSignature)?;
        VerifyingKey::<D>::new(key)
            .verify(message, &sig)
            .map_err(|_| InvalidSignature)
    }
}

/// RSA PKCS#1 1.5 signatures using SHA-256 for keys of 1024-8192 bits.
pub static RSA_PKCS1_1024_8192_SHA256: &dyn SignatureVerificationAlgorithm =
    &Rsa1024Algorithm::<rsa::sha2::Sha256> {
        public_key_alg_id: alg_id::RSA_ENCRYPTION,
        signature_alg_id: alg_id::RSA_PKCS1_SHA256,
        _digest: core::marker::PhantomData,
    };

/// RSA PKCS#1 1.5 signatures using SHA-384 for keys of 1024-8192 bits.
pub static RSA_PKCS1_1024_8192_SHA384: &dyn SignatureVerificationAlgorithm =
    &Rsa1024Algorithm::<rsa::sha2::Sha384> {
        public_key_alg_id: alg_id::RSA_ENCRYPTION,
        signature_alg_id: alg_id::RSA_PKCS1_SHA384,
        _digest: core::marker::PhantomData,
    };

/// RSA PKCS#1 1.5 signatures using SHA-512 for keys of 1024-8192 bits.
pub static RSA_PKCS1_1024_8192_SHA512: &dyn SignatureVerificationAlgorithm =
    &Rsa1024Algorithm::<rsa::sha2::Sha512> {
        public_key_alg_id: alg_id::RSA_ENCRYPTION,
        signature_alg_id: alg_id::RSA_PKCS1_SHA512,
        _digest: core::marker::PhantomData,
    };

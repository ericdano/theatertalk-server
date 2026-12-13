//! Client identities (certificates) and server certificate trust.
//!
//! Mumble identifies registered users by the SHA-1 hash of their client
//! certificate, so an identity must be kept for good once a user registers.
//! The app stores it in the Keychain (iOS) or Keystore-backed storage
//! (Android); this module only creates and converts them.
//!
//! Most Mumble servers use self-signed certificates. As in the original iOS
//! app, a server certificate is accepted if it chains to a public CA or if its
//! SHA-256 fingerprint was pinned earlier by the user. Otherwise the connection
//! fails with [`crate::client::Error::UntrustedCertificate`], which carries the
//! fingerprint so the UI can ask the user and retry with it pinned.

use std::sync::{Arc, Mutex};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};
use sha1::Sha1;
use sha2::{Digest, Sha256};

/// A client certificate and its private key, both DER-encoded.
#[derive(Clone)]
pub struct Identity {
    pub cert_der: Vec<u8>,
    /// PKCS#8 private key.
    pub key_der: Vec<u8>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity").field("sha1", &self.sha1_hex()).finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("certificate generation failed: {0}")]
pub struct CertError(String);

impl Identity {
    /// Creates a new self-signed identity (ECDSA P-256) with `name` as the
    /// subject common name.
    pub fn generate(name: &str) -> Result<Self, CertError> {
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).map_err(|e| CertError(e.to_string()))?;
        params.distinguished_name.push(rcgen::DnType::CommonName, name);
        let key = rcgen::KeyPair::generate().map_err(|e| CertError(e.to_string()))?;
        let cert = params.self_signed(&key).map_err(|e| CertError(e.to_string()))?;
        Ok(Self { cert_der: cert.der().to_vec(), key_der: key.serialize_der() })
    }

    /// The hash Mumble servers use to recognise this identity (lowercase hex SHA-1
    /// of the certificate), as shown in the desktop client.
    pub fn sha1_hex(&self) -> String {
        sha1_hex(&self.cert_der)
    }

    pub(crate) fn rustls_parts(&self) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
        (
            vec![CertificateDer::from(self.cert_der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone())),
        )
    }
}

pub fn sha1_hex(der: &[u8]) -> String {
    hex::encode(Sha1::digest(der))
}

pub fn sha256_hex(der: &[u8]) -> String {
    hex::encode(Sha256::digest(der))
}

/// The server certificate presented during the last handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerCertificate {
    pub sha256: String,
    pub sha1: String,
    pub der: Vec<u8>,
}

/// Accepts certificates that chain to a public CA or match a pinned SHA-256
/// fingerprint, and records what the server presented.
/// The TLS crypto backend.
///
/// This uses `ring` because it cross-compiles to iOS and Android with only a C
/// compiler. rustls marks it deprecated because it lacks post-quantum key
/// exchange. Mumble servers (OpenSSL via Qt) do not need that for
/// compatibility, but moving to `aws-lc-rs` is a planned follow-up once the
/// mobile build has cmake available.
#[allow(deprecated)]
pub(crate) fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[derive(Debug)]
pub(crate) struct PinningVerifier {
    webpki: Arc<WebPkiServerVerifier>,
    pinned: Vec<String>,
    algorithms: WebPkiSupportedAlgorithms,
    pub(crate) seen: Arc<Mutex<Option<PeerCertificate>>>,
}

impl PinningVerifier {
    pub(crate) fn new(provider: &Arc<CryptoProvider>, pinned: &[String]) -> Result<Self, rustls::Error> {
        let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .map_err(|e| rustls::Error::General(e.to_string()))?;
        Ok(Self {
            webpki,
            pinned: pinned.iter().map(|p| normalize_fingerprint(p)).collect(),
            algorithms: provider.signature_verification_algorithms,
            seen: Arc::new(Mutex::new(None)),
        })
    }
}

/// Lowercases a fingerprint and strips separators, so "AB:CD" matches "abcd".
pub fn normalize_fingerprint(fp: &str) -> String {
    fp.chars().filter(|c| c.is_ascii_hexdigit()).map(|c| c.to_ascii_lowercase()).collect()
}

impl ServerCertVerifier for PinningVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let sha256 = sha256_hex(end_entity);
        *self.seen.lock().unwrap() =
            Some(PeerCertificate { sha256: sha256.clone(), sha1: sha1_hex(end_entity), der: end_entity.to_vec() });
        if self.pinned.contains(&sha256) {
            return Ok(ServerCertVerified::assertion());
        }
        self.webpki.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    // Handshake signatures are always checked, pinned or not.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_identity_is_usable_by_rustls() {
        let id = Identity::generate("Test User").unwrap();
        assert_eq!(id.sha1_hex().len(), 40);
        let (chain, key) = id.rustls_parts();
        let provider = crypto_provider();
        let verifier = PinningVerifier::new(&provider, &[]).unwrap();
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_client_auth_cert(chain, key)
            .expect("rustls accepts the generated identity");
    }

    #[test]
    fn fingerprints_normalize() {
        assert_eq!(normalize_fingerprint("AB:cd 01"), "abcd01");
    }
}

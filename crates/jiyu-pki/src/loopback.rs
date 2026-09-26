//! TLS client settings for talking to dev servers on loopback.
//!
//! Dev servers that listen with HTTPS usually present a self-signed
//! certificate, so these settings accept any certificate. That is safe only
//! because the other end is a loopback listener that detection confirmed to
//! belong to the current user (docs/design/README.md); never use them for
//! anything else.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};

pub fn client_config() -> Arc<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate(provider)))
        .with_no_client_auth();
    Arc::new(config)
}

#[derive(Debug)]
struct AcceptAnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    // Signatures are still checked, so the handshake is a real one.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The certificate is not checked, but the signature over the
    /// handshake is, and rustls offers only the schemes named here. An
    /// empty list leaves nothing to agree on, so every HTTPS dev server
    /// would fail the handshake rather than be forwarded to.
    #[test]
    fn the_schemes_offered_are_the_providers_own() {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let expected = provider.signature_verification_algorithms.supported_schemes();
        let verifier = AcceptAnyCertificate(provider);

        assert_eq!(verifier.supported_verify_schemes(), expected);
        assert!(!expected.is_empty());
        assert!(expected.contains(&SignatureScheme::ECDSA_NISTP256_SHA256));
    }
}

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use rcgen::{CertifiedKey, generate_simple_self_signed};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme};
use sha2::{Digest, Sha256};
use yichen_identity::SecretBytes;

const CERTIFICATE_MAX_BYTES: usize = 64 * 1024;
const PRIVATE_KEY_MAX_BYTES: usize = 16 * 1024;
const FINGERPRINT_HEX_LENGTH: usize = 64;
const SERVER_ID_HEX_LENGTH: usize = 32;
pub(crate) const ALPN_PROTOCOL: &[u8] = b"yichen-control/1";

pub struct GeneratedTlsIdentity {
    server_name: String,
    certificate_der: Vec<u8>,
    private_key_pkcs8_der: SecretBytes,
    fingerprint: ServerCertificateFingerprint,
}

impl GeneratedTlsIdentity {
    #[must_use]
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    #[must_use]
    pub fn certificate_der(&self) -> &[u8] {
        &self.certificate_der
    }

    #[must_use]
    pub const fn private_key_pkcs8_der(&self) -> &SecretBytes {
        &self.private_key_pkcs8_der
    }

    #[must_use]
    pub const fn fingerprint(&self) -> &ServerCertificateFingerprint {
        &self.fingerprint
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerCertificateFingerprint(String);

impl ServerCertificateFingerprint {
    pub fn parse(value: impl Into<String>) -> Result<Self, TlsConfigError> {
        let value = value.into();
        if !is_lower_hex(&value, FINGERPRINT_HEX_LENGTH) {
            return Err(TlsConfigError::new(TlsConfigErrorKind::InvalidFingerprint));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn from_certificate(certificate_der: &[u8]) -> Self {
        let mut digest = Sha256::new();
        digest.update(certificate_der);
        Self(format!("{:x}", digest.finalize()))
    }
}

pub struct PinnedServerCertificate {
    server_name: String,
    certificate_der: Vec<u8>,
    fingerprint: ServerCertificateFingerprint,
}

impl PinnedServerCertificate {
    pub fn new(
        server_id: &str,
        certificate_der: Vec<u8>,
        expected_fingerprint: ServerCertificateFingerprint,
    ) -> Result<Self, TlsConfigError> {
        validate_certificate(&certificate_der)?;
        let actual = ServerCertificateFingerprint::from_certificate(&certificate_der);
        if actual != expected_fingerprint {
            return Err(TlsConfigError::new(TlsConfigErrorKind::FingerprintMismatch));
        }
        Ok(Self {
            server_name: server_name(server_id)?,
            certificate_der,
            fingerprint: actual,
        })
    }

    #[must_use]
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    #[must_use]
    pub const fn fingerprint(&self) -> &ServerCertificateFingerprint {
        &self.fingerprint
    }
}

pub fn generate_tls_identity(server_id: &str) -> Result<GeneratedTlsIdentity, TlsConfigError> {
    let server_name = server_name(server_id)?;
    let CertifiedKey { cert, key_pair } = generate_simple_self_signed(vec![server_name.clone()])
        .map_err(|_| TlsConfigError::new(TlsConfigErrorKind::GenerationFailed))?;
    let certificate_der = cert.der().to_vec();
    let private_key = key_pair.serialize_der();
    validate_certificate(&certificate_der)?;
    if private_key.is_empty() || private_key.len() > PRIVATE_KEY_MAX_BYTES {
        return Err(TlsConfigError::new(TlsConfigErrorKind::InvalidPrivateKey));
    }
    let private_key_pkcs8_der = SecretBytes::from_bytes(private_key)
        .map_err(|_| TlsConfigError::new(TlsConfigErrorKind::InvalidPrivateKey))?;
    let fingerprint = ServerCertificateFingerprint::from_certificate(&certificate_der);
    Ok(GeneratedTlsIdentity {
        server_name,
        certificate_der,
        private_key_pkcs8_der,
        fingerprint,
    })
}

pub fn tls_identity_from_material(
    server_id: &str,
    certificate_der: Vec<u8>,
    private_key_pkcs8_der: SecretBytes,
) -> Result<GeneratedTlsIdentity, TlsConfigError> {
    let server_name = server_name(server_id)?;
    build_server_config(&certificate_der, &private_key_pkcs8_der)?;
    let fingerprint = ServerCertificateFingerprint::from_certificate(&certificate_der);
    Ok(GeneratedTlsIdentity {
        server_name,
        certificate_der,
        private_key_pkcs8_der,
        fingerprint,
    })
}

pub fn build_server_config(
    certificate_der: &[u8],
    private_key_pkcs8_der: &SecretBytes,
) -> Result<Arc<ServerConfig>, TlsConfigError> {
    validate_certificate(certificate_der)?;
    if private_key_pkcs8_der.expose().len() > PRIVATE_KEY_MAX_BYTES {
        return Err(TlsConfigError::new(TlsConfigErrorKind::InvalidPrivateKey));
    }
    let certificate = CertificateDer::from(certificate_der.to_vec());
    let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        private_key_pkcs8_der.expose().to_vec(),
    ));
    let mut config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| TlsConfigError::new(TlsConfigErrorKind::TlsConfigurationFailed))?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], private_key)
            .map_err(|_| TlsConfigError::new(TlsConfigErrorKind::TlsConfigurationFailed))?;
    config.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];
    config.max_early_data_size = 0;
    Ok(Arc::new(config))
}

pub fn build_pinned_client_config(
    pinned: &PinnedServerCertificate,
) -> Result<Arc<ClientConfig>, TlsConfigError> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(pinned.certificate_der.clone()))
        .map_err(|_| TlsConfigError::new(TlsConfigErrorKind::InvalidCertificate))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let standard = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|_| TlsConfigError::new(TlsConfigErrorKind::TlsConfigurationFailed))?;
    let verifier = Arc::new(ExactLeafVerifier {
        standard,
        certificate_der: pinned.certificate_der.clone(),
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| TlsConfigError::new(TlsConfigErrorKind::TlsConfigurationFailed))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];
    config.enable_early_data = false;
    Ok(Arc::new(config))
}

#[derive(Debug)]
struct ExactLeafVerifier {
    standard: Arc<WebPkiServerVerifier>,
    certificate_der: Vec<u8>,
}

impl ServerCertVerifier for ExactLeafVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // Exact pinning supplements, never replaces, normal chain/name/time checks.
        let verified = self.standard.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        if end_entity.as_ref() != self.certificate_der.as_slice() {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.standard
            .verify_tls12_signature(message, cert, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.standard
            .verify_tls13_signature(message, cert, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.standard.supported_verify_schemes()
    }
}

/// Same certificate trust and TLS 1.3 policy, separate standard binary data ALPN.
pub fn build_h2_pinned_client_config(
    pinned: &PinnedServerCertificate,
) -> Result<Arc<ClientConfig>, TlsConfigError> {
    let mut config = build_pinned_client_config(pinned)?.as_ref().clone();
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(Arc::new(config))
}

pub fn build_h2_server_config(
    certificate_der: &[u8],
    key: &SecretBytes,
) -> Result<Arc<ServerConfig>, TlsConfigError> {
    let mut config = build_server_config(certificate_der, key)?.as_ref().clone();
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(Arc::new(config))
}

/// One licensed listener, one certificate and the existing TLS policy. The
/// accepted stream is classified by rustls ALPN, not by a custom wire preface.
pub fn build_multiplexed_server_config(
    certificate_der: &[u8],
    key: &SecretBytes,
) -> Result<Arc<ServerConfig>, TlsConfigError> {
    let mut config = build_server_config(certificate_der, key)?.as_ref().clone();
    config.alpn_protocols = vec![ALPN_PROTOCOL.to_vec(), b"h2".to_vec()];
    Ok(Arc::new(config))
}

fn server_name(server_id: &str) -> Result<String, TlsConfigError> {
    if !is_lower_hex(server_id, SERVER_ID_HEX_LENGTH) {
        return Err(TlsConfigError::new(TlsConfigErrorKind::InvalidServerId));
    }
    Ok(format!("{server_id}.yichen.local"))
}

fn validate_certificate(certificate_der: &[u8]) -> Result<(), TlsConfigError> {
    if certificate_der.is_empty() || certificate_der.len() > CERTIFICATE_MAX_BYTES {
        return Err(TlsConfigError::new(TlsConfigErrorKind::InvalidCertificate));
    }
    Ok(())
}

fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsConfigErrorKind {
    InvalidServerId,
    InvalidCertificate,
    InvalidPrivateKey,
    InvalidFingerprint,
    FingerprintMismatch,
    GenerationFailed,
    TlsConfigurationFailed,
}

pub struct TlsConfigError {
    kind: TlsConfigErrorKind,
}

impl TlsConfigError {
    const fn new(kind: TlsConfigErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> TlsConfigErrorKind {
        self.kind
    }
}

impl fmt::Debug for TlsConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TlsConfigError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for TlsConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "TLS configuration failed ({:?})", self.kind)
    }
}

impl Error for TlsConfigError {}

#[cfg(test)]
mod tests {
    use std::io;

    use rustls::pki_types::ServerName;
    use rustls::{ClientConnection, ServerConnection};

    use super::*;

    const SERVER_ID: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn generated_identity_builds_a_real_pinned_tls13_connection() {
        let identity = generate_tls_identity(SERVER_ID).expect("generate TLS identity");
        let pinned = PinnedServerCertificate::new(
            SERVER_ID,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pin certificate");
        let client_config = build_pinned_client_config(&pinned).expect("client config");
        let server_config =
            build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("server config");
        let server_name = ServerName::try_from(pinned.server_name().to_owned())
            .expect("valid stable server name");
        let mut client = ClientConnection::new(client_config, server_name).expect("client");
        let mut server = ServerConnection::new(server_config).expect("server");

        for _ in 0..16 {
            client_to_server(&mut client, &mut server).expect("client to server");
            server_to_client(&mut server, &mut client).expect("server to client");
            if !client.is_handshaking() && !server.is_handshaking() {
                break;
            }
        }
        assert!(!client.is_handshaking());
        assert!(!server.is_handshaking());
        assert_eq!(
            client.protocol_version(),
            Some(rustls::ProtocolVersion::TLSv1_3)
        );
        assert_eq!(client.alpn_protocol(), Some(ALPN_PROTOCOL));
    }

    #[test]
    fn a_different_certificate_cannot_reuse_the_pinned_fingerprint() {
        let trusted = generate_tls_identity(SERVER_ID).expect("trusted identity");
        let changed = generate_tls_identity(SERVER_ID).expect("changed identity");
        let error = match PinnedServerCertificate::new(
            SERVER_ID,
            changed.certificate_der().to_vec(),
            trusted.fingerprint().clone(),
        ) {
            Ok(_) => panic!("changed certificate must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), TlsConfigErrorKind::FingerprintMismatch);
    }

    #[test]
    fn standard_chain_success_does_not_substitute_for_the_exact_leaf_pin() {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, KeyUsagePurpose};
        let name = server_name(SERVER_ID).unwrap();
        let mut ca_params = CertificateParams::new(vec![name.clone()]).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        let ca_key = KeyPair::generate().unwrap();
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec![name.clone()])
            .unwrap()
            .signed_by(&leaf_key, &ca, &ca_key)
            .unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(ca.der().clone()).unwrap();
        let standard = WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::new(rustls::crypto::ring::default_provider()),
        )
        .build()
        .unwrap();
        let name = ServerName::try_from(name).unwrap();
        standard
            .verify_server_cert(leaf.der(), &[], &name, &[], UnixTime::now())
            .unwrap();
        let strict = ExactLeafVerifier {
            standard,
            certificate_der: ca.der().to_vec(),
        };
        assert!(matches!(
            strict.verify_server_cert(leaf.der(), &[], &name, &[], UnixTime::now()),
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure
            ))
        ));
        for config in [build_pinned_client_config, build_h2_pinned_client_config] {
            let pinned = PinnedServerCertificate::new(
                SERVER_ID,
                ca.der().to_vec(),
                ServerCertificateFingerprint::from_certificate(ca.der()),
            )
            .unwrap();
            let client_config = config(&pinned).unwrap();
            let mut server_config = ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone(), ca.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
            )
            .unwrap();
            server_config.alpn_protocols = client_config.alpn_protocols.clone();
            let mut client = ClientConnection::new(client_config, name.clone()).unwrap();
            let mut server = ServerConnection::new(Arc::new(server_config)).unwrap();
            client_to_server(&mut client, &mut server).unwrap();
            assert!(server_to_client(&mut server, &mut client).is_err());
        }
    }

    #[test]
    fn exact_leaf_still_requires_standard_name_and_certificate_validity() {
        let identity = generate_tls_identity(SERVER_ID).unwrap();
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(identity.certificate_der().to_vec()))
            .unwrap();
        let standard = WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::new(rustls::crypto::ring::default_provider()),
        )
        .build()
        .unwrap();
        let strict = ExactLeafVerifier {
            standard,
            certificate_der: identity.certificate_der().to_vec(),
        };
        let certificate = CertificateDer::from(identity.certificate_der().to_vec());
        let wrong_name = ServerName::try_from("different.yichen.local").unwrap();
        assert!(
            strict
                .verify_server_cert(&certificate, &[], &wrong_name, &[], UnixTime::now())
                .is_err()
        );
        let name = ServerName::try_from(identity.server_name().to_owned()).unwrap();
        assert!(
            strict
                .verify_server_cert(
                    &certificate,
                    &[],
                    &name,
                    &[],
                    UnixTime::since_unix_epoch(std::time::Duration::from_secs(1))
                )
                .is_err()
        );
    }

    #[test]
    fn persisted_material_reconstructs_the_same_tls_identity() {
        let generated = generate_tls_identity(SERVER_ID).expect("generated identity");
        let restored = tls_identity_from_material(
            SERVER_ID,
            generated.certificate_der().to_vec(),
            SecretBytes::from_bytes(generated.private_key_pkcs8_der().expose().to_vec())
                .expect("private key"),
        )
        .expect("restored identity");
        assert_eq!(restored.server_name(), generated.server_name());
        assert_eq!(restored.certificate_der(), generated.certificate_der());
        assert_eq!(restored.fingerprint(), generated.fingerprint());
    }

    fn client_to_server(
        left: &mut ClientConnection,
        right: &mut ServerConnection,
    ) -> io::Result<()> {
        let mut bytes = Vec::new();
        left.write_tls(&mut bytes)?;
        if !bytes.is_empty() {
            right.read_tls(&mut bytes.as_slice())?;
            right.process_new_packets().map_err(io::Error::other)?;
        }
        Ok(())
    }

    fn server_to_client(
        left: &mut ServerConnection,
        right: &mut ClientConnection,
    ) -> io::Result<()> {
        let mut bytes = Vec::new();
        left.write_tls(&mut bytes)?;
        if !bytes.is_empty() {
            right.read_tls(&mut bytes.as_slice())?;
            right.process_new_packets().map_err(io::Error::other)?;
        }
        Ok(())
    }
}

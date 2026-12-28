//! Who a computer is: a key made once, and known to the other side by the hash of its certificate.

use crate::{files, wire};
use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::{
    DigitallySignedStruct, DistinguishedName, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc, time::Duration};

/// The SHA-256 of a certificate, in hexadecimal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Id(pub String);

impl Id {
    pub fn of(certificate: &[u8]) -> Self {
        Self(hex(&Sha256::digest(certificate)))
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Serialize, Deserialize)]
struct Saved {
    certificate: String,
    key: String,
}

pub struct Identity {
    certificate: CertificateDer<'static>,
    key: PrivatePkcs8KeyDer<'static>,
}

/// Another computer that this one trusts.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Friend {
    pub name: String,
    pub id: Id,
    /// Where it was last.
    pub address: Option<std::net::SocketAddr>,
}

impl Identity {
    /// The identity in this folder. The first time, it is made.
    pub fn open(folder: &Path) -> Result<Self> {
        let path = folder.join("identity.json");
        if let Some(saved) = files::read::<Saved>(&path)? {
            return Ok(Self {
                certificate: BASE64_STANDARD.decode(saved.certificate)?.into(),
                key: BASE64_STANDARD.decode(saved.key)?.into(),
            });
        }
        let made = rcgen::generate_simple_self_signed(["winbench".to_owned()])?;
        let one = Self {
            certificate: made.cert.der().clone(),
            key: made.signing_key.serialize_der().into(),
        };
        let saved = Saved {
            certificate: BASE64_STANDARD.encode(&one.certificate),
            key: BASE64_STANDARD.encode(one.key.secret_pkcs8_der()),
        };
        files::write(&path, &saved)?;
        Ok(one)
    }

    pub fn id(&self) -> Id {
        Id::of(&self.certificate)
    }

    fn key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(self.key.clone_key())
    }

    /// For the agent. It lets every caller in as far as the handshake, and then looks at who called.
    pub fn server(&self) -> Result<quinn::ServerConfig> {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let mut tls = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(Arc::new(Pinned { provider, only: None }))
            .with_single_cert(vec![self.certificate.clone()], self.key())?;
        tls.alpn_protocols = vec![wire::PROTOCOL.to_vec()];
        let mut config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
        config.transport_config(transport()?);
        Ok(config)
    }

    /// For the controller. Only the agent with this id will do, or any while pairing.
    pub fn client(&self, only: Option<Id>) -> Result<quinn::ClientConfig> {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned { provider, only }))
            .with_client_auth_cert(vec![self.certificate.clone()], self.key())?;
        tls.alpn_protocols = vec![wire::PROTOCOL.to_vec()];
        let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
        config.transport_config(transport()?);
        Ok(config)
    }
}

fn transport() -> Result<Arc<quinn::TransportConfig>> {
    let mut transport = quinn::TransportConfig::default();
    transport
        .keep_alive_interval(Some(Duration::from_secs(4)))
        .max_idle_timeout(Some(Duration::from_secs(20).try_into()?))
        .stream_receive_window((8u32 << 20).into())
        .max_concurrent_bidi_streams(256u32.into())
        .max_concurrent_uni_streams(0u32.into());
    Ok(Arc::new(transport))
}

/// Who is on the other end. The handshake has proved that they hold the key.
pub fn caller(connection: &quinn::Connection) -> Result<Id> {
    let identity = connection.peer_identity().context("the other side has no certificate")?;
    let certificates = identity
        .downcast::<Vec<CertificateDer<'static>>>()
        .ok()
        .context("the other side's certificate is of an unknown kind")?;
    ensure!(certificates.len() == 1, "the other side must have one certificate");
    Ok(Id::of(certificates.first().context("no certificate")?))
}

/// Checks that the other side holds the key of its certificate. No authority signs these, so what
/// counts is which certificate it is: `only` that one, or, without it, the caller looks afterwards.
#[derive(Debug)]
struct Pinned {
    provider: Arc<CryptoProvider>,
    only: Option<Id>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match &self.only {
            Some(only) if *only != Id::of(certificate) => Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            )),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, certificate, signed, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, certificate, signed, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

impl ClientCertVerifier for Pinned {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        ServerCertVerifier::verify_tls12_signature(self, message, certificate, signed)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        ServerCertVerifier::verify_tls13_signature(self, message, certificate, signed)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ServerCertVerifier::supported_verify_schemes(self)
    }
}

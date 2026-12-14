//! TLS 1.3 with one pinned raw public key in each direction.
use anyhow::{Context, Result, ensure};
use p256::{
    PublicKey, SecretKey,
    elliptic_curve::{rand_core::OsRng, sec1::ToEncodedPoint},
    pkcs8::{EncodePrivateKey, EncodePublicKey},
};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureScheme,
    client::{
        AlwaysResolvesClientRawPublicKeys,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, verify_tls13_signature_with_raw_key},
    pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime},
    server::{
        AlwaysResolvesServerRawPublicKeys,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    sign::CertifiedKey,
};
use std::{fs, io::Write, path::Path, sync::Arc};
use tokio_rustls::{TlsAcceptor, TlsConnector};

pub fn identity(path: &Path) -> Result<SecretKey> {
    if !path.try_exists()? {
        let dir = path.parent().context("missing identity directory")?;
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&SecretKey::random(&mut OsRng).to_bytes())?;
        file.persist_noclobber(path)?;
    }
    let bytes: [u8; 32] = fs::read(path)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid identity length"))?;
    SecretKey::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid identity"))
}

pub fn display(key: PublicKey) -> String {
    hex::encode(key.to_encoded_point(true))
}

#[derive(Debug)]
pub struct Pair {
    local: Arc<CertifiedKey>,
    peer: SubjectPublicKeyInfoDer<'static>,
    provider: Arc<CryptoProvider>,
}

impl Pair {
    pub fn new(secret: &SecretKey, peer: PublicKey) -> Result<Self> {
        ensure!(
            secret.public_key() != peer,
            "use the other computer's public key"
        );
        let mut provider = oxitls_rustcrypto_provider::provider();
        provider
            .kx_groups
            .retain(|g| g.name() == rustls::NamedGroup::secp256r1);
        let private = secret
            .to_pkcs8_der()
            .map_err(|_| Error::General("invalid key".into()))?;
        let signing_key = provider.key_provider.load_private_key(
            rustls::pki_types::PrivatePkcs8KeyDer::from(private.as_bytes().to_vec()).into(),
        )?;
        let der = |key: PublicKey| {
            key.to_public_key_der()
                .map(|doc| doc.into_vec())
                .map_err(|_| Error::General("invalid public key".into()))
        };
        Ok(Self {
            local: Arc::new(CertifiedKey::new(
                vec![der(secret.public_key())?.into()],
                signing_key,
            )),
            peer: der(peer)?.into(),
            provider: Arc::new(provider),
        })
    }

    pub fn server(self) -> Result<TlsAcceptor> {
        let resolver = AlwaysResolvesServerRawPublicKeys::new(self.local.clone());
        let mut config = ServerConfig::builder_with_provider(self.provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(Arc::new(self))
            .with_cert_resolver(Arc::new(resolver));
        config.alpn_protocols = protocols();
        Ok(TlsAcceptor::from(Arc::new(config)))
    }

    pub fn client(self) -> Result<TlsConnector> {
        let resolver = AlwaysResolvesClientRawPublicKeys::new(self.local.clone());
        let mut config = ClientConfig::builder_with_provider(self.provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(self))
            .with_client_cert_resolver(Arc::new(resolver));
        config.alpn_protocols = protocols();
        Ok(TlsConnector::from(Arc::new(config)))
    }

    fn check(&self, key: &CertificateDer<'_>) -> Result<(), Error> {
        if key.as_ref() != self.peer.as_ref() {
            return Err(CertificateError::UnknownIssuer.into());
        }
        Ok(())
    }
}

pub const PROTOCOL: &[u8] = b"unified-input/5";
pub const DISPLAYS: &[u8] = b"unified-input/4";
pub const LEGACY: &[u8] = b"unified-input/3";

fn protocols() -> Vec<Vec<u8>> {
    vec![PROTOCOL.to_vec(), DISPLAYS.to_vec(), LEGACY.to_vec()]
}

// Rustls requires the same proof-of-possession methods for both roles.
macro_rules! signatures {
    () => {
        fn requires_raw_public_keys(&self) -> bool {
            true
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ECDSA_NISTP256_SHA256]
        }
        fn verify_tls13_signature(
            &self,
            message: &[u8],
            _: &CertificateDer<'_>,
            sig: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            verify_tls13_signature_with_raw_key(
                message,
                &self.peer,
                sig,
                &self.provider.signature_verification_algorithms,
            )
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Err(Error::General("TLS 1.3 required".into()))
        }
    };
}

impl ServerCertVerifier for Pair {
    fn verify_server_cert(
        &self,
        key: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(key)?;
        Ok(ServerCertVerified::assertion())
    }
    signatures!();
}

impl ClientCertVerifier for Pair {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        key: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(key)?;
        Ok(ClientCertVerified::assertion())
    }
    signatures!();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_is_private_and_stable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("greendale/identity");
        let key = identity(&path).unwrap().public_key();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(key, identity(&path).unwrap().public_key());
        fs::write(&path, b"invalid").unwrap();
        assert!(identity(&path).is_err());
        assert_eq!(fs::read(path).unwrap(), b"invalid");
    }

    #[tokio::test]
    async fn only_the_paired_keys_can_connect() {
        let troy = SecretKey::random(&mut OsRng);
        let abed = SecretKey::random(&mut OsRng);
        let britta = SecretKey::random(&mut OsRng);
        for (server, client) in [(&troy, &abed), (&britta, &abed), (&troy, &britta)] {
            let accept = Pair::new(server, abed.public_key())
                .unwrap()
                .server()
                .unwrap();
            let connect = Pair::new(client, troy.public_key())
                .unwrap()
                .client()
                .unwrap();
            let (a, b) = tokio::io::duplex(16384);
            let (s, c) = tokio::join!(
                accept.accept(a),
                connect.connect("greendale".try_into().unwrap(), b)
            );
            if server == &troy && client == &abed {
                assert_eq!(s.unwrap().get_ref().1.alpn_protocol(), Some(PROTOCOL));
                assert_eq!(c.unwrap().get_ref().1.alpn_protocol(), Some(PROTOCOL));
            } else {
                assert!(s.is_err());
                if server == &britta {
                    assert!(c.is_err());
                }
            }
        }
    }
}

//! SQL Server's TLS transport with native or explicitly supplied trust roots.
//! Clients that explicitly opt out of chain verification must still verify
//! the server's proof of possession of its handshake key.
use crate::{
    client::{config::Config, TrustConfig},
    Error,
};
use futures_util::io::{AsyncRead, AsyncWrite};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio_rustls::{
    rustls::{
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        crypto::{
            aws_lc_rs, verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms,
        },
        pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName, UnixTime},
        ClientConfig, DigitallySignedStruct, Error as RustlsError, RootCertStore, SignatureScheme,
    },
    TlsConnector,
};
use tokio_util::compat::{Compat, FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
use tracing::{event, Level};

impl From<RustlsError> for Error {
    fn from(error: RustlsError) -> Self {
        Self::Tls(error.to_string())
    }
}

pub(crate) struct TlsStream<S: AsyncRead + AsyncWrite + Unpin + Send>(
    Compat<tokio_rustls::client::TlsStream<Compat<S>>>,
);

#[derive(Debug)]
struct ExplicitTrust(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for ExplicitTrust {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(message, cert, signature, &self.0)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(message, cert, signature, &self.0)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

const MAX_PEM_BYTES: u64 = 4 * 1024 * 1024;
fn read_certificate_file(path: &Path) -> crate::Result<Vec<u8>> {
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::Tls(
            "Expected a regular certificate or key file".into(),
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_PEM_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PEM_BYTES {
        return Err(Error::Tls(
            "Certificate or private key file exceeds 4 MiB".into(),
        ));
    }
    Ok(bytes)
}

fn pem_chain(bytes: &[u8]) -> crate::Result<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_slice_iter(bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| Error::Tls("Invalid PEM certificate".into()))?;
    if certs.is_empty() {
        return Err(Error::Tls("No PEM certificate found".into()));
    }
    Ok(certs)
}

fn trust_roots(path: &Path) -> crate::Result<RootCertStore> {
    let bytes = read_certificate_file(path)?;
    let mut roots = RootCertStore::empty();
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("pem" | "crt") => {
            for cert in pem_chain(&bytes)? {
                roots.add(cert)?;
            }
        }
        Some("der") => roots.add(CertificateDer::from(bytes))?,
        _ => {
            return Err(Error::Tls(
                "Choose a PEM, CRT or DER certificate file".into(),
            ))
        }
    }
    Ok(roots)
}

fn client_config(config: &Config) -> crate::Result<ClientConfig> {
    let provider = aws_lc_rs::default_provider();
    let algorithms = provider.signature_verification_algorithms;
    let builder = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?;
    let builder = match &config.trust {
        TrustConfig::CaCertificateLocation(path) => {
            builder.with_root_certificates(trust_roots(path)?)
        }
        TrustConfig::TrustAll => {
            event!(
                Level::WARN,
                "SQL Server certificate validation explicitly disabled"
            );
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(ExplicitTrust(algorithms)))
        }
        TrustConfig::Default => {
            let native = rustls_native_certs::load_native_certs();
            let mut roots = RootCertStore::empty();
            let (valid, invalid) = roots.add_parsable_certificates(native.certs);
            if valid == 0 {
                return Err(Error::Tls("No valid native CA certificates found".into()));
            }
            event!(
                Level::TRACE,
                valid,
                invalid,
                "Loaded native CA certificates"
            );
            builder.with_root_certificates(roots)
        }
    };
    let Some((cert_path, key_path)) = &config.client_identity else {
        return Ok(builder.with_no_client_auth());
    };
    let certificates = pem_chain(&read_certificate_file(cert_path)?)?;
    let mut bytes = read_certificate_file(key_path)?;
    let private_key = PrivateKeyDer::from_pem_slice(&bytes);
    bytes.fill(0);
    let key = private_key.map_err(|_| {
        Error::Tls("Expected an unencrypted PKCS#8, RSA or EC PEM private key".into())
    })?;
    Ok(builder.with_client_auth_cert(certificates, key)?)
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> TlsStream<S> {
    pub(super) async fn new(config: &Config, stream: S) -> crate::Result<Self> {
        let name = ServerName::try_from(config.get_host().to_owned())
            .map_err(|_| Error::Tls("Invalid SQL Server TLS host".into()))?;
        let connector = TlsConnector::from(Arc::new(client_config(config)?));
        let tls_stream = connector.connect(name, stream.compat()).await?;
        Ok(Self(tls_stream.compat()))
    }

    pub(crate) fn get_mut(&mut self) -> &mut S {
        self.0.get_mut().get_mut().0.get_mut()
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> AsyncRead for TlsStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let inner = Pin::get_mut(self);
        Pin::new(&mut inner.0).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> AsyncWrite for TlsStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let inner = Pin::get_mut(self);
        Pin::new(&mut inner.0).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let inner = Pin::get_mut(self);
        Pin::new(&mut inner.0).poll_flush(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let inner = Pin::get_mut(self);
        Pin::new(&mut inner.0).poll_close(cx)
    }
}

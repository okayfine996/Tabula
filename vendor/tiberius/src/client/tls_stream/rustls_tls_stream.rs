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
        CertificateError, ClientConfig, DigitallySignedStruct, Error as RustlsError, RootCertStore, SignatureScheme,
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

/// The certificate that SQL Server generates for itself is X.509 version 1. webpki refuses it
/// before it looks at the key, so find the key here and check the signature with it.
fn verify_with_legacy_certificate(
    algorithms: &WebPkiSupportedAlgorithms,
    message: &[u8],
    cert: &[u8],
    signature: &DigitallySignedStruct,
) -> Option<Result<HandshakeSignatureValid, RustlsError>> {
    let (algorithm, key) = legacy_public_key(cert)?;
    let verified = algorithms
        .mapping
        .iter()
        .filter(|(scheme, _)| *scheme == signature.scheme)
        .flat_map(|(_, candidates)| candidates.iter())
        .filter(|candidate| candidate.public_key_alg_id().as_ref() == algorithm)
        .any(|candidate| {
            candidate
                .verify_signature(key, message, signature.signature())
                .is_ok()
        });
    Some(if verified {
        Ok(HandshakeSignatureValid::assertion())
    } else {
        Err(RustlsError::InvalidCertificate(
            CertificateError::BadSignature,
        ))
    })
}

/// Splits one DER element into its tag, its content and what follows it.
fn der(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if !(1..=3).contains(&count) {
            return None;
        }
        let bytes = rest.get(..count)?;
        let len = bytes
            .iter()
            .fold(0usize, |len, byte| (len << 8) | usize::from(*byte));
        (len, &rest[count..])
    };
    Some((tag, rest.get(..len)?, rest.get(len..)?))
}

/// The key algorithm and the key of a certificate without a version field, which means version 1.
fn legacy_public_key(cert: &[u8]) -> Option<(&[u8], &[u8])> {
    const SEQUENCE: u8 = 0x30;
    let sequence = |input| der(input).filter(|(tag, ..)| *tag == SEQUENCE);
    let (_, cert, _) = sequence(cert)?;
    let (_, body, _) = sequence(cert)?;
    // A later version starts with an explicit [0] tag instead of the serial number.
    let (_, _, mut rest) = der(body).filter(|(tag, ..)| *tag == 0x02)?;
    for _ in ["signature", "issuer", "validity", "subject"] {
        (_, _, rest) = sequence(rest)?;
    }
    let (_, key_info, _) = sequence(rest)?;
    let (_, algorithm, rest) = sequence(key_info)?;
    let (_, bits, _) = der(rest).filter(|(tag, ..)| *tag == 0x03)?;
    // The first byte counts the unused bits at the end.
    let key = bits.strip_prefix(&[0])?;
    Some((algorithm, key))
}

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
        verify_with_legacy_certificate(&self.0, message, cert, signature)
            .unwrap_or_else(|| verify_tls12_signature(message, cert, signature, &self.0))
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_with_legacy_certificate(&self.0, message, cert, signature)
            .unwrap_or_else(|| verify_tls13_signature(message, cert, signature, &self.0))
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

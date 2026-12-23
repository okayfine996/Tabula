//! Local TCP forwarder tunneling database traffic over an HTTP/HTTPS `CONNECT`
//! endpoint with optional Basic/Bearer authentication and custom CA verification.
use std::{fmt, net::SocketAddr, str, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject as _};
use secrecy::{ExposeSecret, SecretString};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::TlsConnector;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::warn;

use crate::{
    config::http_tunnel::{HttpTunnelConfig, TunnelAuth},
    i18n::{tf, tr},
    local_file::read_pem,
};

const MAX_CHANNELS: usize = 32;
const MAX_RESPONSE_BYTES: usize = 8192;
const MAX_HOST_BYTES: usize = 255;

/// Local loopback forwarder bridging raw TCP drivers through an HTTP/HTTPS tunnel.
pub(crate) struct HttpTunnel {
    local_addr: SocketAddr,
    _close: DropGuard,
}

impl fmt::Debug for HttpTunnel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpTunnel")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

/// Custom certificate verifier used only when the user explicitly opts into
/// `insecure_skip_verify` on an `https://` HTTP tunnel profile.
#[derive(Debug)]
struct NoVerify {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

enum TunnelStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl TunnelStream {
    async fn bridge(&mut self, inbound: &mut TcpStream) -> std::io::Result<()> {
        match self {
            Self::Plain(stream) => {
                let _ = copy_bidirectional(inbound, stream).await?;
            }
            Self::Tls(stream) => {
                let _ = copy_bidirectional(inbound, stream.as_mut()).await?;
            }
        }
        Ok(())
    }
}

async fn build_tls_connector(config: &HttpTunnelConfig) -> Result<TlsConnector> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let client_config = if config.insecure_skip_verify {
        ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .context(tr("初始化 TLS 协议版本失败"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify { provider }))
            .with_no_client_auth()
    } else {
        let mut roots = RootCertStore::empty();
        if let Some(ca_path) = &config.ca_cert {
            let pem = read_pem(ca_path)
                .await
                .context(tr("无法读取 HTTP 隧道 CA 证书"))?;
            let mut loaded = 0usize;
            for cert in CertificateDer::pem_slice_iter(&pem) {
                let cert = cert.context(tr("解析 HTTP 隧道 CA 证书失败"))?;
                roots.add(cert).context(tr("添加 HTTP 隧道 CA 证书失败"))?;
                loaded += 1;
            }
            ensure!(loaded > 0, tr("HTTP 隧道 CA 证书文件中没有有效证书"));
        } else {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context(tr("初始化 TLS 协议版本失败"))?
            .with_root_certificates(roots)
            .with_no_client_auth()
    };
    Ok(TlsConnector::from(Arc::new(client_config)))
}

impl HttpTunnel {
    /// Return the local loopback address accepting connections for the tunneled target.
    pub(crate) fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Open a local forwarder bridging TCP connections through `config` to `db_host:db_port`.
    ///
    /// # Errors
    /// Returns an error if the tunnel URL/auth is invalid, TLS setup fails, the initial
    /// `CONNECT` probe fails, or binding the loopback listener fails.
    pub(crate) async fn open(
        config: &HttpTunnelConfig,
        secret: Option<&SecretString>,
        db_host: &str,
        db_port: u16,
        io_timeout: Duration,
    ) -> Result<Self> {
        let parsed = config.check()?;
        ensure!(db_port != 0, tr("目标端口无效"));
        ensure!(
            (1..=MAX_HOST_BYTES).contains(&db_host.len())
                && !db_host.chars().any(|c| c.is_control() || c.is_whitespace()),
            tr("目标主机名无效")
        );
        let tunnel_host = parsed
            .host_str()
            .context(tr("HTTP 隧道缺少主机名"))?
            .trim_matches(|c| c == '[' || c == ']')
            .to_owned();
        let is_tls = parsed.scheme() == "https";
        let tunnel_port = parsed
            .port_or_known_default()
            .context(tr("HTTP 隧道端口无效"))?;
        let tls = if is_tls {
            Some(build_tls_connector(config).await?)
        } else {
            None
        };

        // Eagerly probe one tunnel connection so bad URLs or credentials fail fast.
        let probe = open_tunnel_stream(
            &tunnel_host,
            tunnel_port,
            tls.as_ref(),
            config.auth,
            config.username.as_deref(),
            secret.map(ExposeSecret::expose_secret),
            db_host,
            db_port,
            io_timeout,
        )
        .await?;
        drop(probe);

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .context(tr("绑定本地 HTTP 隧道端口失败"))?;
        let local_addr = listener.local_addr()?;
        let cancel = CancellationToken::new();
        let close = cancel.clone().drop_guard();
        let auth = config.auth;
        let username = config.username.clone();
        let secret = secret.cloned();
        let db_host = db_host.to_owned();
        let slots = Arc::new(Semaphore::new(MAX_CHANNELS));

        tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
                    accepted = listener.accept() => {
                        let Ok((mut inbound, _)) = accepted else {
                            break;
                        };
                        let Ok(permit) = slots.clone().try_acquire_owned() else {
                            continue;
                        };
                        let tunnel_host = tunnel_host.clone();
                        let tls = tls.clone();
                        let username = username.clone();
                        let secret = secret.clone();
                        let db_host = db_host.clone();
                        let stop = cancel.clone();
                        tasks.spawn(async move {
                            let _permit = permit;
                            let result = stop.run_until_cancelled(async {
                                let mut outbound = open_tunnel_stream(
                                    &tunnel_host,
                                    tunnel_port,
                                    tls.as_ref(),
                                    auth,
                                    username.as_deref(),
                                    secret.as_ref().map(ExposeSecret::expose_secret),
                                    &db_host,
                                    db_port,
                                    io_timeout,
                                )
                                .await?;
                                outbound.bridge(&mut inbound).await?;
                                Ok::<(), anyhow::Error>(())
                            }).await;
                            if let Some(Err(error)) = result {
                                warn!(error = %error, "HTTP tunnel stream closed");
                            }
                        });
                    }
                }
            }
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
        });

        Ok(Self {
            local_addr,
            _close: close,
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn open_tunnel_stream(
    tunnel_host: &str,
    tunnel_port: u16,
    tls: Option<&TlsConnector>,
    auth: TunnelAuth,
    username: Option<&str>,
    secret: Option<&str>,
    db_host: &str,
    db_port: u16,
    io_timeout: Duration,
) -> Result<TunnelStream> {
    let tcp = timeout(io_timeout, TcpStream::connect((tunnel_host, tunnel_port)))
        .await
        .context(tr("连接 HTTP 隧道服务器超时"))?
        .context(tr("无法连接 HTTP 隧道服务器"))?;
    let mut stream = if let Some(connector) = tls {
        let server_name = ServerName::try_from(tunnel_host.to_owned())
            .map_err(|_| anyhow::anyhow!(tr("HTTP 隧道 TLS 主机名无效")))?;
        let tls_stream = timeout(io_timeout, connector.connect(server_name, tcp))
            .await
            .context(tr("HTTP 隧道 TLS 握手超时"))?
            .context(tr("HTTP 隧道 TLS 握手失败"))?;
        TunnelStream::Tls(Box::new(tls_stream))
    } else {
        TunnelStream::Plain(tcp)
    };
    let authority = if db_host.contains(':') && !db_host.starts_with('[') {
        format!("[{db_host}]:{db_port}")
    } else {
        format!("{db_host}:{db_port}")
    };
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    match auth {
        TunnelAuth::None => {}
        TunnelAuth::Basic => {
            let user = username.unwrap_or_default();
            let pass = secret.unwrap_or_default();
            ensure!(!pass.chars().any(char::is_control), tr("HTTP 隧道密码无效"));
            let token = STANDARD.encode(format!("{user}:{pass}"));
            request.push_str(&format!("Authorization: Basic {token}\r\n"));
        }
        TunnelAuth::Bearer => {
            let token = secret.unwrap_or_default();
            ensure!(
                !token.is_empty() && !token.chars().any(char::is_control),
                tr("HTTP 隧道 Bearer Token 无效")
            );
            request.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
    }
    request.push_str("Connection: Keep-Alive\r\n\r\n");
    match &mut stream {
        TunnelStream::Plain(io) => send_connect(io, &request, io_timeout).await?,
        TunnelStream::Tls(io) => send_connect(io.as_mut(), &request, io_timeout).await?,
    }
    Ok(stream)
}

async fn send_connect<S>(stream: &mut S, request: &str, io_timeout: Duration) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    timeout(io_timeout, stream.write_all(request.as_bytes()))
        .await
        .context(tr("发送 HTTP 隧道 CONNECT 请求超时"))?
        .context(tr("发送 HTTP 隧道 CONNECT 请求失败"))?;

    let mut buf = Vec::with_capacity(256);
    let mut byte = [0_u8; 1];
    timeout(io_timeout, async {
        loop {
            let n = stream.read(&mut byte).await?;
            if n == 0 {
                bail!(tr("HTTP 隧道服务器提前关闭连接"));
            }
            buf.push(byte[0]);
            if buf.ends_with(b"\r\n\r\n") {
                break;
            }
            ensure!(buf.len() <= MAX_RESPONSE_BYTES, tr("HTTP 隧道响应头过长"));
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context(tr("读取 HTTP 隧道响应超时"))??;

    let text = str::from_utf8(&buf).context(tr("HTTP 隧道响应不是有效 UTF-8"))?;
    let status = text.lines().next().context(tr("HTTP 隧道响应缺少状态行"))?;
    let code = status.split_whitespace().nth(1).unwrap_or_default();
    ensure!(
        code == "200",
        tf!(
            "HTTP 隧道拒绝连接（状态码 {code}）",
            "The HTTP tunnel refused the connection (status {code})"
        )
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use anyhow::Result;
    use secrecy::SecretString;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    use super::{HttpTunnel, build_tls_connector};
    use crate::config::http_tunnel::{HttpTunnelConfig, TunnelAuth};

    #[tokio::test]
    async fn test_should_read_the_ca_certificate_of_a_tunnel() -> Result<()> {
        let certs = concat!(env!("CARGO_MANIFEST_DIR"), "/vendor/tiberius/docker/certs");
        let tunnel = |file: &str| {
            HttpTunnelConfig::builder()
                .url("https://proxy.internal:443".to_owned())
                .ca_cert(Some(format!("{certs}/{file}")))
                .build()
        };
        build_tls_connector(&tunnel("customCA.crt")).await?;
        assert!(build_tls_connector(&tunnel("README.md")).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_should_forward_traffic_through_mock_http_tunnel_with_bearer_auth() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await?;
                let mut buf = [0_u8; 1024];
                let n = socket.read(&mut buf).await?;
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(req.starts_with("CONNECT db.internal:3306 HTTP/1.1\r\n"));
                assert!(req.contains("Authorization: Bearer secret-token\r\n"));
                socket
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await?;
                let mut echo = [0_u8; 5];
                if socket.read_exact(&mut echo).await.is_ok() {
                    let _ = socket.write_all(&echo).await;
                }
            }
            Ok::<(), anyhow::Error>(())
        });

        let cfg = HttpTunnelConfig::builder()
            .url(format!("http://127.0.0.1:{port}"))
            .auth(TunnelAuth::Bearer)
            .build();
        let tunnel = HttpTunnel::open(
            &cfg,
            Some(&SecretString::from("secret-token".to_owned())),
            "db.internal",
            3306,
            Duration::from_secs(2),
        )
        .await?;
        let mut client = TcpStream::connect(tunnel.local_addr()).await?;
        client.write_all(b"hello").await?;
        let mut reply = [0_u8; 5];
        client.read_exact(&mut reply).await?;
        assert_eq!(&reply, b"hello");
        server.await??;
        Ok(())
    }
}

//! Pure-Rust outbound proxy transport supporting HTTP CONNECT and SOCKS5
//! (RFC 1928 + RFC 1929 username/password auth) with bounded concurrency.
use std::{fmt, net::SocketAddr, str, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{ClientBuilder, Proxy};
use secrecy::{ExposeSecret, SecretString};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::warn;

use crate::{
    config::proxy::{ProxyConfig, ProxyKind},
    i18n::{tf, tr},
};

const MAX_CHANNELS: usize = 32;
const MAX_RESPONSE_BYTES: usize = 8192;
const MAX_HOST_BYTES: usize = 255;

/// Local TCP forwarder tunneling each accepted loopback connection through a proxy.
pub(crate) struct ProxyForwarder {
    local_addr: SocketAddr,
    _close: DropGuard,
}

impl fmt::Debug for ProxyForwarder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyForwarder")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl ProxyForwarder {
    /// Return the bound loopback address accepting local TCP connections.
    pub(crate) fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Start a loopback forwarder routing traffic to `target_host:target_port` via `proxy`.
    ///
    /// # Errors
    /// Returns an error if the proxy config or target host is invalid, or if binding fails.
    pub(crate) async fn open(
        proxy: &ProxyConfig,
        password: Option<&SecretString>,
        target_host: &str,
        target_port: u16,
        io_timeout: Duration,
    ) -> Result<Self> {
        proxy.check()?;
        validate_target(target_host, target_port)?;
        // Probe one connection eagerly so bad credentials or unreachable proxies fail fast.
        let probe =
            connect_via_proxy(proxy, password, target_host, target_port, io_timeout).await?;
        drop(probe);

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .context(tr("绑定本地代理转发端口失败"))?;
        let local_addr = listener.local_addr()?;
        let cancel = CancellationToken::new();
        let close = cancel.clone().drop_guard();
        let proxy = proxy.clone();
        let password = password.cloned();
        let target_host = target_host.to_owned();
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
                        let proxy = proxy.clone();
                        let password = password.clone();
                        let host = target_host.clone();
                        let stop = cancel.clone();
                        tasks.spawn(async move {
                            let _permit = permit;
                            let result = stop.run_until_cancelled(async {
                                let mut outbound = connect_via_proxy(
                                    &proxy,
                                    password.as_ref(),
                                    &host,
                                    target_port,
                                    io_timeout,
                                ).await?;
                                let _ = copy_bidirectional(&mut inbound, &mut outbound).await?;
                                Ok::<(), anyhow::Error>(())
                            }).await;
                            if let Some(Err(error)) = result {
                                warn!(error = %error, "proxy forwarding stream closed");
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

/// Sends the requests of an HTTP driver through `forward`, a local address that leads to `host`,
/// or else through the HTTP proxy of the connection.
///
/// # Errors
///
/// If the settings of the proxy are invalid.
pub(crate) fn route_http(
    builder: ClientBuilder,
    host: &str,
    forward: Option<SocketAddr>,
    proxy: Option<&ProxyConfig>,
    password: Option<&SecretString>,
) -> Result<ClientBuilder> {
    Ok(match (forward, proxy) {
        // The proxy of the system would take the request before it reaches the forwarder.
        (Some(address), _) => builder.no_proxy().resolve(host, address),
        (None, Some(proxy)) if proxy.kind == ProxyKind::Http => {
            builder.proxy(reqwest_http_proxy(proxy, password)?)
        }
        (None, _) => builder,
    })
}

/// Build a `reqwest::Proxy` for HTTP-based drivers.
///
/// For SOCKS5 proxies, callers should pass the loopback `http://127.0.0.1:<port>`
/// address from a forwarder or use `Proxy::all` with `http://` scheme since the
/// `reqwest` `socks` feature is not enabled.
///
/// # Errors
/// Returns an error if the proxy config or URL is invalid.
fn reqwest_http_proxy(proxy: &ProxyConfig, password: Option<&SecretString>) -> Result<Proxy> {
    proxy.check()?;
    ensure!(
        proxy.kind == ProxyKind::Http,
        tr("HTTP 客户端直连代理仅支持 HTTP 代理，SOCKS5 请使用本地转发器")
    );
    let host = format_host_authority(&proxy.host);
    let url = format!("http://{host}:{}", proxy.port.get());
    let mut builder = Proxy::all(&url).context(tr("构建 HTTP 代理配置失败"))?;
    if let Some(username) = proxy.username.as_deref().filter(|u| !u.is_empty()) {
        let secret = password.map_or("", ExposeSecret::expose_secret);
        builder = builder.basic_auth(username, secret);
    }
    Ok(builder)
}

/// Open a single TCP stream to `target_host:target_port` via an HTTP CONNECT or SOCKS5 proxy.
///
/// # Errors
/// Returns an error on invalid input, connection timeout, proxy auth failure, or tunnel rejection.
pub(crate) async fn connect_via_proxy(
    proxy: &ProxyConfig,
    password: Option<&SecretString>,
    target_host: &str,
    target_port: u16,
    io_timeout: Duration,
) -> Result<TcpStream> {
    proxy.check()?;
    validate_target(target_host, target_port)?;
    let mut stream = timeout(
        io_timeout,
        TcpStream::connect((proxy.host.as_str(), proxy.port.get())),
    )
    .await
    .context(tr("连接代理服务器超时"))?
    .context(tr("无法连接代理服务器"))?;
    match proxy.kind {
        ProxyKind::Http => {
            handshake_http_connect(
                &mut stream,
                proxy.username.as_deref(),
                password.map(ExposeSecret::expose_secret),
                target_host,
                target_port,
                io_timeout,
            )
            .await?;
        }
        ProxyKind::Socks5 => {
            handshake_socks5(
                &mut stream,
                proxy.username.as_deref(),
                password.map(ExposeSecret::expose_secret),
                target_host,
                target_port,
                io_timeout,
            )
            .await?;
        }
    }
    Ok(stream)
}

fn validate_target(host: &str, port: u16) -> Result<()> {
    ensure!(port != 0, tr("目标端口无效"));
    ensure!(
        (1..=MAX_HOST_BYTES).contains(&host.len())
            && !host.chars().any(|c| c.is_control() || c.is_whitespace()),
        tr("目标主机名无效")
    );
    Ok(())
}

fn format_host_authority(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

async fn handshake_http_connect(
    stream: &mut TcpStream,
    username: Option<&str>,
    password: Option<&str>,
    target_host: &str,
    target_port: u16,
    io_timeout: Duration,
) -> Result<()> {
    let authority = format!("{}:{target_port}", format_host_authority(target_host));
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(user) = username.filter(|u| !u.is_empty()) {
        ensure!(
            !user.chars().any(char::is_control) && !user.contains(':'),
            tr("代理用户名无效")
        );
        let secret = password.unwrap_or_default();
        ensure!(!secret.chars().any(char::is_control), tr("代理密码无效"));
        let encoded = STANDARD.encode(format!("{user}:{secret}"));
        request.push_str(&format!("Proxy-Authorization: Basic {encoded}\r\n"));
    }
    request.push_str("Proxy-Connection: Keep-Alive\r\n\r\n");

    timeout(io_timeout, stream.write_all(request.as_bytes()))
        .await
        .context(tr("发送 HTTP CONNECT 请求超时"))?
        .context(tr("发送 HTTP CONNECT 请求失败"))?;

    let status_line = read_http_headers(stream, io_timeout).await?;
    let mut parts = status_line.split_whitespace();
    let _version = parts.next().unwrap_or_default();
    let code = parts.next().unwrap_or_default();
    ensure!(
        code == "200",
        tf!(
            "HTTP 代理拒绝连接（状态码 {code}）",
            "The HTTP proxy refused the connection (status {code})"
        )
    );
    Ok(())
}

async fn read_http_headers(stream: &mut TcpStream, io_timeout: Duration) -> Result<String> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0_u8; 1];
    timeout(io_timeout, async {
        loop {
            let n = stream.read(&mut byte).await?;
            if n == 0 {
                bail!(tr("代理服务器提前关闭连接"));
            }
            buf.push(byte[0]);
            if buf.ends_with(b"\r\n\r\n") {
                break;
            }
            ensure!(buf.len() <= MAX_RESPONSE_BYTES, tr("代理响应头过长"));
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context(tr("读取 HTTP 代理响应超时"))??;

    let text = str::from_utf8(&buf).context(tr("代理响应不是有效 UTF-8"))?;
    let status = text.lines().next().context(tr("代理响应缺少状态行"))?;
    Ok(status.to_owned())
}

async fn handshake_socks5(
    stream: &mut TcpStream,
    username: Option<&str>,
    password: Option<&str>,
    target_host: &str,
    target_port: u16,
    io_timeout: Duration,
) -> Result<()> {
    let use_auth = username.is_some_and(|u| !u.is_empty());
    let greeting: &[u8] = if use_auth {
        &[0x05, 0x02, 0x00, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    timeout(io_timeout, async {
        stream.write_all(greeting).await?;
        let mut choice = [0_u8; 2];
        stream.read_exact(&mut choice).await?;
        ensure!(choice[0] == 0x05, tr("代理不是有效的 SOCKS5 服务"));
        match choice[1] {
            0x00 => {}
            0x02 => {
                let user = username.unwrap_or_default().as_bytes();
                let pass = password.unwrap_or_default().as_bytes();
                ensure!(
                    user.len() <= 255 && pass.len() <= 255,
                    tr("SOCKS5 用户名或密码超过 255 字节")
                );
                let mut auth_req = Vec::with_capacity(3 + user.len() + pass.len());
                auth_req.push(0x01);
                auth_req.push(u8::try_from(user.len()).context(tr("SOCKS5 用户名过长"))?);
                auth_req.extend_from_slice(user);
                auth_req.push(u8::try_from(pass.len()).context(tr("SOCKS5 密码过长"))?);
                auth_req.extend_from_slice(pass);
                stream.write_all(&auth_req).await?;
                let mut auth_resp = [0_u8; 2];
                stream.read_exact(&mut auth_resp).await?;
                ensure!(
                    auth_resp[0] == 0x01 && auth_resp[1] == 0x00,
                    tr("SOCKS5 认证失败")
                );
            }
            0xff => bail!(tr("SOCKS5 代理没有可接受的认证方式")),
            other => bail!(tf!(
                "SOCKS5 代理返回未知认证方式 {other}",
                "The SOCKS5 proxy returned unknown authentication method {other}"
            )),
        }

        let mut req = Vec::with_capacity(7 + target_host.len());
        req.extend_from_slice(&[0x05, 0x01, 0x00]);
        if let Ok(ip) = target_host.parse::<std::net::IpAddr>() {
            match ip {
                std::net::IpAddr::V4(v4) => {
                    req.push(0x01);
                    req.extend_from_slice(&v4.octets());
                }
                std::net::IpAddr::V6(v6) => {
                    req.push(0x04);
                    req.extend_from_slice(&v6.octets());
                }
            }
        } else {
            let host_bytes = target_host.as_bytes();
            let len = u8::try_from(host_bytes.len()).context(tr("目标主机名超过 255 字节"))?;
            req.push(0x03);
            req.push(len);
            req.extend_from_slice(host_bytes);
        }
        req.extend_from_slice(&target_port.to_be_bytes());
        stream.write_all(&req).await?;

        let mut hdr = [0_u8; 4];
        stream.read_exact(&mut hdr).await?;
        ensure!(hdr[0] == 0x05, tr("SOCKS5 响应版本无效"));
        ensure!(
            hdr[1] == 0x00,
            tf!(
                "SOCKS5 连接目标失败（错误码 {}）",
                "SOCKS5 could not connect to the target (error {})",
                hdr[1]
            )
        );
        match hdr[3] {
            0x01 => {
                let mut skip = [0_u8; 6];
                stream.read_exact(&mut skip).await?;
            }
            0x03 => {
                let mut len = [0_u8; 1];
                stream.read_exact(&mut len).await?;
                let mut skip = vec![0_u8; usize::from(len[0]) + 2];
                stream.read_exact(&mut skip).await?;
            }
            0x04 => {
                let mut skip = [0_u8; 18];
                stream.read_exact(&mut skip).await?;
            }
            other => bail!(tf!(
                "SOCKS5 返回未知地址类型 {other}",
                "SOCKS5 returned unknown address type {other}"
            )),
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context(tr("SOCKS5 握手超时"))?
}

#[cfg(test)]
mod tests {
    use std::{num::NonZeroU16, time::Duration};

    use anyhow::{Context, Result};
    use secrecy::SecretString;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::{ProxyForwarder, connect_via_proxy};
    use crate::config::proxy::{ProxyConfig, ProxyKind};

    #[tokio::test]
    async fn test_should_tunnel_via_mock_http_connect_proxy_with_auth() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            let mut buf = [0_u8; 1024];
            let n = socket.read(&mut buf).await?;
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("CONNECT db.internal:5432 HTTP/1.1\r\n"));
            assert!(req.contains("Proxy-Authorization: Basic YWxpY2U6c2VjcmV0\r\n"));
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await?;
            let mut echo = [0_u8; 4];
            socket.read_exact(&mut echo).await?;
            socket.write_all(&echo).await?;
            Ok::<(), anyhow::Error>(())
        });

        let proxy = ProxyConfig::builder()
            .kind(ProxyKind::Http)
            .host("127.0.0.1".into())
            .port(NonZeroU16::new(addr.port()).context("port")?)
            .username(Some("alice".into()))
            .build();
        let mut stream = connect_via_proxy(
            &proxy,
            Some(&SecretString::from("secret".to_owned())),
            "db.internal",
            5432,
            Duration::from_secs(2),
        )
        .await?;
        stream.write_all(b"ping").await?;
        let mut reply = [0_u8; 4];
        stream.read_exact(&mut reply).await?;
        assert_eq!(&reply, b"ping");
        server.await??;
        Ok(())
    }

    #[tokio::test]
    async fn test_should_tunnel_via_mock_socks5_proxy_with_rfc1929_auth() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            let mut g = [0_u8; 4];
            socket.read_exact(&mut g).await?;
            assert_eq!(g, [0x05, 0x02, 0x00, 0x02]);
            socket.write_all(&[0x05, 0x02]).await?;

            let mut u = [0_u8; 2];
            socket.read_exact(&mut u).await?;
            let mut user = vec![0_u8; usize::from(u[1])];
            socket.read_exact(&mut user).await?;
            let mut p_len = [0_u8; 1];
            socket.read_exact(&mut p_len).await?;
            let mut pass = vec![0_u8; usize::from(p_len[0])];
            socket.read_exact(&mut pass).await?;
            assert_eq!(&user, b"alice");
            assert_eq!(&pass, b"secret");
            socket.write_all(&[0x01, 0x00]).await?;

            let mut hdr = [0_u8; 4];
            socket.read_exact(&mut hdr).await?;
            assert_eq!(hdr, [0x05, 0x01, 0x00, 0x03]);
            let mut hlen = [0_u8; 1];
            socket.read_exact(&mut hlen).await?;
            let mut host = vec![0_u8; usize::from(hlen[0])];
            socket.read_exact(&mut host).await?;
            let mut port = [0_u8; 2];
            socket.read_exact(&mut port).await?;
            assert_eq!(&host, b"db.internal");
            assert_eq!(u16::from_be_bytes(port), 3306);
            socket
                .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                .await?;
            Ok::<(), anyhow::Error>(())
        });

        let proxy = ProxyConfig::builder()
            .kind(ProxyKind::Socks5)
            .host("127.0.0.1".into())
            .port(NonZeroU16::new(addr.port()).context("port")?)
            .username(Some("alice".into()))
            .build();
        let _stream = connect_via_proxy(
            &proxy,
            Some(&SecretString::from("secret".to_owned())),
            "db.internal",
            3306,
            Duration::from_secs(2),
        )
        .await?;
        server.await??;
        Ok(())
    }

    #[tokio::test]
    async fn test_should_reject_crlf_in_target_host() -> Result<()> {
        let proxy = ProxyConfig::builder()
            .kind(ProxyKind::Http)
            .host("127.0.0.1".into())
            .port(NonZeroU16::new(8080).context("port")?)
            .build();
        assert!(
            ProxyForwarder::open(
                &proxy,
                None,
                "evil\r\nInjected: 1",
                5432,
                Duration::from_secs(1),
            )
            .await
            .is_err()
        );
        Ok(())
    }
}

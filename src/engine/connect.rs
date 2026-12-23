//! The steps before an engine connects, and around its driver, that are the same for all engines.
use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use secrecy::{ExposeSecret, SecretString};
use tokio::task::spawn_blocking;
use zeroize::Zeroizing;

use super::ConnectContext;
use crate::{
    config::{
        connection::ConnectionConfig, credentials::get_database_password, keyring, proxy::ProxyKind,
    },
    db::{
        DatabaseDriver, DriverWithTransport, http_tunnel::HttpTunnel, keep_alive,
        proxy::ProxyForwarder,
    },
    i18n::tr,
    state::RawQueryLogger,
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the SSH password or passphrase comes from.
#[derive(Debug)]
pub(crate) enum SshAccess {
    Saved,
    Provided(Option<SecretString>),
}

impl SshAccess {
    async fn resolve(self, config: &ConnectionConfig) -> Result<Option<SecretString>> {
        let Some(slot) = config
            .ssh_tunnel
            .as_ref()
            .and_then(|t| t.auth.keyring_slot())
        else {
            return Ok(None);
        };
        let value = match self {
            Self::Provided(value) => value,
            Self::Saved => {
                let id = config.id.clone();
                spawn_blocking(move || {
                    keyring::get_ssh_secret_if_present(&id, slot)
                        .map(|secret| secret.map(SecretString::from))
                })
                .await?
                .context(tr("无法从系统密钥库读取 SSH 凭据"))?
            }
        };
        if slot == "password" {
            ensure!(
                value
                    .as_ref()
                    .is_some_and(|v| !v.expose_secret().is_empty()),
                tr("请填写 SSH 密码")
            );
        }
        Ok(value)
    }
}

/// Opens a connection with its saved SSH secret.
pub(crate) async fn open(
    config: &ConnectionConfig,
    password: Option<Zeroizing<String>>,
    saved: bool,
    logger: RawQueryLogger,
) -> Result<Arc<dyn DatabaseDriver>> {
    open_with_access(config, password, saved, SshAccess::Saved, logger).await
}

pub(crate) async fn open_with_access(
    config: &ConnectionConfig,
    password: Option<Zeroizing<String>>,
    saved: bool,
    ssh: SshAccess,
    logger: RawQueryLogger,
) -> Result<Arc<dyn DatabaseDriver>> {
    let engine = config.kind.engine();
    let info = engine.info();
    let password = if password.is_none() && saved && info.has_login() {
        let config = config.clone();
        spawn_blocking(move || get_database_password(&config)).await??
    } else {
        password
    };
    let ssh_secret = ssh.resolve(config).await?;
    let proxy_password = match &config.proxy {
        Some(proxy) if proxy.has_auth() => {
            read_secret(config, keyring::get_proxy_password_if_present).await?
        }
        _ => None,
    };
    let forward = Forward::open(config, proxy_password.as_ref()).await?;
    let driver = engine
        .connect(ConnectContext {
            config,
            password: password.as_ref().map(|v| v.as_str()),
            ssh_secret: ssh_secret.as_ref(),
            proxy_password: proxy_password.as_ref(),
            forward: forward.address(),
            logger,
        })
        .await?;
    let query_timeout = config
        .query_timeout_secs
        .filter(|_| !info.limits_queries)
        .map(|seconds| Duration::from_secs(seconds.into()));
    let driver: Arc<dyn DatabaseDriver> = if forward.address().is_some() || query_timeout.is_some()
    {
        Arc::new(
            DriverWithTransport::new(driver, forward.tunnel, forward.proxy)
                .with_query_timeout(query_timeout),
        )
    } else {
        driver
    };
    if let Some(seconds) = config.keepalive_secs.filter(|s| *s > 0) {
        keep_alive(&driver, Duration::from_secs(seconds.into()));
    }
    Ok(driver)
}

async fn read_secret(
    config: &ConnectionConfig,
    read: fn(&str) -> Result<Option<String>>,
) -> Result<Option<SecretString>> {
    let id = config.id.clone();
    spawn_blocking(move || read(&id).map(|s| s.map(SecretString::from))).await?
}

/// A local listener that reaches the server through an HTTP tunnel or a proxy.
#[derive(Default)]
struct Forward {
    tunnel: Option<HttpTunnel>,
    proxy: Option<ProxyForwarder>,
}

impl Forward {
    async fn open(
        config: &ConnectionConfig,
        proxy_password: Option<&SecretString>,
    ) -> Result<Self> {
        let engine = config.kind.engine();
        // Each driver opens its own SSH tunnel, to keep verifying the name of the remote host.
        if !engine.info().is_networked() || config.ssh_tunnel.is_some() {
            return Ok(Self::default());
        }
        let timeout = config
            .connect_timeout_secs
            .map_or(DEFAULT_TIMEOUT, |s| Duration::from_secs(s.into()));
        let target = || -> Result<(&str, u16)> {
            let host = config.host.as_deref().context(tr("请填写主机地址"))?;
            let port = config
                .port
                .or(engine.info().port)
                .context(tr("请填写端口"))?;
            Ok((host, port))
        };
        if let Some(tunnel) = &config.http_tunnel {
            let (host, port) = target()?;
            let secret = if tunnel.auth.has_secret() {
                read_secret(config, keyring::get_tunnel_secret_if_present).await?
            } else {
                None
            };
            return Ok(Self {
                tunnel: Some(HttpTunnel::open(tunnel, secret.as_ref(), host, port, timeout).await?),
                proxy: None,
            });
        }
        if let Some(proxy) = &config.proxy
            && (!engine.uses_http(config) || proxy.kind == ProxyKind::Socks5)
        {
            let (host, port) = target()?;
            return Ok(Self {
                tunnel: None,
                proxy: Some(
                    ProxyForwarder::open(proxy, proxy_password, host, port, timeout).await?,
                ),
            });
        }
        Ok(Self::default())
    }

    fn address(&self) -> Option<SocketAddr> {
        self.tunnel
            .as_ref()
            .map(HttpTunnel::local_addr)
            .or_else(|| self.proxy.as_ref().map(ProxyForwarder::local_addr))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        num::NonZeroU16,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use anyhow::bail;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
        net::{TcpListener, TcpStream},
    };
    use url::Url;

    use super::*;
    use crate::{config::proxy::ProxyConfig, state::AppState};

    /// A name that only the proxy of the test can resolve.
    const HIDDEN_HOST: &str = "db.tabula.invalid";

    /// Serves one SOCKS5 client without authentication and dials `server` for `HIDDEN_HOST`.
    async fn relay(mut client: TcpStream, server: (String, u16)) -> Result<()> {
        let mut head = [0_u8; 2];
        client.read_exact(&mut head).await?;
        let mut methods = vec![0_u8; usize::from(head[1])];
        client.read_exact(&mut methods).await?;
        client.write_all(&[5, 0]).await?;
        let mut request = [0_u8; 5];
        client.read_exact(&mut request).await?;
        ensure!(request[..4] == [5, 1, 0, 3], "expected a host name");
        let mut target = vec![0_u8; usize::from(request[4]) + 2];
        client.read_exact(&mut target).await?;
        let (name, port) = target.split_at(target.len() - 2);
        if name != HIDDEN_HOST.as_bytes() || port != server.1.to_be_bytes() {
            bail!("unexpected target");
        }
        let mut upstream = TcpStream::connect(server).await?;
        client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        copy_bidirectional(&mut client, &mut upstream).await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires a disposable server from scripts/docker-tests.py"]
    async fn live_connects_through_a_proxy() -> Result<()> {
        let uri = std::env::var("TABULA_TEST_STUDIO_URI")?;
        let password = Url::parse(&uri)?.password().map(str::to_owned);
        let mut config = ConnectionConfig::from_uri("proxy", &uri)?;
        let server = (
            config.host.replace(HIDDEN_HOST.into()).context("host")?,
            config.port.context("port")?,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = NonZeroU16::new(listener.local_addr()?.port()).context("port")?;
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        let proxy = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(relay(client, server.clone()));
            }
        });
        config.proxy = Some(
            ProxyConfig::builder()
                .kind(ProxyKind::Socks5)
                .host("127.0.0.1".into())
                .port(port)
                .build(),
        );
        let driver = open(
            &config,
            password.map(Zeroizing::new),
            false,
            AppState::default().raw_query_logger("proxy"),
        )
        .await?;
        driver.ping().await?;
        assert!(!driver.list_databases().await?.is_empty());
        assert!(accepted.load(Ordering::Relaxed) > 0);
        proxy.abort();
        Ok(())
    }
}

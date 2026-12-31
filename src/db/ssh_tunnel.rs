//! Local forwarding with explicit host verification and bounded channel lifetimes.
use std::{fmt, net::SocketAddr, str, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use futures_util::FutureExt;
use russh::{
    Disconnect, client,
    keys::{self, HashAlg, PrivateKeyWithHashAlg, agent::client::AgentClient, known_hosts},
};
use secrecy::{ExposeSecret, SecretString};
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::{JoinSet, spawn_blocking},
    time::timeout,
};
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::warn;

use crate::{
    config::ssh::{SshAuth, SshTunnelConfig},
    i18n::{tf, tr},
    local_file::read_pem,
};

const MAX_CHANNELS: usize = 32;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
static KEY_DECODERS: Semaphore = Semaphore::const_new(4);

#[derive(Debug)]
struct KnownHost {
    host: String,
    port: u16,
    fingerprint: Option<String>,
}

impl client::Handler for KnownHost {
    type Error = anyhow::Error;

    async fn check_server_key(&mut self, key: &keys::PublicKeyOrCertificate) -> Result<bool> {
        let public = key.public_key();
        let actual = public.fingerprint(HashAlg::Sha256).to_string();
        if let Some(expected) = &self.fingerprint {
            ensure!(
                expected == &actual,
                tf!(
                    "SSH 主机指纹不匹配，拒绝连接。对端指纹为 {actual}",
                    "The SSH host fingerprint does not match, so the connection was refused. The \
                     host has {actual}"
                )
            );
        } else {
            let host = self.host.clone();
            let port = self.port;
            let verified = timeout(
                IO_TIMEOUT,
                spawn_blocking(move || known_hosts::check_known_hosts(&host, port, &public)),
            )
            .await
            .context(tr("读取 SSH known_hosts 超时"))??
            .context(tr("无法通过 known_hosts 验证 SSH 主机密钥"))?;
            ensure!(
                verified,
                tf!(
                    "known_hosts 中没有匹配的 SSH 主机密钥，请独立核实对端指纹 {actual}",
                    "known_hosts has no matching SSH host key. Verify the host fingerprint \
                     {actual} independently"
                )
            );
        }
        Ok(true)
    }
}

type Session = client::Handle<KnownHost>;

pub(crate) struct SshTunnel {
    local_addr: SocketAddr,
    _close: DropGuard,
}

impl fmt::Debug for SshTunnel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshTunnel")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl SshTunnel {
    pub(crate) async fn open(
        config: &SshTunnelConfig,
        secret: Option<&SecretString>,
        db_host: &str,
        db_port: u16,
    ) -> Result<Self> {
        config.check()?;
        ensure!(
            db_port != 0
                && (1..=1024).contains(&db_host.len())
                && !db_host.chars().any(char::is_control),
            tr("无效的 SSH 转发目标")
        );
        let mut session = timeout(
            IO_TIMEOUT,
            client::connect(
                Arc::new(client::Config::default()),
                (config.host.as_str(), config.port.get()),
                KnownHost {
                    host: config.host.clone(),
                    port: config.port.get(),
                    fingerprint: config.fingerprint.clone(),
                },
            ),
        )
        .await
        .context(tr("连接 SSH 服务器超时"))?
        .context(tr("SSH 握手失败，请核对地址、主机指纹或 ~/.ssh/known_hosts"))?;
        let result = timeout(IO_TIMEOUT, authenticate(&mut session, config, secret))
            .await
            .context(tr("SSH 身份认证超时"))??;
        ensure!(result.success(), tr("SSH 身份认证被拒绝，请检查账号和凭据"));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context(tr("无法创建本地 SSH 隧道"))?;
        let local_addr = listener.local_addr()?;
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        let destination = db_host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(db_host);
        let job = forward(
            listener,
            Arc::new(session),
            cancel,
            destination.to_owned(),
            db_port,
        );
        // The guard cancels the accept loop when the final driver reference drops.
        // The loop owns and joins every channel before closing the SSH session.
        drop(tokio::spawn(async move {
            if std::panic::AssertUnwindSafe(crate::diagnostics::RecoverableFuture(Box::pin(job)))
                .catch_unwind()
                .await
                .is_err()
            {
                warn!("SSH forwarding task panicked");
            }
        }));
        Ok(Self {
            local_addr,
            _close: guard,
        })
    }

    pub(crate) fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

async fn authenticate(
    session: &mut Session,
    config: &SshTunnelConfig,
    secret: Option<&SecretString>,
) -> Result<client::AuthResult> {
    let user = config.username.as_str();
    match config.auth {
        SshAuth::Password => {
            let password = secret.context(tr("请填写 SSH 密码"))?;
            Ok(session
                .authenticate_password(user, password.expose_secret())
                .await?)
        }
        SshAuth::Key => {
            let path = config
                .private_key
                .as_deref()
                .context(tr("请选择 SSH 私钥"))?;
            let data = read_pem(path).await.context(tr("无法读取 SSH 私钥"))?;
            let secret = secret.cloned();
            let permit = KEY_DECODERS.acquire().await?;
            let key = spawn_blocking(move || {
                let _permit = permit;
                let text = str::from_utf8(&data).context(tr("SSH 私钥编码无效"))?;
                keys::decode_secret_key(text, secret.as_ref().map(ExposeSecret::expose_secret))
                    .context(tr("无法解密 SSH 私钥，请核对私钥和口令"))
            })
            .await??;
            let hash = if key.algorithm().is_rsa() {
                session.best_supported_rsa_hash().await?.flatten()
            } else {
                None
            };
            let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
            Ok(session.authenticate_publickey(user, key).await?)
        }
        SshAuth::Agent => authenticate_agent(session, user).await,
    }
}

async fn forward(
    listener: TcpListener,
    session: Arc<Session>,
    cancel: CancellationToken,
    host: String,
    port: u16,
) {
    let mut channels = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            result = channels.join_next(), if !channels.is_empty() => match result {
                Some(Ok(Err(error))) => tracing::debug!(%error, "SSH channel closed"),
                Some(Err(error)) => warn!(%error, "SSH channel task failed"),
                _ => (),
            },
            accepted = listener.accept(), if channels.len() < MAX_CHANNELS => {
                let Ok((socket, origin)) = accepted else { break };
                channels.spawn(forward_channel(session.clone(), host.clone(), port, socket, origin));
            }
        }
    }
    drop(listener);
    channels.shutdown().await;
    let _ = timeout(
        IO_TIMEOUT,
        session.disconnect(
            Disconnect::ByApplication,
            "database connection closed",
            "en",
        ),
    )
    .await;
}

async fn forward_channel(
    session: Arc<Session>,
    host: String,
    port: u16,
    mut local: TcpStream,
    origin: SocketAddr,
) -> Result<()> {
    let channel = timeout(
        IO_TIMEOUT,
        session.channel_open_direct_tcpip(
            host,
            u32::from(port),
            origin.ip().to_string(),
            u32::from(origin.port()),
        ),
    )
    .await
    .context(tr("建立 SSH 转发通道超时"))??;
    let mut remote = channel.into_stream();
    copy_bidirectional(&mut local, &mut remote).await?;
    Ok(())
}

#[cfg(unix)]
async fn authenticate_agent(
    session: &mut client::Handle<KnownHost>,
    user: &str,
) -> Result<client::AuthResult> {
    let mut agent = AgentClient::connect_env()
        .await
        .context("could not connect to SSH agent")?;
    authenticate_with_agent(session, user, &mut agent).await
}

#[cfg(windows)]
async fn authenticate_agent(
    session: &mut client::Handle<KnownHost>,
    user: &str,
) -> Result<client::AuthResult> {
    let mut agent = AgentClient::connect_pageant()
        .await
        .context("could not connect to Pageant SSH agent")?;
    authenticate_with_agent(session, user, &mut agent).await
}

async fn authenticate_with_agent<S>(
    session: &mut client::Handle<KnownHost>,
    user: &str,
    agent: &mut AgentClient<S>,
) -> Result<client::AuthResult>
where
    S: russh::keys::agent::client::AgentStream + Send + Unpin,
{
    if let Some(binding) = session.agent_session_binding() {
        agent.bind_session(binding, false).await?;
    }
    let identities = agent.request_identities().await?;
    if identities.is_empty() {
        bail!("SSH agent has no identities");
    }
    let mut last = None;
    for identity in identities.into_iter().take(16) {
        let key = identity.public_key().into_owned();
        let hash = if key.algorithm().is_rsa() {
            session.best_supported_rsa_hash().await?.flatten()
        } else {
            None
        };
        match session
            .authenticate_publickey_with(user, key, hash, agent)
            .await
        {
            Ok(result) if result.success() => return Ok(result),
            Ok(_) => last = Some(anyhow::anyhow!("SSH agent identity was rejected")),
            Err(error) => last = Some(error.into()),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("SSH agent authentication failed")))
}

#[cfg(all(not(unix), not(windows)))]
async fn authenticate_agent(
    _session: &mut client::Handle<KnownHost>,
    _user: &str,
) -> Result<client::AuthResult> {
    bail!("SSH agent authentication is unavailable on this platform")
}

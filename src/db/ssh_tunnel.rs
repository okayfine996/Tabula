use crate::{config::connection::SshTunnelConfig, config::keyring};
use anyhow::{Context, Result, bail};
use russh::{
    Disconnect, client,
    keys::{self, agent::client::AgentClient, known_hosts},
};
use std::{net::SocketAddr, sync::Arc};
use tokio::{io::copy_bidirectional, net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;

struct KnownHost {
    host: String,
    port: u16,
}
impl client::Handler for KnownHost {
    type Error = russh::Error;
    async fn check_server_key(
        &mut self,
        key: &keys::PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        Ok(
            known_hosts::check_known_hosts(&self.host, self.port, &key.public_key())
                .unwrap_or(false),
        )
    }
}

pub struct SshTunnel {
    local_addr: SocketAddr,
    cancel: CancellationToken,
    accept_task: JoinHandle<()>,
    session: Arc<client::Handle<KnownHost>>,
}
impl SshTunnel {
    pub async fn open(
        config: &SshTunnelConfig,
        connection_id: &str,
        db_host: &str,
        db_port: u16,
    ) -> Result<Self> {
        let mut session = client::connect(
            Arc::new(client::Config::default()),
            (config.host.as_str(), config.port),
            KnownHost {
                host: config.host.clone(),
                port: config.port,
            },
        )
        .await
        .context("SSH handshake failed; verify host key exists in ~/.ssh/known_hosts")?;
        let user = config.username.as_str();
        let auth = match config.auth.to_ascii_lowercase().as_str() {
            "password" => {
                let password = keyring::get_ssh_secret(connection_id, "password")
                    .context("SSH password is missing from system keychain")?;
                session.authenticate_password(user, password).await?
            }
            "key" | "private-key" | "private_key" => {
                let path = config
                    .private_key
                    .as_deref()
                    .context("SSH private key path is missing")?;
                let passphrase = keyring::get_ssh_secret_if_present(connection_id, "passphrase")
                    .context("could not read SSH private-key passphrase from system keychain")?;
                let key = keys::load_secret_key(path, passphrase.as_deref())
                    .context("failed to load SSH private key")?;
                let key = russh::keys::key::PrivateKeyWithHashAlg::new(Arc::new(key), None);
                session.authenticate_publickey(user, key).await?
            }
            "agent" => authenticate_agent(&mut session, user).await?,
            method => bail!(
                "unsupported SSH authentication method {method:?}; use password, key, or agent"
            ),
        };
        if !auth.success() {
            bail!("SSH authentication was rejected");
        }
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context("could not bind local SSH tunnel")?;
        let local_addr = listener.local_addr()?;
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let session = Arc::new(session);
        let accept_session = session.clone();
        let destination_host = db_host.to_owned();
        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = task_cancel.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((socket, origin)) = accepted else { break };
                        let session = accept_session.clone();
                        let host = destination_host.clone();
                        tokio::spawn(async move {
                            let channel = match session.channel_open_direct_tcpip(host, db_port as u32, origin.ip().to_string(), origin.port() as u32).await {
                                Ok(channel) => channel,
                                Err(_) => return,
                            };
                            let mut remote = channel.into_stream();
                            let mut local = socket;
                            let _ = copy_bidirectional(&mut local, &mut remote).await;
                        });
                    }
                }
            }
        });
        Ok(Self {
            local_addr,
            cancel,
            accept_task,
            session,
        })
    }
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}
impl Drop for SshTunnel {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.accept_task.abort();
        let session = self.session.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = session
                    .disconnect(
                        Disconnect::ByApplication,
                        "database connection closed",
                        "en",
                    )
                    .await;
            });
        }
    }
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
    for identity in identities {
        let key = identity.public_key().into_owned();
        match session
            .authenticate_publickey_with(user, key, None, agent)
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

//! These tests only use the SSH listener and private CA created by make test-docker-secure.
use std::{env, net::SocketAddr, path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use secrecy::{ExposeSecret, SecretString};
use sqlx::PgPool;
use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};

use super::NetworkDriver;
use crate::{
    config::{
        connection::{ConnectionConfig, ConnectionInput},
        ssh::{SshAuth, SshTunnelConfig},
    },
    db::DatabaseDriver,
};

fn fixture(engine: &str) -> Result<ConnectionInput> {
    let value = env::var(format!("TABULA_TEST_{engine}_URI"))?;
    let input = ConnectionConfig::parse_input("ssh-test".into(), &value)?;
    let tunnel = input
        .config
        .ssh_tunnel
        .as_ref()
        .context("missing SSH fixture")?;
    ensure!(
        input.config.host.as_deref() == Some("db.tabula.test")
            && input.config.database.as_deref() == Some("tabula_sandbox")
            && input.config.ssl_mode == "verify-full"
            && tunnel.host == "127.0.0.1"
            && tunnel.username == "tabulassh"
            && tunnel.fingerprint.is_some(),
        "requires the private Docker fixture"
    );
    Ok(input)
}

fn fixture_path(name: &str) -> Result<String> {
    Ok(PathBuf::from(env::var("TABULA_TEST_SSH_DIR")?)
        .join(name)
        .to_string_lossy()
        .into_owned())
}

fn ssh(input: &mut ConnectionInput) -> Result<&mut SshTunnelConfig> {
    input
        .config
        .ssh_tunnel
        .as_mut()
        .context("missing SSH endpoint")
}

async fn connect(input: &ConnectionInput) -> Result<NetworkDriver> {
    NetworkDriver::connect(
        &input.config,
        input.password.as_ref().map(ExposeSecret::expose_secret),
        input.ssh_secret.as_ref(),
    )
    .await
}

async fn rejected(input: &ConnectionInput) -> Result<String> {
    let Err(error) = connect(input).await else {
        bail!("unexpectedly accepted invalid SSH/TLS credentials");
    };
    let message = format!("{error:#}");
    for value in [&input.password, &input.ssh_secret].into_iter().flatten() {
        ensure!(
            !message.contains(value.expose_secret()),
            "driver included a password in its diagnostic"
        );
    }
    Ok(message)
}

async fn tls_details(pool: &PgPool) -> Result<i32> {
    let (tls, subject, address, pid): (bool, Option<String>, String, i32) = sqlx::query_as(
        "SELECT ssl, client_dn, host(inet_client_addr()), pg_backend_pid() FROM pg_stat_ssl WHERE \
         pid=pg_backend_pid()",
    )
    .fetch_one(pool)
    .await?;
    ensure!(
        tls && subject.as_deref() == Some("/CN=qa"),
        "the server did not receive the test client certificate"
    );
    ensure!(
        address == "127.0.0.1",
        "expected an in-container connection"
    );
    Ok(pid)
}

async fn wait_for_close(addr: SocketAddr) -> Result<()> {
    timeout(Duration::from_secs(3), async move {
        while TcpStream::connect(addr).await.is_ok() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("SSH listener was not closed when the driver was dropped")
}

#[tokio::test]
#[ignore = "requires the private PostgreSQL + OpenSSH Docker fixture"]
async fn test_should_use_secure_postgres_password_parallel_mtls_and_teardown() -> Result<()> {
    let input = fixture("POSTGRES")?;
    let driver = connect(&input).await?;
    driver.ping().await?;
    let NetworkDriver::Postgres(pool, _, context) = &driver else {
        bail!("expected PostgreSQL")
    };
    let addr = context
        ._tunnel
        .as_ref()
        .context("missing tunnel")?
        .local_addr();
    let guard = pool.acquire().await?;
    let _pid = tls_details(pool).await?;
    drop(guard);
    tokio::try_join!(tls_details(pool), tls_details(pool), tls_details(pool))?;
    drop(driver);
    wait_for_close(addr).await
}

#[tokio::test]
#[ignore = "requires an ephemeral encrypted key and a private SSH daemon"]
async fn test_should_use_secure_postgres_encrypted_key_and_reject_wrong_phrase() -> Result<()> {
    let mut input = fixture("POSTGRES")?;
    let tunnel = ssh(&mut input)?;
    tunnel.auth = SshAuth::Key;
    tunnel.private_key = Some(fixture_path("id_encrypted")?);
    input.ssh_secret = Some(SecretString::from("wrong-passphrase"));
    ensure!(rejected(&input).await?.contains("SSH 私钥"));
    input.ssh_secret = Some(SecretString::from(env::var("TABULA_TEST_SSH_PHRASE")?));
    connect(&input).await?.ping().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a pinned ephemeral SSH host and private account"]
async fn test_should_use_secure_postgres_reject_changed_host_and_bad_password() -> Result<()> {
    let mut input = fixture("POSTGRES")?;
    ssh(&mut input)?.fingerprint = Some(format!("SHA256:{}", "A".repeat(43)));
    let message = rejected(&input).await?;
    ensure!(
        message.contains("SSH") && !message.contains("超时"),
        "{message}"
    );
    let mut input = fixture("POSTGRES")?;
    input.ssh_secret = Some(SecretString::from("wrong-password"));
    ensure!(rejected(&input).await?.contains("SSH 身份认证被拒绝"));
    let input = fixture("POSTGRES")?;
    connect(&input).await?.ping().await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires the private HOME and known_hosts created by the Docker suite"]
async fn test_should_use_secure_postgres_known_hosts_without_a_pin() -> Result<()> {
    let mut input = fixture("POSTGRES")?;
    ensure!(env::var("HOME")? == env::var("TABULA_TEST_SSH_DIR")?);
    ssh(&mut input)?.fingerprint = None;
    connect(&input).await?.ping().await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires an isolated agent socket, never the user's agent"]
async fn test_should_use_isolated_ssh_agent() -> Result<()> {
    let mut input = fixture("POSTGRES")?;
    ensure!(env::var("SSH_AUTH_SOCK")?.contains("tabula-agent-"));
    ssh(&mut input)?.auth = SshAuth::Agent;
    input.ssh_secret = None;
    connect(&input).await?.ping().await?;
    Ok(())
}

async fn invalid_tls(engine: &str) -> Result<()> {
    let mut input = fixture(engine)?;
    input.config.host = Some("wrong.tabula.test".into());
    let name_error = rejected(&input).await?;
    ensure!(
        name_error.to_ascii_lowercase().contains("cert"),
        "wrong-name failure was unrelated to the certificate: {name_error}"
    );
    let mut input = fixture(engine)?;
    input.config.ssl_ca = Some(fixture_path("other.pem")?);
    let ca_error = rejected(&input).await?;
    ensure!(
        ca_error.to_ascii_lowercase().contains("cert"),
        "wrong-CA failure was unrelated to the certificate: {ca_error}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires the private Docker CA"]
async fn test_should_use_secure_postgres_reject_invalid_server_certificate() -> Result<()> {
    invalid_tls("POSTGRES").await
}

#[tokio::test]
#[ignore = "requires MySQL and the restricted SSH jump host"]
async fn test_should_use_secure_mysql_server_name_and_mutual_tls() -> Result<()> {
    let mut no_client = fixture("MYSQL")?;
    no_client.config.ssl_cert = None;
    no_client.config.ssl_key = None;
    let _denied = rejected(&no_client).await?;
    let input = fixture("MYSQL")?;
    let driver = connect(&input).await?;
    driver.ping().await?;
    let NetworkDriver::Mysql(pool, _, context) = &driver else {
        bail!("expected MySQL")
    };
    let (_, cipher): (String, String) = sqlx::query_as("SHOW SESSION STATUS LIKE 'Ssl_cipher'")
        .fetch_one(pool)
        .await?;
    ensure!(!cipher.is_empty(), "MySQL did not negotiate TLS");
    let addr = context
        ._tunnel
        .as_ref()
        .context("missing tunnel")?
        .local_addr();
    drop(driver);
    wait_for_close(addr).await
}

#[tokio::test]
#[ignore = "requires MySQL with the private Docker CA"]
async fn test_should_use_secure_mysql_reject_invalid_server_certificate() -> Result<()> {
    invalid_tls("MYSQL").await
}

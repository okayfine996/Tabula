//! Accounts whose password another service checks. `scripts/docker-tests.py --accounts` starts
//! them, and `--kerberos` starts a KDC for the tickets.
use anyhow::{Context, Result, ensure};

use super::NetworkDriver;
use crate::{
    config::connection::ConnectionConfig, db::DatabaseDriver, engine::mongodb::driver::MongoDriver,
};

#[tokio::test]
#[ignore = "requires servers started by scripts/docker-tests.py --accounts"]
async fn live_external_sign_in() -> Result<()> {
    let uri = url::Url::parse(&std::env::var("TABULA_TEST_EXTERNAL_URI")?)?;
    ensure!(
        uri.host_str() == Some("127.0.0.1") && uri.path() == "/tabula_sandbox",
        "use a disposable local container"
    );
    let password = uri.password().unwrap_or_default();
    let mut config = ConnectionConfig::from_uri("external", uri.as_str())?;
    for user in std::env::var("TABULA_TEST_EXTERNAL_USERS")?.split(',') {
        config.username = Some(user.into());
        let driver = NetworkDriver::connect(&config, Some(password), None).await?;
        let sets = driver.execute_sql("SELECT CURRENT_USER").await?;
        let name = sets[0].rows[0][0].display();
        ensure!(name.split('@').next() == Some(user), "signed in as {name}");
        ensure!(
            NetworkDriver::connect(&config, Some("wrong"), None)
                .await
                .is_err(),
            "{user} signed in with a wrong password"
        );
    }
    if config.kind.is_mysql_family() {
        // The plugin sends the password itself, so it needs TLS.
        for mode in ["disable", "prefer"] {
            config.ssl_mode = mode.into();
            ensure!(
                NetworkDriver::connect(&config, Some(password), None)
                    .await
                    .is_err(),
                "the password was sent with sslmode={mode}"
            );
        }
    }
    Ok(())
}

fn kerberos_config(key: &str) -> Result<ConnectionConfig> {
    let uri = url::Url::parse(&std::env::var(key)?)?;
    ensure!(
        uri.host_str() == Some("localhost") && uri.password().is_none(),
        "use a disposable local container without a password"
    );
    ConnectionConfig::from_uri("kerberos", uri.as_str())
}

/// Without a ticket in the cache the same checks must be refused.
fn has_ticket() -> bool {
    std::env::var("TABULA_TEST_KERBEROS_TICKET").as_deref() == Ok("yes")
}

#[tokio::test]
#[ignore = "requires servers started by scripts/docker-tests.py --kerberos"]
async fn live_kerberos_postgres() -> Result<()> {
    let mut config = kerberos_config("TABULA_TEST_KERBEROS_POSTGRES")?;
    let signed_in = NetworkDriver::connect(&config, None, None).await;
    if !has_ticket() {
        let error = format!(
            "{:#}",
            signed_in.err().context("signed in without a ticket")?
        );
        ensure!(error.contains("Kerberos"), "{error}");
        return Ok(());
    }
    let sets = signed_in?
        .execute_sql("SELECT principal FROM pg_stat_gssapi WHERE pid = pg_backend_pid()")
        .await?;
    let principal = sets[0].rows[0][0].display();
    ensure!(principal == "alice@QA.TEST", "signed in as {principal}");

    config.username = Some("bob".into());
    ensure!(
        NetworkDriver::connect(&config, None, None).await.is_err(),
        "the ticket of alice opened the account of bob"
    );
    // A name without a service principal stands for a server that is not the expected one.
    config.username = Some("alice".into());
    config.host = Some("127.0.0.1".into());
    ensure!(
        NetworkDriver::connect(&config, None, None).await.is_err(),
        "signed in to a host without a service principal"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires servers started by scripts/docker-tests.py --kerberos"]
async fn live_kerberos_mongodb() -> Result<()> {
    let config = kerberos_config("TABULA_TEST_KERBEROS_MONGODB")?;
    let driver = MongoDriver::connect(&config, None, None, None).await?;
    let status = driver
        .execute_sql(r#"{"connectionStatus": 1, "$db": "tabula_sandbox"}"#)
        .await;
    if !has_ticket() {
        ensure!(status.is_err(), "signed in without a ticket");
        return Ok(());
    }
    let status = format!("{:?}", status?);
    ensure!(status.contains("alice@QA.TEST"), "{status}");
    Ok(())
}

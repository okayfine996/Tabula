//! Connect using the account just created, and exercise its actual grants.
use std::{env, mem::discriminant, sync::Arc};

use sqlx::Error as SqlError;
use url::Url;

use super::*;
use crate::{
    config::connection::ConnectionConfig,
    db::DatabaseDriver,
    engine::network::NetworkDriver,
    studio::{
        access,
        access::{
            Action,
            matrix::{Grant, Matrix, Scope},
        },
        checks::temporary,
    },
};

mod oracle;
mod row_security;
mod scopes;

fn password() -> Result<SecretString> {
    Ok(SecretString::from(format!(
        "Tmp_1'\\K-{:016x}!",
        getrandom::u64()?
    )))
}

async fn sign_in(uri: &Url, user: &str, password: &SecretString) -> Result<NetworkDriver> {
    let mut conf = ConnectionConfig::from_uri("disposable", uri.as_str())?;
    conf.username = Some(user.into());
    NetworkDriver::connect(&conf, Some(password.expose_secret()), None)
        .await
        .map_err(|e| {
            let reason = match e.downcast_ref::<SqlError>() {
                Some(SqlError::Database(db)) => db.code().unwrap_or_default().into_owned(),
                Some(SqlError::Configuration(_)) => "configuration".into(),
                Some(SqlError::Protocol(_)) => "protocol".into(),
                Some(SqlError::Tls(_)) => "TLS".into(),
                Some(SqlError::Io(io)) => format!("{:?}", io.kind()),
                Some(other) => format!("{:?}", discriminant(other)),
                None => "non-driver".into(),
            };
            anyhow!("could not connect with provisioned login ({reason})")
        })
}

fn fixture_uri() -> Result<Url> {
    let uri = Url::parse(&env::var("TABULA_TEST_STUDIO_URI")?)?;
    let fixture = env::var("TABULA_TEST_ACCOUNT_FIXTURE")?;
    ensure!(
        matches!(fixture.as_str(), "postgres" | "mysql" | "mariadb")
            && uri.host_str() == Some("127.0.0.1")
            && uri.path() == "/tabula_sandbox"
            && uri.password().is_some_and(|s| s.starts_with("Qa7"))
    );
    Ok(uri)
}

#[tokio::test]
#[ignore = "scripts/docker-tests.py postgres mysql mariadb"]
async fn test_should_manage_live_sql_logins_and_direct_grants() -> Result<()> {
    let uri = fixture_uri()?;
    let db = temporary().await?;
    let mysql = db.driver.mysql_pool().is_some();
    let token = CancellationToken::new();
    let name = format!("tabula_test_{:x}", getrandom::u64()?);
    let host = if mysql { "%" } else { "" };
    let secret = password()?;
    let create = Login::new(&db, None, &name, host, secret.clone())?;
    assert!(Login::new(&db, None, "bad;name", host, secret.clone()).is_err());
    assert!(!format!("{create:?}").contains(secret.expose_secret()));
    assert!(create.apply(&db, true, &token).await.is_err());
    create
        .apply(&db, false, &token)
        .await
        .context("create login")?;
    ensure!(create.apply(&db, false, &token).await.is_err());
    let people = access::list(&db).await?;
    let who = people
        .entries
        .iter()
        .find(|person| create.matches(person))
        .context("missing login")?;
    assert_eq!(create.label(), who.label());
    let load = || Matrix::load(&db, who.clone(), Scope::Tables, &token);
    db.driver
        .execute_sql("CREATE TABLE tabula_login_matrix (id INT PRIMARY KEY)")
        .await?;
    let checks = async {
        let matrix = load().await?;
        let idx = matrix
            .objects
            .iter()
            .position(|t| t.name == "tabula_login_matrix")
            .context("missing matrix row")?;
        assert!(!matrix.objects[idx].any());
        ensure!(matrix.propose(&db, idx, "DROP").is_err());
        let select = matrix.propose(&db, idx, "SELECT")?;
        ensure!(select.apply(&db, true, &token).await.is_err());
        select.apply(&db, false, &token).await?;
        ensure!(select.apply(&db, false, &token).await.is_err());
        assert_eq!(
            load().await?.objects[idx].privilege("SELECT"),
            Grant::Allowed
        );
        let reader = sign_in(&uri, &name, &secret)
            .await
            .context("initial login after SELECT")?;
        reader
            .execute_sql("SELECT COUNT(*) FROM tabula_login_matrix")
            .await?;
        ensure!(
            reader
                .execute_sql("INSERT INTO tabula_login_matrix VALUES(1)")
                .await
                .is_err()
        );
        drop(reader);
        let change = password()?;
        let reset = Login::new(&db, Some(who), "", "", change.clone())?;
        // Exercise the other server-side quoting mode for the rotation.
        let admin = if mysql {
            let mut conf = ConnectionConfig::from_uri("disposable", uri.as_str())?;
            conf.init_sql = Some("SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'".into());
            Source {
                driver: Arc::new(NetworkDriver::connect(&conf, uri.password(), None).await?),
                ..db.clone()
            }
        } else {
            db.clone()
        };
        reset
            .apply(&admin, false, &token)
            .await
            .context("reset password")?;
        ensure!(
            sign_in(&uri, &name, &secret).await.is_err(),
            "old password still accepted"
        );
        let sql = access::sql_with_options(
            &db,
            Action::Grant,
            Some(who),
            "tabula_login_matrix",
            &["INSERT".into()].into(),
            "",
            true,
        )?;
        db.driver.execute_sql(&sql).await?;
        let refreshed = load().await?;
        assert_eq!(refreshed.objects[idx].privilege("INSERT"), Grant::Grantable);
        let writer = sign_in(&uri, &name, &change)
            .await
            .context("after password reset")?;
        writer
            .execute_sql("INSERT INTO tabula_login_matrix VALUES(1)")
            .await?;
        drop(writer);
        refreshed
            .propose(&db, idx, "INSERT")?
            .apply(&db, false, &token)
            .await?;
        assert_eq!(
            load().await?.objects[idx].privilege("INSERT"),
            Grant::Absent
        );
        let reader = sign_in(&uri, &name, &change)
            .await
            .context("after REVOKE INSERT")?;
        ensure!(
            reader
                .execute_sql("INSERT INTO tabula_login_matrix VALUES(2)")
                .await
                .is_err()
        );
        scopes::check(&db, who, &reader, &token, &uri, &change).await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    db.driver
        .execute_sql("DROP TABLE tabula_login_matrix")
        .await?;
    let drop_login = access::sql_with_options(
        &db,
        Action::Drop,
        Some(who),
        "",
        &Default::default(),
        "",
        false,
    )?;
    db.driver.execute_sql(&drop_login).await?;
    ensure!(
        !access::list(&db)
            .await?
            .entries
            .iter()
            .any(|p| create.matches(p))
    );
    checks
}

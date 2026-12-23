//! Exercise authorization by logging in with disposable accounts in Docker.
use std::env;

use ::redis::{Client, aio::MultiplexedConnection, cmd};
use mongodb::{Database, bson::doc};
use url::Url;

use super::*;
use crate::{
    config::connection::ConnectionConfig, db::DatabaseDriver, engine::mongodb::driver::MongoDriver,
    studio::checks::temporary,
};

fn fixture(engine: &str) -> Result<Url> {
    ensure!(
        env::var("TABULA_TEST_ACCOUNT_FIXTURE")? == engine,
        "use scripts/docker-tests.py"
    );
    let uri = Url::parse(&env::var("TABULA_TEST_STUDIO_URI")?)?;
    ensure!(
        uri.scheme() == engine
            && uri.host_str() == Some("127.0.0.1")
            && uri.password().is_some_and(|s| s.starts_with("Qa7")),
        "requires isolated Docker fixture"
    );
    Ok(uri)
}

fn generated() -> SecretString {
    let mut seed = [0; 16];
    getrandom::fill(&mut seed).unwrap();
    let r = u128::from_le_bytes(seed);
    SecretString::from(format!("Temp-{r:032x}"))
}

#[test]
fn test_should_keep_passwords_out_of_previews_and_reject_non_policy_tokens() -> Result<()> {
    for commands in [
        "~*",
        "on",
        ">other",
        "resetpass",
        "nopass",
        "@read",
        "-@all +get (>pw)",
        "-@all \n+get reset",
    ] {
        assert!(Rules::parse(commands, "~app:*", "").is_err());
    }
    assert!(Rules::parse("-@all +get", "&*", "").is_err());
    assert!(Rules::parse("-@all +get", "~data:*", "~data:*").is_err());
    assert!(Role::new("a/b", "read").is_err());
    let dir = Directory {
        realm: Realm::Redis,
        names: vec![],
        selected: None,
        restriction: None,
    };
    let password = generated();
    let draft = Operation::CreateRedis {
        password: password.clone(),
        rules: Rules::parse("-@all +get", "%R~public:*", "")?,
    };
    let change = dir.propose("reader", draft.clone())?;
    assert!(!format!("{change:?}").contains(password.expose_secret()));
    assert!(dir.propose("not a name", draft).is_err());
    let wrong = Operation::CreateMongo {
        password: password.clone(),
        role: Role::new("db", "read")?,
    };
    assert!(dir.propose("reader", wrong).is_err());
    Ok(())
}

async fn redis_login(
    db: &Source,
    name: &str,
    password: &SecretString,
) -> Result<MultiplexedConnection> {
    let nodes = db.driver.redis().context("Redis")?.primaries().await?;
    let config = nodes.primary().client.get_connection_info().clone();
    let credentials = config
        .redis_settings()
        .clone()
        .set_username(name)
        .set_password(password.expose_secret());
    let client = Client::open(config.set_redis_settings(credentials))?;
    Ok(client.get_multiplexed_async_connection().await?)
}

#[tokio::test]
#[ignore = "scripts/docker-tests.py redis redis-json"]
async fn test_should_manage_live_redis_users_and_permissions() -> Result<()> {
    fixture("redis")?;
    let db = temporary().await?;
    let name = format!("reader-{:x}", getrandom::u64()?);
    let password = generated();
    let token = CancellationToken::new();
    let reload = || Realm::Redis.read(&db, Some(&name), &token);
    let fresh = reload().await?;
    assert!(fresh.propose("default", Operation::Remove).is_err());
    let change = fresh.propose(
        &name,
        Operation::CreateRedis {
            rules: Rules::parse("-@all +get +ping", "~orders:*", "")?,
            password: password.clone(),
        },
    )?;
    ensure!(change.apply(&db, true, &token).await.is_err());
    change.apply(&db, false, &token).await?;
    let run = async {
        ensure!(change.apply(&db, false, &token).await.is_err());
        let fresh = reload().await?;
        let Details::Redis(person) = &fresh.selected.as_ref().context("new user missing")?.details
        else {
            bail!("wrong account")
        };
        assert!(person.active && person.has_password);
        assert!(person.rules.keys().contains("~orders:*"));
        assert!(!format!("{fresh:?}").contains(password.expose_secret()));
        let mut conn = redis_login(&db, &name, &password).await?;
        let key = format!("orders:{name}");
        let value: Option<String> = cmd("GET").arg(&key).query_async(&mut conn).await?;
        assert!(value.is_none());
        assert!(
            cmd("GET")
                .arg("private")
                .query_async::<Option<String>>(&mut conn)
                .await
                .is_err()
        );
        assert!(
            cmd("SET")
                .arg(&key)
                .arg("xyz")
                .query_async::<()>(&mut conn)
                .await
                .is_err()
        );
        let stale = fresh.propose(&name, Operation::Remove)?;
        let update = Operation::RedisRules(Rules::parse(
            "-@all +get +set +ping",
            "~orders:*",
            "&orders:*",
        )?);
        fresh
            .propose(&name, update)?
            .apply(&db, false, &token)
            .await?;
        ensure!(stale.apply(&db, false, &token).await.is_err());
        cmd("SET")
            .arg(&key)
            .arg("ok")
            .arg("EX")
            .arg(60)
            .query_async::<()>(&mut conn)
            .await?;
        drop(conn);
        let fresh = reload().await?;
        let stale = fresh.propose(&name, Operation::Active(false))?;
        let next = generated();
        fresh
            .propose(&name, Operation::Password(next.clone()))?
            .apply(&db, false, &token)
            .await?;
        ensure!(stale.apply(&db, false, &token).await.is_err());
        ensure!(redis_login(&db, &name, &next).await.is_ok());
        reload()
            .await?
            .propose(&name, Operation::Active(false))?
            .apply(&db, false, &token)
            .await?;
        ensure!(redis_login(&db, &name, &next).await.is_err());
        reload()
            .await?
            .propose(&name, Operation::Active(true))?
            .apply(&db, false, &token)
            .await?;
        ensure!(redis_login(&db, &name, &next).await.is_ok());
        Ok::<_, anyhow::Error>(())
    }
    .await;
    reload()
        .await?
        .propose(&name, Operation::Remove)?
        .apply(&db, false, &token)
        .await?;
    ensure!(!reload().await?.names.contains(&name));
    run
}

async fn mongo_login(
    uri: &Url,
    database: &str,
    name: &str,
    password: &SecretString,
) -> Result<Database> {
    let mut conf = ConnectionConfig::from_uri("Account test", uri.as_str())?;
    conf.username = Some(name.to_owned());
    conf.uri_options = Some(format!("authSource={database}"));
    let server = MongoDriver::connect(&conf, Some(password.expose_secret()), None, None).await?;
    server.mongo_database().context("MongoDB")
}

#[tokio::test]
#[ignore = "scripts/docker-tests.py mongodb"]
async fn test_should_manage_live_mongo_users_and_roles() -> Result<()> {
    let uri = fixture("mongodb")?;
    let db = temporary().await?;
    let name = format!("qa-{:x}", getrandom::u64()?);
    let password = generated();
    let realm = Realm::connected(&db).context("MongoDB")?;
    let Realm::Mongo(database) = &realm else {
        bail!("wrong realm")
    };
    let token = CancellationToken::new();
    let admin = Realm::Mongo("admin".into())
        .read(&db, Some("qa"), &token)
        .await?;
    ensure!(admin.selected.as_ref().is_some_and(|user| user.protected));
    assert!(admin.propose("qa", Operation::Remove).is_err());
    let reload = || realm.read(&db, Some(&name), &token);
    let read = Role::new(database, "read")?;
    let write = Role::new(database, "readWrite")?;
    let draft = reload().await?.propose(
        &name,
        Operation::CreateMongo {
            role: read.clone(),
            password: password.clone(),
        },
    )?;
    assert!(!format!("{draft:?}").contains(password.expose_secret()));
    assert!(draft.apply(&db, true, &token).await.is_err());
    draft.apply(&db, false, &token).await?;
    let run = async {
        let cached = reload().await?;
        assert!(
            cached
                .propose(&name, Operation::Grant(read.clone()))
                .is_err()
        );
        assert!(
            cached
                .propose(&name, Operation::Revoke(write.clone()))
                .is_err()
        );
        let conn = mongo_login(&uri, database, &name, &password).await?;
        conn.run_command(doc! {"find":&name,"limit":1}).await?;
        ensure!(
            conn.run_command(doc! {"insert":&name,"documents":[{"a":1}]})
                .await
                .is_err()
        );
        let stale = cached.propose(&name, Operation::Remove)?;
        cached
            .propose(&name, Operation::Grant(write.clone()))?
            .apply(&db, false, &token)
            .await?;
        ensure!(stale.apply(&db, false, &token).await.is_err());
        let conn = mongo_login(&uri, database, &name, &password).await?;
        conn.run_command(doc! {"insert":&name,"documents":[{"a":1}]})
            .await?;
        reload()
            .await?
            .propose(&name, Operation::Revoke(write))?
            .apply(&db, false, &token)
            .await?;
        let latest = reload().await?;
        let Details::Mongo(person) = &latest
            .selected
            .as_ref()
            .context("new user missing")?
            .details
        else {
            bail!("wrong account")
        };
        assert_eq!(person.roles, vec![read]);
        assert_eq!(person.mechanisms, ["SCRAM-SHA-256"]);
        let rotated = generated();
        latest
            .propose(&name, Operation::Password(rotated.clone()))?
            .apply(&db, false, &token)
            .await?;
        let conn = mongo_login(&uri, database, &name, &rotated).await?;
        conn.run_command(doc! {"find":&name,"limit":1}).await?;
        ensure!(
            conn.run_command(doc! {"insert":&name,"documents":[{"a":2}]})
                .await
                .is_err()
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    reload()
        .await?
        .propose(&name, Operation::Remove)?
        .apply(&db, false, &token)
        .await?;
    ensure!(!reload().await?.names.contains(&name));
    db.driver
        .mongo_database()
        .context("MongoDB")?
        .run_command(doc! {"drop":&name})
        .await?;
    run
}

//! Validate the rows visible to a separate session without owner privileges.
use sqlx::query_scalar;

use super::*;
use crate::studio::access::policy::{Action as Change, Command, Condition, Security, Test};

fn condition(test: Test, value: &str) -> Condition {
    Condition {
        column: "account".into(),
        test,
        value: value.into(),
    }
}

async fn visible(reader: &NetworkDriver) -> Result<Vec<i32>> {
    let pool = reader.postgres_pool().context("missing reader pool")?;
    Ok(query_scalar("SELECT id FROM qa_protected ORDER BY id")
        .fetch_all(pool)
        .await?)
}

#[tokio::test]
#[ignore = "scripts/docker-tests.py postgres"]
async fn test_should_enforce_live_postgres_row_security() -> Result<()> {
    let uri = fixture_uri()?;
    let db = temporary().await?;
    let admin = db.driver.postgres_pool().context("requires PostgreSQL")?;
    let token = CancellationToken::new();
    let name = format!("qa_policy_{:x}", getrandom::u64()?);
    let secret = password()?;
    let create = Login::new(&db, None, &name, "", secret.clone())?;
    create.apply(&db, false, &token).await?;
    let user = access::list(&db)
        .await?
        .entries
        .into_iter()
        .find(|p| create.matches(p))
        .context("missing role")?;
    db.driver
        .execute_sql("CREATE TABLE qa_protected(id int PRIMARY KEY, account text NOT NULL)")
        .await?;
    query("INSERT INTO qa_protected VALUES (1,$1),(2,'other'),(3,$2)")
        .bind(&name)
        .bind("D'Angelo\\West")
        .execute(admin)
        .await?;
    let grant = access::sql_with_options(
        &db,
        Action::Grant,
        Some(&user),
        "qa_protected",
        &["SELECT".into(), "INSERT".into()].into(),
        "",
        false,
    )?;
    db.driver.execute_sql(&grant).await?;
    let reader = sign_in(&uri, &name, &secret).await?;
    let read = || Security::load(&db, user.clone(), "qa_protected".into(), &token);
    let table = read().await?;
    ensure!(!table.enabled && table.policies.is_empty());
    assert_eq!(visible(&reader).await?, [1, 2, 3]);
    let enable = table.review(&db, Change::Enable)?;
    ensure!(enable.apply(&db, true, &token).await.is_err());
    enable.apply(&db, false, &token).await?;
    assert!(visible(&reader).await?.is_empty());
    let locked = read().await?;
    let create = locked.review(
        &db,
        Change::Create {
            name: "own rows".into(),
            command: Command::All,
            restrictive: false,
            condition: condition(Test::CurrentUser, ""),
        },
    )?;
    let stale = locked.review(&db, Change::Disable)?;
    create.apply(&db, false, &token).await?;
    ensure!(stale.apply(&db, false, &token).await.is_err());
    assert_eq!(visible(&reader).await?, [1]);
    reader
        .execute_sql("INSERT INTO qa_protected VALUES (4,CURRENT_USER)")
        .await?;
    ensure!(
        reader
            .execute_sql("INSERT INTO qa_protected VALUES (5,'other')")
            .await
            .is_err()
    );
    assert_eq!(visible(&reader).await?, [1, 4]);
    let existing = read().await?;
    let predicate = existing.review(
        &db,
        Change::Replace {
            index: 0,
            condition: condition(Test::Equal, "D'Angelo\\West"),
        },
    )?;
    predicate.apply(&db, false, &token).await?;
    assert_eq!(visible(&reader).await?, [3]);
    let restricted = read().await?;
    let narrow = restricted.review(
        &db,
        Change::Create {
            name: "extra requirement".into(),
            command: Command::Read,
            restrictive: true,
            condition: condition(Test::Equal, "' OR true --"),
        },
    )?;
    narrow.apply(&db, false, &token).await?;
    assert!(visible(&reader).await?.is_empty());
    let rows = read().await?;
    ensure!(rows.policies.len() == 2 && rows.policies.first().is_some_and(|p| p.restrictive));
    for action in [
        Change::Remove(0),
        Change::Force,
        Change::Release,
        Change::Remove(0),
        Change::Disable,
    ] {
        read()
            .await?
            .review(&db, action)?
            .apply(&db, false, &token)
            .await?;
    }
    assert_eq!(visible(&reader).await?, [1, 2, 3, 4]);
    drop(reader);
    db.driver.execute_sql("DROP TABLE qa_protected").await?;
    let remove = access::sql_with_options(
        &db,
        Action::Drop,
        Some(&user),
        "",
        &Default::default(),
        "",
        false,
    )?;
    db.driver.execute_sql(&remove).await?;
    Ok(())
}

//! Create an Oracle account, sign in with it and change its grants on a disposable server.
use super::*;
use crate::{engine::oracle::driver::OracleDriver, studio::checks::scratch};

async fn sign_in(user: &str, password: &SecretString) -> Result<OracleDriver> {
    let mut config =
        ConnectionConfig::from_uri("disposable", &env::var("TABULA_TEST_STUDIO_URI")?)?;
    config.username = Some(user.into());
    OracleDriver::connect(&config, Some(password.expose_secret()), None, None, None).await
}

#[tokio::test]
#[ignore = "scripts/docker-tests.py oracle"]
async fn live_oracle_logins_grants_and_system_privileges() -> Result<()> {
    let db = scratch("TABULA_TEST_STUDIO_URI").await?;
    let token = CancellationToken::new();
    let name = format!("TABULA_{:X}", getrandom::u64()?);
    let secret = password()?;
    let create = Login::new(&db, None, &name.to_lowercase(), "", secret.clone())?;
    assert_eq!(create.label(), name, "unquoted names are upper case");
    for bad in ["1name", "a\"b", "a;b", ""] {
        assert!(Login::new(&db, None, bad, "", secret.clone()).is_err());
    }
    assert!(Login::new(&db, None, "x", "", SecretString::from("a\"b")).is_err());
    assert!(create.apply(&db, true, &token).await.is_err());
    create.apply(&db, false, &token).await?;
    let again = create.apply(&db, false, &token).await.err();
    assert!(again.is_some_and(|error| error.to_string().contains("已存在")));

    let people = access::list(&db).await?;
    assert!(!people.limited);
    assert!(
        people
            .entries
            .iter()
            .any(|p| p.category == "角色" && p.name == "CONNECT")
    );
    let find = |name: &str| {
        people
            .entries
            .iter()
            .find(|person| person.name == name)
            .cloned()
            .with_context(|| format!("missing {name}"))
    };
    let who = find(&name)?;
    for (kept, reason) in [("SYS", "自带的账户"), ("QA", "当前登录账户")] {
        let reset = Login::new(&db, Some(&find(kept)?), "", "", secret.clone())?;
        let error = reset.apply(&db, false, &token).await.err().context(kept)?;
        assert!(error.to_string().contains(reason), "{kept}: {error:#}");
    }

    let run = async |sql: &str| db.driver.execute_sql(sql).await.map(drop);
    run(
        "CREATE TABLE \"Grant Me\" (id NUMBER PRIMARY KEY, \"Note It\" VARCHAR2(20)); CREATE \
         SEQUENCE grant_seq; CREATE FUNCTION grant_fn RETURN NUMBER IS BEGIN RETURN 7; END;",
    )
    .await?;
    let owner = db.rows("SELECT USER FROM DUAL").await?.rows[0][0].display();
    let reader = sign_in(&name, &secret).await?;
    let read = format!("SELECT COUNT(*) FROM {owner}.\"Grant Me\"");
    assert!(reader.execute_sql(&read).await.is_err());

    let load = async |scope: Scope| Matrix::load(&db, who.clone(), scope, &token).await;
    let change = async |scope: Scope, object: &str, right: &'static str, option: bool| {
        let matrix = load(scope.clone()).await?;
        let index = matrix
            .objects
            .iter()
            .position(|o| o.name == object)
            .with_context(|| format!("missing {object}"))?;
        let mut edit = matrix.propose(&db, index, right)?;
        if option {
            edit.toggle(&db);
        }
        assert!(edit.apply(&db, true, &token).await.is_err());
        edit.apply(&db, false, &token)
            .await
            .with_context(|| edit.sql.clone())?;
        assert!(
            edit.apply(&db, false, &token).await.is_err(),
            "stale preview"
        );
        let after = load(scope).await?;
        Ok::<_, anyhow::Error>(after.objects[index].privilege(right))
    };
    assert_eq!(
        change(Scope::Tables, "Grant Me", "SELECT", false).await?,
        Grant::Allowed
    );
    reader.execute_sql(&read).await?;
    assert_eq!(
        change(Scope::Tables, "Grant Me", "SELECT", true).await?,
        Grant::Grantable
    );
    let matrix = load(Scope::Tables).await?;
    assert!(matrix.propose(&db, 0, "SELECT")?.toggle_label().is_none());
    assert_eq!(
        change(Scope::Tables, "Grant Me", "SELECT", false).await?,
        Grant::Absent
    );
    assert!(reader.execute_sql(&read).await.is_err());

    let columns = || Scope::Columns("Grant Me".into());
    assert_eq!(
        change(columns(), "Note It", "UPDATE", false).await?,
        Grant::Allowed
    );
    let refused = load(columns()).await?.propose(&db, 1, "UPDATE");
    assert!(refused.is_err(), "column grants are revoked with the table");
    for (scope, object, right) in [
        (Scope::Sequences, "GRANT_SEQ", "SELECT"),
        (Scope::Functions, "GRANT_FN", "EXECUTE"),
        (Scope::System, "系统权限", "CREATE TABLE"),
    ] {
        assert_eq!(
            change(scope.clone(), object, right, true).await?,
            Grant::Grantable
        );
        assert_eq!(change(scope, object, right, false).await?, Grant::Absent);
    }
    let grants = who.grants(&db).await?;
    let text = grants
        .rows
        .iter()
        .map(|row| row.join(" "))
        .collect::<Vec<_>>();
    assert!(
        text.iter().any(|row| row.contains("CREATE SESSION")),
        "{text:?}"
    );
    assert!(text.iter().any(|row| row.contains("Note It")), "{text:?}");

    let next = password()?;
    Login::new(&db, Some(&who), "", "", next.clone())?
        .apply(&db, false, &token)
        .await?;
    drop(reader);
    assert!(
        sign_in(&name, &secret).await.is_err(),
        "the old password still works"
    );
    let act = async |action: Action, person: Option<&Principal>, role: &str| {
        let sql =
            access::sql_with_options(&db, action, person, "", &Default::default(), role, false)?;
        run(&sql).await.with_context(|| sql.clone())
    };
    act(Action::Lock, Some(&who), "").await?;
    assert!(
        sign_in(&name, &next).await.is_err(),
        "a locked account signed in"
    );
    act(Action::Unlock, Some(&who), "").await?;
    drop(sign_in(&name, &next).await?);

    act(Action::CreateRole, None, "TABULA_READERS").await?;
    act(Action::AddMember, Some(&who), "TABULA_READERS").await?;
    let grants = who.grants(&db).await?;
    assert!(
        grants
            .rows
            .iter()
            .any(|row| row.iter().any(|cell| cell == "TABULA_READERS"))
    );
    act(Action::RemoveMember, Some(&who), "TABULA_READERS").await?;
    let role = Principal {
        name: "TABULA_READERS".into(),
        host: String::new(),
        category: "角色".into(),
        detail: String::new(),
    };
    let matrix = Matrix::load(&db, role.clone(), Scope::Tables, &token).await?;
    matrix
        .propose(&db, 0, "SELECT")?
        .apply(&db, false, &token)
        .await?;
    act(Action::Drop, Some(&role), "").await?;
    // The server ends the sessions above shortly after they close.
    let mut dropped = act(Action::Drop, Some(&who), "").await;
    for _ in 0..20 {
        if dropped.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        dropped = act(Action::Drop, Some(&who), "").await;
    }
    dropped?;
    run("DROP TABLE \"Grant Me\" PURGE; DROP SEQUENCE grant_seq; DROP FUNCTION grant_fn").await
}

//! Exercise both sides of the matrix using the newly provisioned account.
use super::*;

const TABLE: &str = "qa_target";
const PROCEDURE: &str = "qa_scope_procedure";
const FUNCTION: &str = "qa_scope_function";

struct Fixture<'a> {
    db: &'a Source,
    user: &'a Principal,
    reader: &'a NetworkDriver,
    cancel: &'a CancellationToken,
}

impl Fixture<'_> {
    async fn load(&self, scope: &Scope) -> Result<Matrix> {
        Matrix::load(self.db, self.user.clone(), scope.clone(), self.cancel)
            .await
            .with_context(|| format!("reading {scope:?}"))
    }

    async fn grant_cycle(&self, scope: Scope, name: &str, right: &'static str) -> Result<()> {
        let original = self.load(&scope).await?;
        let idx = original
            .objects
            .iter()
            .position(|o| o.name == name)
            .with_context(|| format!("missing {scope:?} item {name}"))?;
        let initial = original.propose(self.db, idx, right)?;
        assert_eq!(initial.before(), Grant::Absent);
        initial
            .apply(self.db, false, self.cancel)
            .await
            .context("grant privilege")?;
        let allowed = self.load(&scope).await?;
        let mut with_option = allowed.propose(self.db, idx, right)?;
        assert_eq!(with_option.before(), Grant::Allowed);
        with_option.toggle(self.db);
        ensure!(with_option.granting() && with_option.sql.contains("WITH GRANT OPTION"));
        with_option
            .apply(self.db, false, self.cancel)
            .await
            .context("grant option")?;
        let grantable = self.load(&scope).await?;
        let mut revoke = grantable.propose(self.db, idx, right)?;
        assert_eq!(revoke.before(), Grant::Grantable);
        revoke.toggle(self.db);
        if self.db.driver.mysql_pool().is_some() {
            assert!(
                revoke.sql.starts_with("REVOKE GRANT OPTION ON")
                    || revoke.sql.starts_with("REVOKE GRANT OPTION\n")
            );
            assert!(revoke.warning().is_some());
            assert_eq!(grantable.remove_option(self.db, idx)?.sql, revoke.sql);
        } else {
            assert!(revoke.sql.starts_with("REVOKE GRANT OPTION FOR"));
        }
        revoke
            .apply(self.db, false, self.cancel)
            .await
            .context("remove only grant option")?;
        let allowed = self.load(&scope).await?;
        let revoke = allowed.propose(self.db, idx, right)?;
        assert_eq!(revoke.before(), Grant::Allowed);
        revoke
            .apply(self.db, false, self.cancel)
            .await
            .context("revoke privilege")?;
        let current = self.load(&scope).await?;
        assert_eq!(current.objects[idx].privilege(right), Grant::Absent);
        Ok(())
    }

    async fn columns(&self) -> Result<()> {
        let scope = Scope::Columns(TABLE.into());
        let columns = self.load(&scope).await?;
        let idx = columns
            .objects
            .iter()
            .position(|o| o.name == "public data")
            .context("missing quoted column")?;
        let read = columns.propose(self.db, idx, "SELECT")?;
        read.apply(self.db, false, self.cancel).await?;
        let name = crate::db::quote_identifier(&self.db.kind, "public data");
        self.reader
            .execute_sql(&format!("SELECT {name} FROM qa_target"))
            .await?;
        ensure!(
            self.reader
                .execute_sql("SELECT private_data FROM qa_target")
                .await
                .is_err(),
            "private column became readable"
        );
        let allowed = self.load(&scope).await?;
        assert_eq!(allowed.objects[idx].privilege("SELECT"), Grant::Allowed);
        allowed
            .propose(self.db, idx, "SELECT")?
            .apply(self.db, false, self.cancel)
            .await?;
        self.grant_cycle(scope, "public data", "UPDATE").await
    }

    async fn mysql(&self, uri: &Url, password: &SecretString) -> Result<()> {
        self.grant_cycle(Scope::Functions, FUNCTION, "EXECUTE")
            .await
            .context("function")?;
        self.grant_cycle(Scope::Procedures, PROCEDURE, "ALTER ROUTINE")
            .await
            .context("procedure")?;
        self.grant_cycle(Scope::Database, "tabula_sandbox", "CREATE TEMPORARY TABLES")
            .await
            .context("database")?;
        let original = self.load(&Scope::Database).await?;
        let select = original.propose(self.db, 0, "SELECT")?;
        select.apply(self.db, false, self.cancel).await?;
        let read = "SELECT private_data FROM qa_target";
        ensure!(
            self.reader.execute_sql(read).await.is_err(),
            "existing session unexpectedly reloaded its default database privileges"
        );
        let fresh = sign_in(uri, &self.user.name, password).await?;
        fresh
            .execute_sql(read)
            .await
            .context("new login with database-level grant")?;
        self.reader.execute_sql("USE tabula_sandbox").await?;
        self.reader
            .execute_sql(read)
            .await
            .context("existing login after re-selecting database")?;
        ensure!(
            self.reader
                .execute_sql("SELECT * FROM tabulaXsandbox.qa_lookalike")
                .await
                .is_err(),
            "database name treated as a wildcard"
        );
        self.load(&Scope::Database)
            .await?
            .propose(self.db, 0, "SELECT")?
            .apply(self.db, false, self.cancel)
            .await?;
        fresh.execute_sql("USE tabula_sandbox").await?;
        ensure!(
            fresh.execute_sql(read).await.is_err(),
            "database grant was not revoked"
        );
        let tables = self.load(&Scope::Tables).await?;
        let i = tables
            .objects
            .iter()
            .position(|o| o.name == TABLE)
            .context("missing table")?;
        let stale = tables.propose(self.db, i, "INSERT")?;
        let mut select = tables.propose(self.db, i, "SELECT")?;
        select.toggle(self.db);
        select.apply(self.db, false, self.cancel).await?;
        let tables = self.load(&Scope::Tables).await?;
        tables
            .propose(self.db, i, "SELECT")?
            .apply(self.db, false, self.cancel)
            .await?;
        let residual = self.load(&Scope::Tables).await?;
        assert!(residual.objects[i].shared_option);
        assert!(residual.propose(self.db, i, "INSERT")?.warning().is_some());
        ensure!(
            stale.apply(self.db, false, self.cancel).await.is_err(),
            "stale preview ignored a residual grant option"
        );
        residual
            .remove_option(self.db, i)?
            .apply(self.db, false, self.cancel)
            .await?;
        assert!(!self.load(&Scope::Tables).await?.objects[i].shared_option);
        Ok(())
    }

    async fn pg(&self) -> Result<()> {
        self.grant_cycle(Scope::Schema, "public", "USAGE")
            .await
            .context("schema")?;
        self.grant_cycle(Scope::Database, "tabula_sandbox", "CONNECT")
            .await
            .context("database")?;
        self.grant_cycle(Scope::Sequences, "qa_scope_sequence", "USAGE")
            .await
            .context("sequence")?;
        self.grant_cycle(Scope::Procedures, "qa_scope_procedure()", "EXECUTE")
            .await
            .context("procedure")?;
        self.grant_cycle(Scope::Functions, "qa_scope_function(int4)", "EXECUTE")
            .await
            .context("function")?;
        let routines = self.load(&Scope::Functions).await?;
        let i = routines
            .objects
            .iter()
            .position(|o| o.name == "qa_scope_function(text)")
            .context("missing overload")?;
        let proposal = routines.propose(self.db, i, "EXECUTE")?;
        self.db
            .driver
            .execute_sql("DROP FUNCTION qa_scope_function(text)")
            .await?;
        self.db
            .driver
            .execute_sql(
                "CREATE FUNCTION qa_scope_function(text) RETURNS int LANGUAGE SQL AS 'SELECT 3'",
            )
            .await?;
        ensure!(
            proposal.apply(self.db, false, self.cancel).await.is_err(),
            "a new OID received an old grant"
        );
        Ok(())
    }
}

pub(super) async fn check(
    db: &Source,
    user: &Principal,
    reader: &NetworkDriver,
    cancel: &CancellationToken,
    uri: &Url,
    password: &SecretString,
) -> Result<()> {
    let mysql = db.driver.mysql_pool().is_some();
    let (create, drop): (&[&str], &[&str]) = if mysql {
        (
            &[
                "CREATE TABLE qa_target (`public data` int, private_data int)",
                "CREATE FUNCTION qa_scope_function() RETURNS INT DETERMINISTIC RETURN 1",
                "CREATE PROCEDURE qa_scope_procedure() SELECT 1",
                "CREATE DATABASE tabulaXsandbox",
                "CREATE TABLE tabulaXsandbox.qa_lookalike(id int)",
            ],
            &[
                "DROP DATABASE tabulaXsandbox",
                "DROP PROCEDURE qa_scope_procedure",
                "DROP FUNCTION qa_scope_function",
            ],
        )
    } else {
        (
            &[
                r#"CREATE TABLE qa_target ("public data" int, private_data int)"#,
                "CREATE SEQUENCE qa_scope_sequence",
                "CREATE FUNCTION qa_scope_function(int) RETURNS int LANGUAGE SQL AS 'SELECT 1'",
                "CREATE FUNCTION qa_scope_function(text) RETURNS int LANGUAGE SQL AS 'SELECT 2'",
                "CREATE PROCEDURE qa_scope_procedure() LANGUAGE SQL AS 'SELECT 1'",
            ],
            &[
                "DROP SEQUENCE qa_scope_sequence",
                "DROP FUNCTION qa_scope_function(int)",
                "DROP FUNCTION qa_scope_function(text)",
                "DROP PROCEDURE qa_scope_procedure()",
            ],
        )
    };
    for sql in create {
        db.driver.execute_sql(sql).await?;
    }
    let fixture = Fixture {
        db,
        user,
        reader,
        cancel,
    };
    fixture.columns().await.context("column rights")?;
    if mysql {
        fixture.mysql(uri, password).await?;
    } else {
        fixture.pg().await?;
    }
    for sql in drop {
        db.driver.execute_sql(sql).await?;
    }
    db.driver.execute_sql("DROP TABLE qa_target").await?;
    Ok(())
}

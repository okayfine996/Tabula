//! Statements that may run where nothing is allowed to write.
//!
//! This check is the first of two. The second is [`DatabaseDriver::read_only_query`], in which the
//! server refuses writes. The first keeps out statements that end the read-only state or write
//! outside the tables, which a server can allow.
//!
//! [`DatabaseDriver::read_only_query`]: super::DatabaseDriver::read_only_query
use anyhow::{Result, ensure};

use super::sql_splitter::{is_write_statement_with_kind, split_sql_with_kind, words};
use crate::{config::connection::DatabaseKind, i18n::tr};

/// Any other statement counts as a write, also one that is unknown.
const READS: [&str; 5] = ["SELECT", "WITH", "VALUES", "TABLE", "SHOW"];

/// The one statement in `sql`, if it reads.
///
/// # Errors
///
/// If there is more than one statement, or if it could write.
pub fn read_statement(kind: &DatabaseKind, sql: &str) -> Result<String> {
    let mut statements = split_sql_with_kind(sql, Some(kind));
    ensure!(statements.len() == 1, tr("一次只能运行一条语句"));
    let statement = statements.remove(0);
    let words = words(&statement);
    ensure!(
        words
            .first()
            .is_some_and(|word| READS.contains(&word.as_str()))
            && !is_write_statement_with_kind(&statement, Some(kind)),
        tr("只能运行查询。该语句会写入，或无法判断它是否写入")
    );
    Ok(statement)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_only_accept_one_statement_that_reads() {
        use DatabaseKind::{Clickhouse, MariaDb, Mysql, Postgres, Sqlite};
        for kind in [Sqlite, Postgres, Mysql, MariaDb, Clickhouse] {
            for sql in [
                "SELECT 1",
                " -- why\nselect * from t where note = 'delete; drop';",
                "WITH a AS (SELECT 1 AS n) SELECT n FROM a",
                "(SELECT 1) UNION (SELECT 2)",
            ] {
                assert!(read_statement(&kind, sql).is_ok(), "{kind:?}: {sql}");
            }
            for sql in [
                "",
                "-- nothing",
                "SELECT 1; SELECT 2",
                "SELECT 1; DELETE FROM t",
                "DELETE FROM t",
                "WITH a AS (DELETE FROM t RETURNING *) SELECT * FROM a",
                "SET TRANSACTION READ WRITE",
                "COMMIT",
                "BEGIN",
                "CALL p()",
                "DO $$ BEGIN END $$",
                "COPY t TO PROGRAM 'sh'",
                "PRAGMA query_only = off",
                "VACUUM INTO 'x'",
                "ATTACH 'x' AS y",
                "LOCK TABLE t",
                "EXPLAIN ANALYZE DELETE FROM t",
                "HANDLER t OPEN",
                "FLUSH TABLES",
                "KILL 1",
            ] {
                assert!(read_statement(&kind, sql).is_err(), "{kind:?}: {sql}");
            }
        }
        for sql in [
            "SELECT * FROM t INTO OUTFILE '/tmp/x'",
            "SELECT * INTO DUMPFILE '/tmp/x' FROM t",
            "SELECT 1 /*!50000 INTO OUTFILE '/tmp/x' */",
        ] {
            assert!(read_statement(&Mysql, sql).is_err(), "{sql}");
        }
        assert!(read_statement(&Postgres, "SELECT * INTO other FROM t").is_err());
        assert!(read_statement(&Postgres, "SELECT pg_terminate_backend(1)").is_err());
    }
}

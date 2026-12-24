//! Checks a statement before its plan is read. The engine writes the command and draws the plan.
use anyhow::{Context, Result, ensure};

use crate::{
    config::connection::DatabaseKind,
    db::{
        QueryResultSet,
        sql_splitter::{is_write_statement_with_kind, split_sql_with_kind, words},
    },
    i18n::tr,
};

pub mod outline;

/// The command that returns the plan of a statement.
///
/// # Errors
///
/// If the engine has no plans, or if reading the plan could change data.
pub fn explain_sql(kind: &DatabaseKind, sql: &str, analyze: bool) -> Result<String> {
    let explain = kind
        .engine()
        .explain()
        .with_context(|| tr("该数据库没有执行计划"))?;
    if !kind.is_sql() {
        return explain.command(sql, analyze);
    }
    let statements = split_sql_with_kind(sql, Some(kind));
    let [statement] = statements.as_slice() else {
        anyhow::bail!("Explain one SQL statement at a time");
    };
    let plans_write = !analyze
        && explain.plans_writes()
        && matches!(
            words(statement).first().map(String::as_str),
            Some("INSERT" | "UPDATE" | "DELETE")
        );
    ensure!(
        plans_write || is_read(kind, statement),
        "Execution plans are available for read queries (or non-ANALYZE DML)"
    );
    explain.command(statement, analyze)
}

fn is_read(kind: &DatabaseKind, statement: &str) -> bool {
    matches!(
        words(statement).first().map(String::as_str),
        Some("SELECT" | "WITH" | "VALUES")
    ) && !is_write_statement_with_kind(statement, Some(kind))
}

/// Whether [`profile_sql`] works for the engine.
pub fn can_profile(kind: &DatabaseKind) -> bool {
    kind.engine()
        .explain()
        .is_some_and(|explain| explain.profile("SELECT 1").is_some())
}

/// Runs one query with the server's statement profiler and shows how long each stage took.
///
/// # Errors
///
/// If the engine has no profiler, or if the text is not a single read query.
pub fn profile_sql(kind: &DatabaseKind, sql: &str) -> Result<String> {
    ensure!(
        can_profile(kind),
        tr("只有 MySQL 和 MariaDB 提供 SHOW PROFILE")
    );
    let statements = split_sql_with_kind(sql, Some(kind));
    let [statement] = statements.as_slice() else {
        anyhow::bail!(tr("一次只能剖析一条语句"));
    };
    ensure!(is_read(kind, statement), tr("只能剖析查询语句"));
    kind.engine()
        .explain()
        .and_then(|explain| explain.profile(statement))
        .with_context(|| tr("只有 MySQL 和 MariaDB 提供 SHOW PROFILE"))
}

/// Draws the plan in the results of [`explain_sql`].
pub fn render_plan(kind: &DatabaseKind, results: &[QueryResultSet]) -> Option<String> {
    kind.engine().explain()?.render(results)
}

/// Whether a line of a drawn plan reads a whole table.
pub fn is_expensive_scan(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    if line.trim_start().starts_with("scan ")
        && (line.contains("using index ")
            || line.contains("using covering index ")
            || line.contains("constant row"))
    {
        return false;
    }
    line.contains("seq scan")
        || line.contains("full table scan")
        || line.contains("access all")
        || line.trim_start().starts_with("scan ")
        || line.contains("table scan")
        || line.contains("clustered index scan")
        || line.contains("collscan")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::db::{Column, value::DbValue};

    fn result(column: &str, value: DbValue) -> QueryResultSet {
        QueryResultSet {
            columns: vec![Column {
                name: column.into(),
            }],
            rows: Arc::new(vec![vec![value]]),
            affected_rows: 0,
        }
    }

    #[test]
    fn explains_only_one_read_statement_and_rejects_analyze_on_sqlite() {
        assert_eq!(
            explain_sql(&DatabaseKind::Postgres, "SELECT 1", true).unwrap(),
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT 1"
        );
        assert!(explain_sql(&DatabaseKind::Postgres, "SELECT 1; SELECT 2", false).is_err());
        assert_eq!(
            explain_sql(&DatabaseKind::Postgres, "DELETE FROM users", false).unwrap(),
            "EXPLAIN (FORMAT JSON) DELETE FROM users"
        );
        assert!(explain_sql(&DatabaseKind::Postgres, "DELETE FROM users", true).is_err());
        assert!(explain_sql(&DatabaseKind::Sqlite, "SELECT 1", true).is_err());
    }

    #[test]
    fn test_should_keep_mariadb_plan_statistics_and_block_writes() -> anyhow::Result<()> {
        let kind = DatabaseKind::MariaDb;
        assert_eq!(
            explain_sql(&kind, "SELECT 1", true)?,
            "ANALYZE FORMAT=JSON SELECT 1"
        );
        assert_eq!(
            explain_sql(&DatabaseKind::Mysql, "SELECT 1", true)?,
            "EXPLAIN ANALYZE SELECT 1"
        );
        for sql in [
            "DELETE FROM records",
            "WITH q AS (SELECT 1) UPDATE t SET x=1",
            "SELECT 1 INTO OUTFILE 'test.csv'",
        ] {
            assert!(explain_sql(&kind, sql, true).is_err());
        }
        let data = serde_json::json!({"query_block": {"r_total_time_ms":1.25,"nested_loop":[
            {"table":{"table_name":"sales","rows":42,"r_rows":12,"r_loops":3,"r_table_time_ms":0.5}}
        ]}});
        let rendered = render_plan(&kind, &[result("ANALYZE", DbValue::Text(data.to_string()))])
            .ok_or_else(|| anyhow::anyhow!("missing plan"))?;
        let plan = outline::Plan::parse(rendered);
        assert_eq!(plan.nodes[0].duration, Some(1.25));
        assert_eq!(plan.nodes[2].rows, Some(42.));
        assert_eq!(plan.nodes[2].actual, Some(12.));
        assert!(plan.nodes[2].detail.contains("loops 3"));
        Ok(())
    }

    #[test]
    fn postgres_json_plan_renders_tree_cost_rows_and_actual_time() {
        let plan = serde_json::json!([{
            "Plan": {
                "Node Type": "Hash Join",
                "Total Cost": 12.5,
                "Plan Rows": 7,
                "Actual Total Time": 0.75,
                "Plans": [{
                    "Node Type": "Seq Scan",
                    "Relation Name": "users",
                    "Total Cost": 4.0,
                    "Plan Rows": 7
                }]
            }
        }]);
        let output = render_plan(
            &DatabaseKind::Postgres,
            &[result("QUERY PLAN", DbValue::Json(plan.to_string()))],
        )
        .unwrap();

        assert!(output.contains("Hash Join · cost 12.50 · rows 7 · actual 0.750 ms"));
        assert!(output.contains("  Seq Scan on users · cost 4.00 · rows 7"));
        assert!(is_expensive_scan("  Seq Scan on users"));
    }

    #[test]
    fn mysql_and_sqlite_plans_keep_access_details_and_scan_detection() {
        let plan = serde_json::json!({
            "query_block": {
                "cost_info": { "query_cost": "2.0" },
                "table": {
                    "table_name": "users",
                    "access_type": "ALL",
                    "rows_examined_per_scan": 12
                }
            }
        });
        let mysql = render_plan(
            &DatabaseKind::Mysql,
            &[result("EXPLAIN", DbValue::Json(plan.to_string()))],
        )
        .unwrap();
        assert!(mysql.contains("users · access ALL · rows/scan 12"));
        assert!(mysql.contains("Query block · cost 2.0"));
        assert!(is_expensive_scan("users · access ALL"));

        let sqlite = QueryResultSet {
            columns: vec![
                Column { name: "id".into() },
                Column {
                    name: "parent".into(),
                },
                Column {
                    name: "detail".into(),
                },
            ],
            rows: Arc::new(vec![
                vec![
                    DbValue::Int(0),
                    DbValue::Int(0),
                    DbValue::Text("SCAN users".into()),
                ],
                vec![
                    DbValue::Int(1),
                    DbValue::Int(0),
                    DbValue::Text("SEARCH roles USING INDEX roles_pk".into()),
                ],
            ]),
            affected_rows: 0,
        };
        let sqlite = render_plan(&DatabaseKind::Sqlite, &[sqlite]).unwrap();
        assert!(sqlite.contains("SCAN users\n  SEARCH roles USING INDEX roles_pk"));
        assert!(is_expensive_scan("SCAN users"));
        assert!(is_expensive_scan("Clustered Index Scan · users"));
        assert!(!is_expensive_scan("Index Seek · users"));
    }
}

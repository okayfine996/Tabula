//! Watch expressions, conditions and assignments for a paused PL/pgSQL frame.
//!
//! The debugger extension only reads and writes whole variables, so an expression runs on a
//! separate connection in a read-only transaction, with the variables it names bound as columns.
use sqlx::AssertSqlSafe;

use super::*;
use crate::{
    config::connection::DatabaseKind,
    db::quote_identifier,
    i18n::{tf, tr},
};

pub const MAX_EXPRESSION: usize = 500;
pub const MAX_WATCHES: usize = 20;
/// Longer values arrive shortened, so an expression must not use them.
const MAX_VALUE: usize = 8192;

/// The value of a watch expression, or why it has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watch {
    pub expression: String,
    pub value: Result<Option<String>, String>,
}

/// # Errors
/// Returns an error when the expression is empty or too long.
pub fn check(expression: &str) -> Result<()> {
    ensure!(!expression.trim().is_empty(), tr("请输入表达式"));
    ensure!(
        expression.len() <= MAX_EXPRESSION && !expression.contains('\0'),
        tr("表达式过长或含有无效字符")
    );
    Ok(())
}

/// Whether `expression` names `variable`. A name inside a literal also counts, which only adds an
/// unused column.
fn mentions(expression: &str, variable: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let (text, name) = (expression.to_lowercase(), variable.to_lowercase());
    text.match_indices(&name).any(|(at, _)| {
        let before = text.get(..at).and_then(|s| s.chars().next_back());
        let after = text.get(at + name.len()..).and_then(|s| s.chars().next());
        !before.is_some_and(word) && !after.is_some_and(word)
    })
}

/// The variables that `expression` names. The innermost declaration comes last in `variables` and
/// hides the others.
///
/// # Errors
/// Returns an error when a value arrived shortened.
pub(super) fn referenced<'a>(
    expression: &str,
    variables: &'a [Variable],
) -> Result<Vec<&'a Variable>> {
    let mut found: Vec<&Variable> = vec![];
    for variable in variables.iter().rev() {
        if found.iter().any(|v| v.name == variable.name) || !mentions(expression, &variable.name) {
            continue;
        }
        ensure!(
            variable
                .value
                .as_ref()
                .is_none_or(|v| v.chars().count() <= MAX_VALUE),
            tf!(
                "变量 {} 的值过长，不能用于表达式",
                "The value of variable {} is too long for an expression",
                variable.name
            )
        );
        found.push(variable);
    }
    Ok(found)
}

/// The query for an expression and the values to bind, in order.
fn query(expression: &str, variables: &[Variable]) -> Result<(String, Vec<Option<String>>)> {
    let mut columns: Vec<String> = vec![];
    let mut values = vec![];
    for variable in referenced(expression, variables)? {
        ensure!(
            !matches!(variable.data_type.as_str(), "" | "record" | "-" | "???"),
            tf!(
                "变量 {} 没有固定类型，不能用于表达式",
                "Variable {} has no fixed type and cannot be used in an expression",
                variable.name
            )
        );
        values.push(variable.value.clone().filter(|v| v != "NULL"));
        columns.push(format!(
            "${}::text::{} AS {}",
            values.len(),
            variable.data_type,
            quote_identifier(&DatabaseKind::Postgres, &variable.name)
        ));
    }
    // The line break ends a trailing comment in the expression.
    let sql = format!(
        "SELECT ({expression}\n)::text FROM (SELECT {}) AS debug_frame",
        if columns.is_empty() {
            "1 AS debug_empty".to_owned()
        } else {
            columns.join(", ")
        }
    );
    Ok((sql, values))
}

/// Evaluates one expression without changing data.
pub(super) async fn value(
    conn: &mut PgConnection,
    namespace: &str,
    expression: &str,
    variables: &[Variable],
) -> Result<Option<String>> {
    check(expression)?;
    let (sql, values) = query(expression, variables)?;
    sqlx::raw_sql("BEGIN READ ONLY; SET LOCAL statement_timeout='2s'")
        .execute(&mut *conn)
        .await?;
    let result = async {
        sqlx::query(
            "SELECT pg_catalog.set_config('search_path', pg_catalog.quote_ident($1), true)",
        )
        .bind(namespace)
        .execute(&mut *conn)
        .await?;
        let mut statement = sqlx::query_scalar::<_, Option<String>>(AssertSqlSafe(sql));
        for value in values {
            statement = statement.bind(value);
        }
        statement.fetch_one(&mut *conn).await
    }
    .await;
    sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await?;
    result.map_err(|error| match error.as_database_error() {
        Some(error) => anyhow::anyhow!("{}", error.message()),
        None => error.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variable(name: &str, data_type: &str, value: &str) -> Variable {
        Variable {
            name: name.into(),
            data_type: data_type.into(),
            value: Some(value.into()),
            line: 1,
            constant: false,
        }
    }

    #[test]
    fn test_should_bind_only_the_innermost_named_variables() -> Result<()> {
        let list = [
            variable("total", "integer", "1"),
            variable("Total 2", "text", "x"),
            variable("total", "bigint", "NULL"),
            variable("row_data", "record", "(1)"),
        ];
        let (sql, values) = query("TOTAL > 3 -- note", &list)?;
        assert_eq!(
            sql,
            "SELECT (TOTAL > 3 -- note\n)::text FROM (SELECT $1::text::bigint AS \"total\") AS \
             debug_frame"
        );
        assert_eq!(values, [None]);
        assert!(query("subtotal", &list)?.1.is_empty());
        assert!(query("row_data IS NULL", &list).is_err());
        assert!(check(" ").is_err() && check(&"x".repeat(501)).is_err());
        Ok(())
    }
}

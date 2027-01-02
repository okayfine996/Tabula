//! Local database tools, independent from GPUI views.
pub mod builder;
pub mod bulk;
pub mod changes;

pub mod debugger;
pub mod dictionary;
pub(crate) mod evidence;
pub(crate) mod graphics;
pub mod jobs;
pub mod library;

pub mod parameters;

pub mod access;
pub mod agent;
pub mod assistant;
pub mod charts;
pub mod collections;
pub mod compare;
pub mod mail;
pub mod maintenance;
pub mod model;
pub mod mongo;
pub mod monitor;
pub mod object;
pub mod profile;
pub mod redis;
pub mod search;
pub mod server_backup;
pub mod synthesis;
pub mod transfer;

use crate::{
    config::connection::{ConnectionConfig, DatabaseKind},
    db::{
        carried_name, listed_name, quote_identifier,
        sql_splitter::{self, FormatProfile, format_sql_with_profile},
        table_identifier,
        value::DbValue,
    },
    i18n::{count_text, tf, tr},
};

/// The longest definition of a view that is easy to read on one line, in bytes.
const MAX_LINE: usize = 80;
/// The longest query that Tabula saves with a chart, in bytes.
const MAX_QUERY: usize = 65_536;

pub fn relational(kind: &DatabaseKind) -> bool {
    kind.is_relational()
}

pub fn object_name(kind: &DatabaseKind, namespace: &str, table: &str) -> String {
    if kind.rules().text.qualified && !namespace.is_empty() {
        return format!(
            "{}.{}",
            quote_identifier(kind, namespace),
            quote_identifier(kind, table)
        );
    }
    table_identifier(kind, table)
}

pub fn text_literal(kind: &DatabaseKind, value: &str) -> String {
    crate::import::sql_literal(&DbValue::Text(value.into()), kind)
}

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use tokio_util::sync::CancellationToken;

use crate::db::{DatabaseDriver, QueryResultSet, schema::TableSchema};

#[derive(Clone)]
pub struct Source {
    pub driver: Arc<dyn DatabaseDriver>,
    pub kind: DatabaseKind,
    pub namespace: String,
}

impl Source {
    pub fn object(&self, name: &str) -> String {
        object_name(&self.kind, &self.namespace, name)
    }

    /// The statement that creates a view, to read. MySQL keeps it as one long line.
    pub async fn view_definition(&self, name: &str) -> Result<String> {
        let sql = self.driver.describe_view(&self.namespace, name).await?;
        if sql.len() <= MAX_LINE || sql.trim().contains('\n') {
            return Ok(sql);
        }
        Ok(format_sql_with_profile(
            &sql,
            Some(&self.kind),
            &FormatProfile::standard(),
        ))
    }

    pub async fn schema(&self, name: &str) -> Result<TableSchema> {
        self.driver
            .describe_table(&self.namespace, name)
            .await
            .with_context(|| {
                tf!(
                    "无法读取 {name} 的结构",
                    "Cannot read the structure of {name}"
                )
            })
    }

    pub async fn rows(&self, sql: &str) -> Result<QueryResultSet> {
        self.driver
            .execute_object_sql(sql)
            .await?
            .into_iter()
            .next()
            .context(tr("查询没有返回结果集"))
    }

    pub fn limited(&self, projection: &str, from: &str, limit: usize) -> String {
        let (head, tail) = self.kind.rules().row_range(Some(limit as u64), None);
        format!("SELECT{head} {projection}\nFROM {from}{tail}")
    }
}

/// The namespace of a connection. The server names it if the configuration does not.
///
/// # Errors
///
/// If the server has no usable schema.
pub async fn namespace(config: &ConnectionConfig, driver: &dyn DatabaseDriver) -> Result<String> {
    let namespace = config.catalog_namespace();
    if !config.kind.spans_schemas() || !namespace.is_empty() {
        return Ok(namespace.into());
    }
    driver
        .current_schema()
        .await?
        .context(tr("当前连接没有可用的架构"))
}

pub fn check_cancel(cancel: &CancellationToken) -> Result<()> {
    ensure!(!cancel.is_cancelled(), tr("操作已取消"));
    Ok(())
}

pub fn html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
async fn demo() -> Result<Source> {
    Ok(Source {
        driver: Arc::new(crate::db::demo::open().await?),
        kind: DatabaseKind::Sqlite,
        namespace: "main".into(),
    })
}

impl Source {
    pub async fn sample(&self, table: &str, limit: usize) -> Result<Sample> {
        ensure!((1..=100_000).contains(&limit), tr("样本大小超出范围"));
        let set = self
            .driver
            .query_page(crate::db::PageQueryRequest {
                table: table.into(),
                schema: (!self.namespace.is_empty()).then(|| self.namespace.clone()),
                limit: limit as u32 + 1,
                offset: 0,
                order_by: Vec::new(),
                where_clause: None,
            })
            .await?;
        Ok(Sample::new(table.to_string(), set, limit))
    }

    /// Runs one query that only reads and keeps its first `limit` rows.
    ///
    /// # Errors
    /// Returns an error when `sql` is not a single `SELECT`, or when it fails.
    pub async fn query_sample(&self, sql: &str, limit: usize) -> Result<Sample> {
        ensure!((1..=100_000).contains(&limit), tr("样本大小超出范围"));
        let statement = single_query(&self.kind, sql)?;
        Ok(Sample::new(
            tr("自定义查询").into(),
            self.rows(&statement).await?,
            limit,
        ))
    }
}

/// Checks that `sql` is one `SELECT` that changes nothing, and returns it.
///
/// # Errors
/// Returns an error for scripts, for statements that write and for overlong text.
pub fn single_query(kind: &DatabaseKind, sql: &str) -> Result<String> {
    ensure!(sql.len() <= MAX_QUERY, tr("查询超过 64 KiB"));
    let mut statements = sql_splitter::split_sql_with_kind(sql, Some(kind));
    let statement = statements.pop().context(tr("请输入查询语句"))?;
    ensure!(statements.is_empty(), tr("只能使用一条查询语句"));
    let words = sql_splitter::top_level_words(&statement);
    ensure!(
        words
            .first()
            .is_some_and(|word| matches!(word.as_str(), "SELECT" | "WITH"))
            && !words.iter().any(|word| word == "INTO")
            && !sql_splitter::is_unsafe_statement_with_kind(&statement, Some(kind)),
        tr("只能使用不修改数据的 SELECT 查询")
    );
    Ok(statement)
}

#[derive(Clone)]
pub struct Sample {
    pub label: String,
    pub set: QueryResultSet,
    pub len: usize,
}
impl Sample {
    pub fn new(label: String, set: QueryResultSet, limit: usize) -> Self {
        let len = set.rows.len().min(limit);
        Self { label, set, len }
    }
    pub fn partial(&self) -> bool {
        self.set.rows.len() > self.len
    }
    pub fn rows(&self) -> &[Vec<DbValue>] {
        &self.set.rows[..self.len]
    }
    pub fn summary(&self) -> String {
        let prefix = if self.partial() { tr("前 ") } else { "" };
        tf!(
            "{} · {prefix}{} 行 · {} 列",
            "{} · Rows: {prefix}{} · Columns: {}",
            self.label,
            count_text(self.len),
            self.set.columns.len()
        )
    }
}

pub fn number(v: &DbValue) -> Option<f64> {
    match v {
        DbValue::Int(n) => Some(*n as f64),
        DbValue::Float(n) => Some(*n),
        DbValue::Text(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
}
/// Writes a number for display, with a comma between each three digits of its whole part.
pub fn decimal(n: f64) -> String {
    if n == 0. {
        "0".into()
    } else if !n.is_finite() {
        "—".into()
    } else if n.abs() < 0.0001 || n.abs() >= 1e13 {
        format!("{n:.4e}")
    } else {
        let text = format!("{n:.4}");
        let text = text.trim_end_matches('0').trim_end_matches('.');
        let digits = text.trim_start_matches('-');
        let whole = digits.split('.').next().unwrap_or(digits);
        if whole.len() < 4 {
            return text.to_owned();
        }
        let sign = if n < 0. { "-" } else { "" };
        let fraction = digits.strip_prefix(whole).unwrap_or_default();
        format!("{sign}{}{fraction}", count_text(whole))
    }
}

pub fn short_value(v: &DbValue) -> String {
    let label = match v {
        DbValue::Bytes(bytes) => return tf!("二进制 · {} B", "Binary · {} B", bytes.len()),
        DbValue::Text(s) if s.is_empty() => return tr("（空字符串）").to_owned(),
        DbValue::Text(s) | DbValue::Json(s) | DbValue::DateTime(s) => s,
        _ => return v.display(),
    };
    let mut chars = label.chars();
    let mut brief = chars
        .by_ref()
        .take(96)
        .collect::<String>()
        .replace(['\n', '\r', '\t'], " ");
    if chars.next().is_some() {
        brief.push('…');
    }
    brief
}
#[cfg(test)]
pub(crate) mod checks;

#[cfg(test)]
mod number_tests {
    use super::decimal;

    #[test]
    fn test_should_group_the_digits_of_a_number() {
        for (number, text) in [
            (0., "0"),
            (999.5, "999.5"),
            (-9999.5, "-9,999.5"),
            (45_948.5, "45,948.5"),
            (-1_234_567.25, "-1,234,567.25"),
            (0.125, "0.125"),
        ] {
            assert_eq!(decimal(number), text);
        }
    }
}

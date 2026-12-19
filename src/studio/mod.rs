//! Local database tools, independent from GPUI views.
pub mod builder;
pub mod bulk;
pub mod changes;

pub mod debugger;
pub mod dictionary;
pub mod jobs;
pub mod library;

pub mod parameters;

pub mod access;
pub mod assistant;
pub mod charts;
pub mod collections;
pub mod compare;
pub mod maintenance;
pub mod model;
pub mod mongo;
pub mod monitor;
pub mod object;
pub mod profile;
pub mod redis;
pub mod search;
pub mod synthesis;
pub mod transfer;

use crate::{
    config::connection::DatabaseKind,
    db::{quote_identifier, table_identifier, value::DbValue},
};

pub fn relational(kind: &DatabaseKind) -> bool {
    matches!(
        kind,
        DatabaseKind::Sqlite
            | DatabaseKind::Postgres
            | DatabaseKind::Mysql
            | DatabaseKind::SqlServer
    )
}

pub fn object_name(kind: &DatabaseKind, namespace: &str, table: &str) -> String {
    if matches!(kind, DatabaseKind::Postgres | DatabaseKind::Mysql) && !namespace.is_empty() {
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

    pub async fn schema(&self, name: &str) -> Result<TableSchema> {
        self.driver
            .describe_table(&self.namespace, name)
            .await
            .with_context(|| format!("无法读取 {name} 的结构"))
    }

    pub async fn rows(&self, sql: &str) -> Result<QueryResultSet> {
        self.driver
            .execute_object_sql(sql)
            .await?
            .into_iter()
            .next()
            .context("查询没有返回结果集")
    }

    pub fn limited(&self, projection: &str, from: &str, limit: usize) -> String {
        match self.kind {
            DatabaseKind::SqlServer => format!("SELECT TOP ({limit}) {projection}\nFROM {from}"),
            _ => format!("SELECT {projection}\nFROM {from}\nLIMIT {limit}"),
        }
    }
}

pub fn check_cancel(cancel: &CancellationToken) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "操作已取消");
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
        ensure!((1..=100_000).contains(&limit), "样本大小超出范围");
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
        let prefix = if self.partial() { "前 " } else { "" };
        format!(
            "{} · {prefix}{} 行 · {} 列",
            self.label,
            self.len,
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
pub fn decimal(n: f64) -> String {
    if n == 0. {
        "0".into()
    } else if !n.is_finite() {
        "—".into()
    } else if n.abs() < 0.0001 || n.abs() >= 1e13 {
        format!("{n:.4e}")
    } else {
        format!("{n:.4}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

pub fn short_value(v: &DbValue) -> String {
    let label = match v {
        DbValue::Bytes(bytes) => return format!("二进制 · {} B", bytes.len()),
        DbValue::Text(s) if s.is_empty() => return "（空字符串）".to_owned(),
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

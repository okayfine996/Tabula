//! Build a reviewable, destination-bound batch. No work is applied while the
//! source is being inspected. The same generated statements go to the preview,
//! file export and the driver's transactional writer.
#[cfg(test)]
use std::sync::Arc;

use anyhow::{Context, Result, ensure};

use super::{Source, table_identifier};
use crate::{
    db::{schema::TableSchema, value::DbValue},
    i18n::{count_text, tf, tr},
    import,
};

#[derive(Clone)]
pub struct Destination {
    pub db: Source,
    pub label: String,
    pub read_only: bool,
}

/// The rows that are inserted, updated, deleted, the same and kept, without those that are zero.
pub(super) fn row_counts(counts: [usize; 5]) -> Vec<String> {
    let [inserts, updates, deletes, unchanged, retained] = counts;
    let count = |n: usize, text: fn(String) -> String| (n > 0).then(|| text(count_text(n)));
    [
        count(inserts, |n| tf!("新增 {n}", "{n} inserted")),
        count(updates, |n| tf!("更新 {n}", "{n} updated")),
        count(deletes, |n| tf!("删除 {n}", "{n} deleted")),
        count(unchanged, |n| tf!("相同 {n}", "{n} same")),
        count(retained, |n| tf!("保留 {n}", "{n} kept")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

pub struct Plan {
    pub target: Destination,
    pub table: TableSchema,
    pub create: Option<String>,
    pub statements: Vec<String>,
    pub inserts: usize,
    pub updates: usize,
    pub deletes: usize,
    pub unchanged: usize,
    pub retained: usize,
    pub differences: Vec<Change>,
    pub data: Option<crate::db::QueryResultSet>,
    bytes: usize,
}

pub struct Change {
    pub action: &'static str,
    pub key: String,
    pub before: String,
    pub after: String,
}

impl Plan {
    pub fn new(target: Destination, table: TableSchema, create: Option<String>) -> Self {
        Self {
            target,
            table,
            create,
            statements: vec![],
            inserts: 0,
            updates: 0,
            deletes: 0,
            unchanged: 0,
            retained: 0,
            differences: vec![],
            data: None,
            bytes: 0,
        }
    }

    pub fn title(&self) -> String {
        format!("{}  /  {}", self.target.label, self.table.name)
    }

    pub fn summary(&self) -> String {
        let prefix = if self.create.is_some() {
            tr("新建表 · ")
        } else {
            ""
        };
        let counts = row_counts([
            self.inserts,
            self.updates,
            self.deletes,
            self.unchanged,
            self.retained,
        ]);
        if counts.is_empty() {
            return format!("{prefix}{}", tr("没有记录"));
        }
        format!("{prefix}{}", counts.join(" · "))
    }
    pub fn is_empty(&self) -> bool {
        self.statements.is_empty() && self.create.is_none()
    }

    pub fn sql(&self, limit: usize) -> String {
        let mut s = String::new();
        for statement in self.create.iter().chain(&self.statements).take(limit) {
            s.push_str(statement.trim_end_matches(';'));
            s.push_str(";\n");
        }
        s
    }

    fn push(&mut self, verb: &str, sql: String) -> Result<()> {
        let kind = &self.target.db.kind;
        let data = kind.data()?;
        let original = format!("{verb} {}", table_identifier(kind, &self.table.name));
        let sql = data.undeclared(sql);
        let tail = sql
            .strip_prefix(&original)
            .context(tr("生成的语句与当前目标表不一致"))?;
        let object = self.target.db.object(&self.table.name);
        let sql = data.declared(format!("{verb} {object}{tail}"));
        self.bytes += sql.len();
        ensure!(
            self.bytes <= 64 * 1024 * 1024,
            tr("生成的 SQL 超过 64 MiB，请缩小范围或使用文件导出")
        );
        self.statements.push(sql);
        Ok(())
    }

    pub fn insert(&mut self, columns: &[String], row: &[DbValue]) -> Result<()> {
        let sql = import::build_insert_statements(
            &self.target.db.kind,
            &self.table.name,
            columns,
            &[row.to_vec()],
            &self.table,
            import::ConflictStrategy::Abort,
        )?
        .remove(0);
        self.push("INSERT INTO", sql)?;
        self.inserts += 1;
        Ok(())
    }

    pub fn update(&mut self, columns: &[String], old: &[DbValue], new: &[DbValue]) -> Result<()> {
        let sql = import::build_update_row_statement(
            &self.target.db.kind,
            &self.table.name,
            columns,
            old,
            new,
            &self.table,
        )?;
        self.push("UPDATE", sql)?;
        self.updates += 1;
        Ok(())
    }
    pub fn delete(&mut self, columns: &[String], old: &[DbValue]) -> Result<()> {
        let sql = import::build_delete_row_statement(
            &self.target.db.kind,
            &self.table.name,
            columns,
            old,
            &self.table,
        )?;
        self.push("DELETE FROM", sql)?;
        self.deletes += 1;
        Ok(())
    }

    pub async fn apply(&self) -> Result<u64> {
        ensure!(!self.is_empty(), tr("没有需要执行的变更"));
        ensure!(!self.target.read_only, tr("目标连接为只读"));
        let db = &self.target.db;
        ensure!(
            db.driver.supports_transactions(),
            tr("目标数据库不支持事务")
        );
        db.driver.ensure_can_reopen()?;
        if let Some(ddl) = &self.create {
            ensure!(
                !db.driver
                    .list_tables(&db.namespace)
                    .await?
                    .contains(&self.table.name),
                tr("目标表已经存在，请重新预览")
            );
            if !db.kind.info().transactional_ddl {
                // The DDL commits implicitly. Do not pretend that it rolls
                // back with DML, or delete a table to compensate for a failure.
                db.driver.execute_object_sql(ddl).await?;
                db.driver
                    .ensure_atomic_import_target(&self.table.name)
                    .await?;
                if self.statements.is_empty() {
                    return Ok(0);
                }
                return db
                    .driver
                    .execute_transaction(&self.statements)
                    .await
                    .context(tr("建表已生效，数据写入失败，请检查目标表"));
            }
            let mut statements = Vec::with_capacity(self.statements.len() + 1);
            statements.push(ddl.clone());
            statements.extend(self.statements.iter().cloned());
            return db.driver.execute_transaction(&statements).await;
        }
        let tables = db.driver.list_tables(&db.namespace).await?;
        ensure!(
            tables.contains(&self.table.name),
            tr("目标表已移除，请重新预览")
        );
        let current = db.schema(&self.table.name).await?;
        ensure!(
            serde_json::to_vec(&current.columns)? == serde_json::to_vec(&self.table.columns)?,
            tr("目标表字段或主键已改变，请重新比较")
        );
        db.driver
            .ensure_atomic_import_target(&self.table.name)
            .await?;
        db.driver.execute_transaction(&self.statements).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::demo;
    #[tokio::test]
    async fn stale_update_rolls_back_earlier_insert_and_blocks_read_only() -> Result<()> {
        let db = demo().await?;
        let table = db.schema("categories").await?;
        let columns = vec!["id".to_owned(), "name".to_owned()];
        let old = db
            .rows("SELECT * FROM categories ORDER BY id LIMIT 1")
            .await?;
        let mut plan = Plan::new(
            Destination {
                db: db.clone(),
                label: "temp".into(),
                read_only: false,
            },
            table,
            None,
        );
        plan.insert(
            &columns,
            &[DbValue::Int(8000), DbValue::Text("added".into())],
        )?;
        plan.update(
            &columns,
            &old.rows[0],
            &[old.rows[0][0].clone(), DbValue::Text("changed".into())],
        )?;
        let mut plan = Arc::new(plan);
        Arc::get_mut(&mut plan).unwrap().target.read_only = true;
        assert!(plan.apply().await.is_err());
        Arc::get_mut(&mut plan).unwrap().target.read_only = false;
        db.rows(
            "UPDATE categories SET name='other writer' WHERE id=(SELECT MIN(id) FROM categories)",
        )
        .await?;
        assert!(plan.apply().await.is_err());
        assert!(
            db.rows("SELECT id FROM categories WHERE id=8000")
                .await?
                .rows
                .is_empty()
        );
        Ok(())
    }
}

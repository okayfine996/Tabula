//! A disposable SQLite workspace. The seed and the starter query never run on a
//! saved connection. In particular, a restored editor buffer is never executed.
use anyhow::Result;

use super::DatabaseDriver;
use crate::engine::sqlite::driver::SqliteDriver;

pub const STARTER_SQL: &str = "-- 最近的订单与客户信息
SELECT o.id AS order_id, c.name AS customer, c.city,
       p.name AS product, o.amount, o.status, o.ordered_at
FROM orders AS o
JOIN customers AS c ON c.id = o.customer_id
JOIN products  AS p ON p.id = o.product_id
WHERE o.amount >= 100
ORDER BY o.ordered_at DESC
LIMIT 50;";

pub async fn open() -> Result<SqliteDriver> {
    let db = SqliteDriver::open(":memory:")?;
    db.execute_sql(include_str!("demo.sql")).await?;
    Ok(db)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::{config::connection::DatabaseKind, export, restore};

    #[tokio::test]
    async fn sqlite_dump_restores_rows_views_indexes_and_foreign_keys() -> Result<()> {
        let source = open().await?;
        source
            .execute_sql("UPDATE customers SET notes='备注;''中文'' ' || char(0) || 'x' WHERE id=1")
            .await?;
        let folder = tempfile::tempdir()?;
        let progress = Arc::new(AtomicU64::new(0));
        let (dump, objects, rows) = export::dump_database_sql(
            &source,
            DatabaseKind::Sqlite,
            "main",
            export::SqlDumpMode::StructureAndData,
            folder.path().join("shop.sql"),
            CancellationToken::new(),
            progress.clone(),
        )
        .await?;
        assert_eq!(objects, 10);
        assert_eq!(rows, progress.load(Ordering::Relaxed));
        let target = Arc::new(SqliteDriver::open(":memory:")?);
        target.execute_sql("PRAGMA foreign_keys = ON").await?;
        let (sender, receiver) = tokio::sync::watch::channel(0);
        let statements = restore::restore_sql_file(
            dump,
            target.clone(),
            DatabaseKind::Sqlite,
            sender,
            CancellationToken::new(),
            false,
        )
        .await?;
        assert_eq!(statements, *receiver.borrow());
        assert_eq!(statements, rows + objects as u64 + 3);
        assert_eq!(
            source.list_indexes("main").await?,
            target.list_indexes("main").await?
        );
        assert_eq!(
            source.list_views("main").await?,
            target.list_views("main").await?
        );
        assert_eq!(
            source.list_tables("main").await?,
            target.list_tables("main").await?
        );
        assert!(
            target.execute_sql("PRAGMA foreign_key_check").await?[0]
                .rows
                .is_empty()
        );
        for name in source
            .list_tables("main")
            .await?
            .into_iter()
            .chain(source.list_views("main").await?)
        {
            let sql = format!("SELECT * FROM \"{name}\" ORDER BY 1");
            assert_eq!(
                source.execute_sql(&sql).await?[0].rows,
                target.execute_sql(&sql).await?[0].rows,
                "{name}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn example_data_is_queryable_editable_and_disposable() {
        let db = open().await.unwrap();
        let result = db.execute_sql(STARTER_SQL).await.unwrap().remove(0);
        assert_eq!(result.rows.len(), 50);
        assert_eq!(result.columns[0].name, "order_id");
        assert!(db.list_tables("main").await.unwrap().len() >= 6);
        assert!(
            db.list_views("main")
                .await
                .unwrap()
                .contains(&"order_details".to_owned())
        );
        assert_eq!(
            db.describe_table("main", "orders")
                .await
                .unwrap()
                .foreign_keys
                .len(),
            2
        );
        db.execute_sql("DELETE FROM orders WHERE id = 10425")
            .await
            .unwrap();
        let next = open().await.unwrap();
        assert_eq!(
            db.count_rows("orders", None).await.unwrap() + 1,
            next.count_rows("orders", None).await.unwrap()
        );
    }
}

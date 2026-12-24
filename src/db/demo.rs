//! A disposable SQLite workspace. The seed and the starter query never run on a
//! saved connection. In particular, a restored editor buffer is never executed.
//!
//! The text values follow the language of the interface. `demo.sql` has them in Chinese, and
//! [`ENGLISH_VALUES`] replaces them, so both languages have the same ids, amounts and dates.
use anyhow::Result;

use super::DatabaseDriver;
use crate::{
    engine::sqlite::driver::SqliteDriver,
    i18n::{Locale, by_locale, current},
};

macro_rules! starter_sql {
    ($comment:literal) => {
        concat!(
            "-- ",
            $comment,
            "
SELECT o.id AS order_id, c.name AS customer, c.city,
       p.name AS product, o.amount, o.status, o.ordered_at
FROM orders AS o
JOIN customers AS c ON c.id = o.customer_id
JOIN products  AS p ON p.id = o.product_id
WHERE o.amount >= 100
ORDER BY o.ordered_at DESC
LIMIT 50;"
        )
    };
}

const CHINESE_STARTER: &str = starter_sql!("最近的订单与客户信息");
const ENGLISH_STARTER: &str = starter_sql!("Recent orders with customer details");

/// The text literals of `demo.sql` and what replaces them in English.
const ENGLISH_VALUES: &[(&str, &str)] = &[
    // Categories
    ("照明", "Lighting"),
    ("文具", "Stationery"),
    ("桌面配件", "Desk accessories"),
    ("数码", "Electronics"),
    // Customers
    ("周亦然", "Clara Bennett"),
    ("杭州", "London"),
    ("yiran@example.org", "clara@example.org"),
    ("沈清和", "Daniel Hughes"),
    ("上海", "New York"),
    ("qinghe@example.org", "daniel@example.org"),
    (
        r#"{"member":"gold","language":"zh"}"#,
        r#"{"member":"gold","language":"fr"}"#,
    ),
    ("陈若溪", "Sofia Rossi"),
    ("深圳", "Milan"),
    ("ruoxi@example.org", "sofia@example.org"),
    ("林墨", "Oliver Grant"),
    ("广州", "Toronto"),
    ("mo@example.org", "oliver@example.org"),
    ("陆知行", "Hannah Fischer"),
    ("南京", "Berlin"),
    ("zhixing@example.org", "hannah@example.org"),
    ("仅工作日收货", "Deliver on weekdays only"),
    ("王子谦", "Lucas Martin"),
    ("重庆", "Paris"),
    ("ziqian@example.org", "lucas@example.org"),
    ("叶芷晴", "Emma Larsen"),
    ("香港", "Copenhagen"),
    ("zhiqing@example.org", "emma@example.org"),
    ("张晓雨", "Noah Walker"),
    ("北京", "Sydney"),
    ("xiaoyu@example.org", "noah@example.org"),
    ("徐瑾", "Maya Patel"),
    ("苏州", "Singapore"),
    ("jin@example.org", "maya@example.org"),
    ("唐悦", "Ella Murphy"),
    ("成都", "Dublin"),
    ("yue@example.org", "ella@example.org"),
    ("吴悠", "Jonas Berg"),
    ("宁波", "Oslo"),
    ("you@example.org", "jonas@example.org"),
    ("梁嘉文", "Isabel Costa"),
    ("厦门", "Lisbon"),
    ("jiawen@example.org", "isabel@example.org"),
    ("顾远", "Ethan Brooks"),
    ("武汉", "Chicago"),
    ("yuan@example.org", "ethan@example.org"),
    // Products
    ("铝合金支架", "Aluminum stand"),
    ("黄铜签字笔", "Brass pen"),
    ("桌面收纳架", "Desk organizer"),
    ("机械键盘 K3", "Mechanical keyboard K3"),
    ("磨砂台灯", "Frosted desk lamp"),
    ("无线充电座", "Wireless charger"),
    ("胡桃木托盘", "Walnut tray"),
    ("羊毛毡桌垫", "Wool felt desk mat"),
    ("降噪耳机", "Noise-canceling headphones"),
    ("旅行手账", "Travel journal"),
    ("便携阅读灯", "Portable reading light"),
    ("扩展坞 Pro", "Docking station Pro"),
    ("静音鼠标", "Silent mouse"),
    ("磁吸理线器", "Magnetic cable clip"),
    ("显示器挂灯", "Monitor light bar"),
    ("便携音箱", "Portable speaker"),
    ("皮面笔记本", "Leather notebook"),
    // Order status
    ("待付款", "Pending"),
    ("已付款", "Paid"),
    ("已发货", "Shipped"),
    ("已完成", "Completed"),
    ("已退款", "Refunded"),
    // Payment methods
    ("微信支付", "PayPal"),
    ("支付宝", "Bank transfer"),
    ("银行卡", "Credit card"),
];

/// The starter query in the language of the interface.
pub fn starter_sql() -> &'static str {
    by_locale(CHINESE_STARTER, ENGLISH_STARTER)
}

/// Whether the text is the starter query without any change, in either language.
pub fn is_starter_sql(sql: &str) -> bool {
    [CHINESE_STARTER, ENGLISH_STARTER].contains(&sql)
}

/// Opens a new sample store in the language of the interface.
pub async fn open() -> Result<SqliteDriver> {
    open_in(current()).await
}

async fn open_in(locale: Locale) -> Result<SqliteDriver> {
    let db = SqliteDriver::open(":memory:")?;
    db.execute_sql(&seed(locale)).await?;
    Ok(db)
}

fn seed(locale: Locale) -> String {
    let chinese = include_str!("demo.sql").to_owned();
    match locale {
        Locale::ZhCn => chinese,
        Locale::EnUs => ENGLISH_VALUES.iter().fold(chinese, |sql, (zh, en)| {
            sql.replace(&format!("'{zh}'"), &format!("'{en}'"))
        }),
    }
}

/// Whether nothing was written to an open sample store since it was created.
pub async fn is_untouched(store: &dyn DatabaseDriver) -> Result<bool> {
    const WRITES: &str = "SELECT total_changes(), schema_version FROM pragma_schema_version";
    let fresh = open().await?.execute_sql(WRITES).await?;
    let used = store.execute_sql(WRITES).await?;
    Ok(fresh
        .iter()
        .map(|set| &set.rows)
        .eq(used.iter().map(|set| &set.rows)))
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::{config::connection::DatabaseKind, export, i18n::set_current, restore};

    fn has_han(text: &str) -> bool {
        text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
    }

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
    async fn test_should_have_the_same_store_in_both_languages() -> Result<()> {
        let chinese = open_in(Locale::ZhCn).await?;
        let english = open_in(Locale::EnUs).await?;
        let tables = chinese.list_tables("main").await?;
        assert_eq!(tables, english.list_tables("main").await?);
        for name in tables.into_iter().chain(chinese.list_views("main").await?) {
            let sql = format!("SELECT * FROM \"{name}\" ORDER BY 1");
            let zh = chinese.execute_sql(&sql).await?.remove(0);
            let en = english.execute_sql(&sql).await?.remove(0);
            assert!(
                !en.rows.iter().flatten().any(|v| has_han(&v.display())),
                "{name}"
            );
            if name == "sales_by_city" {
                // The view sorts by the name of the city, which differs.
                assert_eq!(zh.rows.len(), en.rows.len());
                continue;
            }
            assert_eq!(zh.rows.len(), en.rows.len(), "{name}");
            for (zh, en) in zh.rows.iter().flatten().zip(en.rows.iter().flatten()) {
                let translated = ENGLISH_VALUES
                    .iter()
                    .find(|(source, _)| *source == zh.display())
                    .map(|(_, english)| (*english).to_owned());
                assert_eq!(
                    translated.unwrap_or_else(|| zh.display()),
                    en.display(),
                    "{name}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn test_should_replace_every_chinese_value_once() {
        let chinese = seed(Locale::ZhCn);
        assert!(!has_han(&seed(Locale::EnUs)));
        for (index, (zh, en)) in ENGLISH_VALUES.iter().enumerate() {
            assert!(
                chinese.contains(&format!("'{zh}'")),
                "{zh} is not in the seed"
            );
            let later = &ENGLISH_VALUES[index + 1..];
            assert!(
                !later.iter().any(|(_, other)| other == en),
                "{en} is used twice"
            );
        }
    }

    #[test]
    fn test_should_offer_the_starter_query_in_the_interface_language() {
        assert_eq!(starter_sql(), CHINESE_STARTER);
        set_current(Locale::EnUs);
        assert_eq!(starter_sql(), ENGLISH_STARTER);
        set_current(Locale::ZhCn);
        assert!(!has_han(ENGLISH_STARTER));
        assert!(is_starter_sql(CHINESE_STARTER) && is_starter_sql(ENGLISH_STARTER));
        assert!(!is_starter_sql(&format!(
            "{ENGLISH_STARTER} DELETE FROM orders;"
        )));
    }

    #[tokio::test]
    async fn test_should_notice_writes_to_the_store() -> Result<()> {
        for write in [
            "UPDATE orders SET amount = 1 WHERE id = 10425",
            "CREATE TABLE extra (id INTEGER)",
        ] {
            let store = open_in(Locale::EnUs).await?;
            store.execute_sql(starter_sql()).await?;
            assert!(is_untouched(&store).await?);
            store.execute_sql(write).await?;
            assert!(!is_untouched(&store).await?, "{write}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn example_data_is_queryable_editable_and_disposable() {
        let db = open().await.unwrap();
        let result = db.execute_sql(starter_sql()).await.unwrap().remove(0);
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

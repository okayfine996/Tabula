//! Compares the names in the SQL of a reply with the database.
//!
//! A name is only called missing when that is certain, and the SQL only passes when every name
//! was found. Everything else is unverified, with a reason. Nothing from the reply is run.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use futures_util::{StreamExt, stream};
use tokio::time::timeout;

use super::{SCHEMA_READS, tables::MAX_TABLES};
use crate::{
    config::connection::DatabaseKind,
    db::{
        schema::TableSchema,
        sql_tools::names::{Doubt, Name, Names, TableRef, resolve},
        value::DbValue,
    },
    engine::NameRules,
    i18n::{tf, tr},
    studio::Source,
};

/// Structures by table name.
pub type Structures = Arc<HashMap<String, TableSchema>>;

const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How many names a message lists.
const SHOWN_NAMES: usize = 5;

/// Why a name could not be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// This engine has no tested rules.
    Unsupported,
    Doubt(Doubt),
    OtherSchema,
    /// A table of the system.
    System,
    /// Only a table whose name differs in case is there.
    Case,
    /// A transaction is open, so nothing was read.
    Transaction,
    Busy,
    Unreadable,
    /// The editor has temporary tables or uses another schema.
    Session,
    TooMany,
}

impl Reason {
    fn text(self) -> &'static str {
        match self {
            Self::Unsupported => tr("此数据库暂不支持核对"),
            Self::Doubt(Doubt::Syntax) => tr("SQL 无法解析"),
            Self::Doubt(Doubt::TooLong) => tr("SQL 过长或嵌套过深"),
            Self::Doubt(Doubt::Statement) => tr("含有改变结构或不支持核对的语句"),
            Self::Doubt(Doubt::Derived) => tr("来自子查询、函数或别名"),
            Self::Doubt(Doubt::Path) => tr("名称包含多个部分"),
            Self::OtherSchema => tr("引用了其他架构"),
            Self::System => tr("引用了系统表"),
            Self::Case => tr("表名大小写不同"),
            Self::Transaction => tr("有未结束的事务"),
            Self::Busy => tr("数据库正在使用，请稍后再试"),
            Self::Unreadable => tr("无法读取结构"),
            Self::Session => tr("编辑器会话使用了临时表或其他架构"),
            Self::TooMany => tr("引用的表过多"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Found,
    Missing,
    Unverified(Reason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub range: Range<usize>,
    pub name: String,
    pub status: Status,
}

/// What was found out about one piece of SQL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Review {
    pub findings: Vec<Finding>,
    /// Why parts of the SQL, or all of it, were not read.
    pub skipped: Option<Reason>,
}

/// How a result is shown. The worst one comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    Missing,
    Unverified,
    Passed,
}

impl Review {
    fn skipped(reason: Reason) -> Self {
        Self {
            findings: Vec::new(),
            skipped: Some(reason),
        }
    }

    fn names(&self, wanted: impl Fn(Status) -> bool) -> Vec<&str> {
        let mut seen = HashSet::new();
        let findings = self.findings.iter().filter(|found| wanted(found.status));
        let names = findings.map(|found| found.name.as_str());
        names.filter(|name| seen.insert(*name)).collect()
    }

    /// The result in one line, or `None` if the SQL uses no names.
    pub fn summary(&self) -> Option<(Verdict, String)> {
        let missing = self.names(|status| status == Status::Missing);
        let unverified = self.names(|status| matches!(status, Status::Unverified(_)));
        let reason = self.findings.iter().find_map(|found| match found.status {
            Status::Unverified(reason) => Some(reason),
            Status::Found | Status::Missing => None,
        });
        let doubt = match (reason, self.skipped) {
            (Some(reason), _) => {
                let count = unverified.len();
                Some(tf!(
                    "{count} 个名称无法核对 · {}",
                    "Not checked ({count}) · {}",
                    reason.text()
                ))
            }
            (None, Some(Reason::Unsupported)) => Some(Reason::Unsupported.text().to_owned()),
            (None, Some(reason)) => Some(tf!(
                "部分或全部名称无法核对 · {}",
                "Some or all names not checked · {}",
                reason.text()
            )),
            (None, None) => None,
        };
        if !missing.is_empty() {
            let count = missing.len();
            let mut names = missing
                .into_iter()
                .take(SHOWN_NAMES)
                .collect::<Vec<_>>()
                .join(tr("、"));
            if count > SHOWN_NAMES {
                names.push('…');
            }
            let mut text = tf!(
                "{count} 个名称没有找到：{names}",
                "Not found ({count}): {names}"
            );
            if let Some(doubt) = doubt {
                text.push_str("  ·  ");
                text.push_str(&doubt);
            }
            return Some((Verdict::Missing, text));
        }
        if let Some(doubt) = doubt {
            return Some((Verdict::Unverified, doubt));
        }
        (!self.findings.is_empty()).then(|| (Verdict::Passed, tr("表和列都已找到").to_owned()))
    }
}

/// Compares the SQL of a reply with one database.
pub struct Checker {
    pub source: Source,
    /// The tables and views that the app has listed.
    pub catalog: Vec<String>,
    /// Structures that were read for the question.
    pub known: Structures,
}

impl Checker {
    /// Checks every piece of SQL of one reply. The limit of tables counts for all of them.
    pub async fn check(&self, snippets: Vec<String>) -> Vec<Review> {
        let Some(rules) = self.source.kind.engine().editor().names else {
            let unsupported = |_| Review::skipped(Reason::Unsupported);
            return snippets.into_iter().map(unsupported).collect();
        };
        let kind = self.source.kind.clone();
        let schema = own_schema(&self.source).to_owned();
        let read = tokio::task::spawn_blocking(move || {
            let read = |sql: &String| resolve(sql, &kind, rules, &schema);
            snippets.iter().map(read).collect::<Vec<_>>()
        });
        let Ok(read) = read.await else {
            return Vec::new();
        };
        let tables = self.find_tables(&read, rules).await;
        let wanted = tables
            .iter()
            .flatten()
            .filter_map(|table| table.as_ref().ok().cloned())
            .collect::<BTreeSet<_>>();
        let structures = self.structures(wanted).await;
        read.iter()
            .zip(&tables)
            .map(|(names, tables)| match names {
                Ok(names) => self.compare(names, tables, &structures),
                Err(doubt) => Review::skipped(Reason::Doubt(*doubt)),
            })
            .collect()
    }

    /// Some drivers refuse a second reader even outside a transaction.
    fn unavailable(&self) -> Option<Reason> {
        let driver = &self.source.driver;
        driver.ensure_can_reopen().err().map(|_| {
            if driver.editor_transaction().is_open() {
                Reason::Transaction
            } else {
                Reason::Busy
            }
        })
    }

    /// The listed name of every table, or why there is none.
    async fn find_tables(
        &self,
        read: &[Result<Names, Doubt>],
        rules: &NameRules,
    ) -> Vec<Vec<Result<String, Status>>> {
        let find = |catalog: &[String]| {
            read.iter()
                .map(|names| {
                    let tables = names.iter().flat_map(|names| &names.tables);
                    tables
                        .map(|table| find_table(table, &self.source, catalog, rules))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        let mut found = find(&self.catalog);
        let missing = |status: &Result<String, Status>| *status == Err(Status::Missing);
        if !found.iter().flatten().any(missing) {
            return found;
        }
        // The list can be old, and it leaves out some kinds of relations.
        let reason = if let Some(reason) = self.unavailable() {
            reason
        } else if let Ok(Ok(fresh)) = timeout(READ_TIMEOUT, self.relations(rules)).await {
            return find(&fresh);
        } else {
            Reason::Unreadable
        };
        for status in found.iter_mut().flatten().filter(|status| missing(status)) {
            *status = Err(Status::Unverified(reason));
        }
        found
    }

    /// Reads the names of all relations.
    async fn relations(&self, rules: &NameRules) -> Result<Vec<String>> {
        let Source {
            driver, namespace, ..
        } = &self.source;
        let mut names = driver.list_tables(namespace).await?;
        names.extend(driver.list_views(namespace).await?);
        if let Some(unlisted) = rules.unlisted {
            let result = self.source.rows(&unlisted(namespace)).await?;
            for row in result.rows.iter() {
                match row.first() {
                    Some(DbValue::Text(name)) => names.push(name.clone()),
                    // MySQL can return names as bytes.
                    Some(DbValue::Bytes(name)) => {
                        names.push(String::from_utf8_lossy(name).into_owned());
                    }
                    _ => anyhow::bail!("unexpected name of a relation"),
                }
            }
        }
        Ok(names)
    }

    async fn structures(
        &self,
        wanted: BTreeSet<String>,
    ) -> HashMap<String, Result<TableSchema, Reason>> {
        let unavailable = self.unavailable();
        let read = |(index, table): (usize, String)| async move {
            let schema = if let Some(schema) = self.known.get(&table) {
                Ok(schema.clone())
            } else if index >= MAX_TABLES {
                Err(Reason::TooMany)
            } else if let Some(reason) = unavailable {
                Err(reason)
            } else {
                match timeout(READ_TIMEOUT, self.source.schema(&table)).await {
                    Ok(Ok(schema)) if !schema.columns.is_empty() => Ok(schema),
                    _ => Err(Reason::Unreadable),
                }
            };
            (table, schema)
        };
        stream::iter(wanted.into_iter().enumerate())
            .map(read)
            .buffer_unordered(SCHEMA_READS)
            .collect()
            .await
    }

    fn compare(
        &self,
        names: &Names,
        tables: &[Result<String, Status>],
        structures: &HashMap<String, Result<TableSchema, Reason>>,
    ) -> Review {
        let mut findings = Vec::new();
        for (table, status) in names.tables.iter().zip(tables) {
            let schema = table.schema.iter().map(|schema| schema.text.as_str());
            let parts = schema.chain([table.name.text.as_str()]);
            findings.push(Finding {
                range: table.range.clone(),
                name: parts.collect::<Vec<_>>().join("."),
                status: status.as_ref().err().copied().unwrap_or(Status::Found),
            });
        }
        for column in &names.columns {
            let mut status = match column.doubt {
                Some(doubt) => Status::Unverified(Reason::Doubt(doubt)),
                None => Status::Missing,
            };
            let mut lost = false;
            for table in column.tables.iter().filter_map(|index| tables.get(*index)) {
                let reason = match table {
                    Err(Status::Missing) => {
                        lost = true;
                        continue;
                    }
                    Err(Status::Unverified(reason)) => Some(*reason),
                    Err(Status::Found) => None,
                    Ok(name) => match structures.get(name) {
                        Some(Ok(schema)) if has_column(schema, &column.name, &self.source.kind) => {
                            status = Status::Found;
                            break;
                        }
                        Some(Ok(_)) => None,
                        Some(Err(reason)) => Some(*reason),
                        None => Some(Reason::Unreadable),
                    },
                };
                if let (Status::Missing, Some(reason)) = (status, reason) {
                    status = Status::Unverified(reason);
                }
            }
            // The missing table is reported once, and not again for each of its columns.
            if lost && status != Status::Found {
                continue;
            }
            findings.push(Finding {
                range: column.range.clone(),
                name: column.label.clone(),
                status,
            });
        }
        if self.source.driver.editor_has_own_tables() {
            for found in &mut findings {
                if found.status == Status::Missing {
                    found.status = Status::Unverified(Reason::Session);
                }
            }
        }
        Review {
            findings,
            skipped: (names.skipped > 0).then_some(Reason::Doubt(Doubt::Statement)),
        }
    }
}

fn has_column(schema: &TableSchema, name: &Name, kind: &DatabaseKind) -> bool {
    let mut columns = schema.columns.iter();
    columns.any(|column| name.means(&column.name, kind))
}

/// The schema that a name without a schema means.
fn own_schema(source: &Source) -> &str {
    if source.namespace.is_empty() {
        source.kind.info().default_schema.unwrap_or_default()
    } else {
        &source.namespace
    }
}

fn find_table(
    table: &TableRef,
    source: &Source,
    catalog: &[String],
    rules: &NameRules,
) -> Result<String, Status> {
    let kind = &source.kind;
    if let Some(schema) = &table.schema
        && !schema.means(own_schema(source), kind)
    {
        return Err(Status::Unverified(Reason::OtherSchema));
    }
    let mut same = catalog
        .iter()
        .filter(|listed| table.name.means(listed, kind))
        .peekable();
    if same.peek().is_some() {
        let exact = |listed: &&String| !rules.table_case || **listed == table.name.text;
        return match same.find(exact) {
            Some(listed) => Ok(listed.clone()),
            None => Err(Status::Unverified(Reason::Case)),
        };
    }
    if let Some(doubt) = table.doubt {
        return Err(Status::Unverified(Reason::Doubt(doubt)));
    }
    let name = table.name.text.to_lowercase();
    if table.schema.is_none() && rules.system_tables.contains(&name.as_str()) {
        return Err(Status::Found);
    }
    if rules.system_tables.iter().any(|own| name.starts_with(own)) {
        return Err(Status::Unverified(Reason::System));
    }
    Err(Status::Missing)
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::*;

    async fn check(source: &Source, catalog: &[&str], sql: &[&str]) -> Vec<Review> {
        let checker = Checker {
            source: source.clone(),
            catalog: catalog.iter().map(|name| (*name).to_owned()).collect(),
            known: Structures::default(),
        };
        checker
            .check(sql.iter().map(|sql| (*sql).to_owned()).collect())
            .await
    }

    async fn line(source: &Source, sql: &str) -> String {
        let reviews = check(source, &[], &[sql]).await;
        let shown = reviews.first().and_then(Review::summary);
        shown.map_or_else(String::new, |(verdict, text)| {
            format!("{verdict:?}: {text}")
        })
    }

    /// Statements that are right, and names that are wrong on purpose.
    async fn compare_all(source: &Source, right: &[&str], wrong: &[(&str, &str)]) -> Result<()> {
        for sql in right {
            source
                .driver
                .execute_sql(sql)
                .await
                .with_context(|| format!("the server refuses {sql}"))?;
            assert_eq!(line(source, sql).await, "Passed: 表和列都已找到", "{sql}");
        }
        for (sql, names) in wrong {
            assert!(source.driver.execute_sql(sql).await.is_err(), "{sql}");
            let count = names.split('、').count();
            assert_eq!(
                line(source, sql).await,
                format!("Missing: {count} 个名称没有找到：{names}"),
                "{sql}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_should_compare_names_with_a_real_sqlite_database() -> Result<()> {
        let db = crate::studio::demo().await?;
        for sql in [
            "CREATE TABLE \"Order Items\" (Id INTEGER, \"unit price\" REAL)",
            "CREATE VIEW recent AS SELECT id AS key FROM orders",
            "CREATE VIRTUAL TABLE notes USING fts5(body)",
            "CREATE TEMP TABLE draft (id INTEGER)",
        ] {
            db.driver.execute_sql(sql).await?;
        }
        compare_all(
            &db,
            &[
                "SELECT ID, rowid FROM Orders",
                "SELECT i.id, \"unit price\" FROM \"Order Items\" i",
                "SELECT rank, body FROM notes WHERE notes MATCH 'x'",
                "SELECT key FROM main.recent WHERE key IN (SELECT id FROM orders)",
                "SELECT o.id AS total FROM orders o ORDER BY total",
                "UPDATE orders SET id = id WHERE id < 0",
            ],
            &[
                ("SELECT o.idd FROM orders o", "o.idd"),
                ("SELECT id, nmae FROM orders WHERE idd = 1", "nmae、idd"),
                ("SELECT anything FROM ordr", "ordr"),
                ("SELECT x.id FROM orders o", "x.id"),
                ("INSERT INTO orders (idd) SELECT id FROM orders", "idd"),
            ],
        )
        .await?;
        for (sql, expected) in [
            (
                "SELECT id FROM other.t",
                "2 个名称无法核对 · 引用了其他架构",
            ),
            (
                "SELECT q.x FROM (SELECT 1 AS x) q",
                "1 个名称无法核对 · 来自子查询、函数或别名",
            ),
            ("SELECT FROM", "部分或全部名称无法核对 · SQL 无法解析"),
            ("DROP TABLE orders", "部分或全部名称无法核对"),
        ] {
            let shown = line(&db, sql).await;
            assert!(
                shown.starts_with("Unverified: ") && shown.contains(expected),
                "{sql}: {shown}"
            );
        }
        // A temporary table exists, although its structure cannot be read here.
        assert!(!line(&db, "SELECT id FROM draft").await.contains("没有找到"));
        assert_eq!(line(&db, "SELECT 1").await, "");
        Ok(())
    }

    #[tokio::test]
    async fn test_should_not_call_a_name_missing_without_a_look_at_the_database() -> Result<()> {
        let db = crate::studio::demo().await?;
        // The list still has a table that is gone.
        let reviews = check(&db, &["gone"], &["SELECT id FROM gone"]).await;
        let shown = reviews.first().and_then(Review::summary);
        let expected = "1 个名称无法核对 · 无法读取结构".to_owned();
        assert_eq!(shown, Some((Verdict::Unverified, expected)));

        db.driver.execute_sql("BEGIN").await?;
        for sql in ["SELECT id FROM ordr", "SELECT idd FROM orders"] {
            let reviews = check(&db, &["orders"], &[sql]).await;
            let (verdict, text) = reviews
                .first()
                .and_then(Review::summary)
                .context("no result")?;
            assert_eq!(verdict, Verdict::Unverified, "{sql}");
            assert!(text.ends_with("有未结束的事务"), "{sql}: {text}");
        }
        db.driver.execute_sql("ROLLBACK").await?;
        Ok(())
    }

    #[tokio::test]
    async fn test_should_not_claim_anything_for_engines_without_rules() -> Result<()> {
        let mut db = crate::studio::demo().await?;
        db.kind = DatabaseKind::Oracle;
        assert_eq!(
            line(&db, "SELECT nmae FROM ordr").await,
            "Unverified: 此数据库暂不支持核对"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_should_limit_the_tables_of_one_reply() -> Result<()> {
        let db = crate::studio::demo().await?;
        let names = (0..25).map(|n| format!("t{n:02}")).collect::<Vec<_>>();
        for name in &names {
            let sql = format!("CREATE TABLE {name} (id INTEGER)");
            db.driver.execute_sql(&sql).await?;
        }
        let sql = names
            .iter()
            .map(|name| format!("SELECT id FROM {name}"))
            .collect::<Vec<_>>();
        let sql = sql.iter().map(String::as_str).collect::<Vec<_>>();
        let reviews = check(&db, &[], &sql).await;
        let passed = reviews.iter().filter_map(Review::summary);
        let passed = passed.filter(|(verdict, _)| *verdict == Verdict::Passed);
        assert_eq!(passed.count(), MAX_TABLES);
        let last = reviews.last().and_then(Review::summary);
        assert_eq!(
            last,
            Some((
                Verdict::Unverified,
                "1 个名称无法核对 · 引用的表过多".into()
            ))
        );
        Ok(())
    }

    #[test]
    fn test_should_list_a_few_of_many_missing_names() {
        let finding = |name: String| Finding {
            range: 0..0,
            name,
            status: Status::Missing,
        };
        let review = Review {
            findings: (0..7)
                .chain(0..7)
                .map(|n| finding(format!("c{n}")))
                .collect(),
            skipped: None,
        };
        let expected = "7 个名称没有找到：c0、c1、c2、c3、c4…".to_owned();
        assert_eq!(review.summary(), Some((Verdict::Missing, expected)));
    }

    #[tokio::test]
    #[ignore = "uses a fresh loopback database in scripts/docker-tests.py"]
    async fn live_assistant_compares_names() -> Result<()> {
        let db = crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?;
        match db.kind {
            DatabaseKind::Postgres => compare_postgres(&db).await,
            DatabaseKind::Mysql | DatabaseKind::MariaDb => compare_mysql(&db).await,
            _ => anyhow::bail!("unknown test database"),
        }
    }

    async fn compare_postgres(db: &Source) -> Result<()> {
        for sql in [
            "CREATE TABLE people (id integer PRIMARY KEY, name text, \"Full Name\" text, tags \
             text[])",
            "CREATE TABLE \"Mixed\" (id integer)",
            "CREATE VIEW names AS SELECT id, name FROM people",
            "CREATE MATERIALIZED VIEW totals AS SELECT count(*) AS n FROM people",
            "CREATE SEQUENCE numbers",
            "CREATE EXTENSION IF NOT EXISTS file_fdw",
            "CREATE SERVER files FOREIGN DATA WRAPPER file_fdw",
            "CREATE FOREIGN TABLE outside (line text) SERVER files OPTIONS (filename '/dev/null')",
            "CREATE SCHEMA other_place",
            "CREATE TABLE other_place.hidden (id integer)",
        ] {
            db.driver.execute_sql(sql).await?;
        }
        compare_all(
            db,
            &[
                "SELECT ID, Name, \"Full Name\", ctid, xmin, tableoid FROM People",
                "SELECT p.tags[1], to_json(p), current_user, current_role FROM public.people p",
                "SELECT id FROM \"Mixed\"",
                "SELECT n.name AS label FROM names n JOIN people USING (id) GROUP BY label",
                "INSERT INTO people (id, name) VALUES (1, 'a') ON CONFLICT (id) DO UPDATE SET \
                 name = excluded.name || people.name RETURNING id",
                "UPDATE people p SET name = n.name FROM names n WHERE p.id = n.id AND n.id < 0",
                "DELETE FROM people USING names n WHERE people.id = n.id AND n.id < 0",
                "SELECT normalize(name, NFC), extract(year FROM now()) FROM people",
                "SELECT DISTINCT ON (label) name AS label FROM people ORDER BY label",
                "SELECT name, count(*) FROM people GROUP BY name ORDER BY count DESC",
                "SELECT j.id FROM people JOIN names USING (id) AS j",
            ],
            &[
                ("SELECT nmae FROM people", "nmae"),
                ("SELECT \"Name\" FROM people", "Name"),
                ("SELECT id FROM Mixed", "Mixed"),
                ("SELECT id FROM ordr", "ordr"),
                (
                    "SELECT p.id FROM people p WHERE p.nmae = x.id",
                    "p.nmae、x.id",
                ),
                ("UPDATE people SET nmae = 1", "nmae"),
                ("INSERT INTO people (idd) SELECT id FROM names", "idd"),
                ("SELECT id FROM people ORDER BY total", "total"),
            ],
        )
        .await?;
        for sql in [
            "SELECT n FROM totals",
            "SELECT line FROM outside",
            "SELECT last_value FROM numbers",
            "SELECT id FROM other_place.hidden",
            "SELECT relname FROM pg_class",
            "SELECT sum(id)::int FROM people ORDER BY sum",
            "CREATE TABLE public.audit (id int); INSERT INTO public.audit (id) VALUES (1); SELECT \
             id, ctid FROM audit",
            "CREATE TABLE IF NOT EXISTS people (id int); SELECT name FROM people",
            "CREATE TABLE other_place.people (id int); INSERT INTO other_place.people SELECT id \
             FROM people WHERE name <> ''",
            "SELECT * INTO public.copied FROM people",
        ] {
            db.driver.execute_sql(sql).await?;
            let shown = line(db, sql).await;
            assert!(!shown.contains("没有找到"), "{sql}: {shown}");
        }
        db.driver
            .execute_sql("CREATE TEMP TABLE staging (n int)")
            .await?;
        let shown = line(db, "SELECT n FROM staging").await;
        assert!(shown.starts_with("Unverified"), "{shown}");
        for sql in [
            "DROP TABLE staging, audit, copied",
            "DROP SCHEMA other_place CASCADE",
            "DROP EXTENSION file_fdw CASCADE",
            "DROP SEQUENCE numbers",
            "DROP MATERIALIZED VIEW totals",
            "DROP VIEW names",
            "DROP TABLE \"Mixed\"",
            "DROP TABLE people",
        ] {
            db.driver.execute_sql(sql).await?;
        }
        Ok(())
    }

    async fn compare_mysql(db: &Source) -> Result<()> {
        for sql in [
            "CREATE TABLE people (id integer PRIMARY KEY, name varchar(20), `full name` text, day \
             date, FULLTEXT (`full name`))",
            "CREATE VIEW names AS SELECT id, name FROM people",
        ] {
            db.driver.execute_sql(sql).await?;
        }
        compare_all(
            db,
            &[
                "SELECT ID, Name, `full name`, _rowid FROM people",
                "SELECT 1 FROM dual",
                "SELECT timestampdiff(MONTH, day, utc_date), \"text\", @x, @@version FROM people",
                "SELECT n.name AS label FROM names n JOIN people USING (id) GROUP BY label",
                "INSERT INTO people (id, name) VALUES (1, 'a') ON DUPLICATE KEY UPDATE name = \
                 VALUES(name)",
                "INSERT INTO people SET id = 2, name = 'b'",
                "UPDATE people p JOIN names n ON p.id = n.id SET p.name = n.name WHERE n.id < 0",
                "DELETE p FROM people p JOIN names n ON p.id = n.id WHERE n.id < 0",
                "SELECT id FROM people WHERE MATCH(`full name`) AGAINST ('x')",
                "SELECT id FROM people WHERE name = CURRENT_USER",
            ],
            &[
                ("SELECT nmae FROM people", "nmae"),
                ("SELECT id FROM ordr", "ordr"),
                (
                    "SELECT p.id FROM people p WHERE p.nmae = x.id",
                    "p.nmae、x.id",
                ),
                ("UPDATE people SET nmae = 1", "nmae"),
                ("INSERT INTO people (idd) SELECT id FROM names", "idd"),
                ("SELECT id FROM people ORDER BY total", "total"),
            ],
        )
        .await?;
        for sql in [
            "SELECT id FROM People",
            "SELECT table_name FROM information_schema.tables",
        ] {
            let shown = line(db, sql).await;
            assert!(shown.starts_with("Unverified"), "{sql}: {shown}");
        }
        if db.kind == DatabaseKind::MariaDb {
            for sql in [
                "SELECT seq FROM seq_1_to_10",
                "SELECT id FROM people WHERE name = CURRENT_ROLE",
            ] {
                db.driver.execute_sql(sql).await?;
                let shown = line(db, sql).await;
                assert!(!shown.contains("没有找到"), "{sql}: {shown}");
            }
            db.driver.execute_sql("CREATE SEQUENCE numbers").await?;
            compare_all(db, &["SELECT next_not_cached_value FROM numbers"], &[]).await?;
            db.driver.execute_sql("DROP SEQUENCE numbers").await?;
        }
        for sql in [
            "SELECT count(*) FROM people ORDER BY `count(*)`",
            "CREATE TEMPORARY TABLE staging (n int)",
            "SELECT n FROM staging",
        ] {
            db.driver.execute_sql(sql).await?;
            let shown = line(db, sql).await;
            assert!(!shown.contains("没有找到"), "{sql}: {shown}");
        }
        db.driver.execute_sql("DROP VIEW names").await?;
        db.driver.execute_sql("DROP TABLE people").await?;
        Ok(())
    }
}

//! Database objects and SQL generation. Creating, changing or dropping an
//! object always produces an editor draft for inspection.
use anyhow::{Context, Result, bail, ensure};

use super::{Source, object_name, text_literal};
use crate::{
    config::connection::DatabaseKind as Db,
    db::{QueryResultSet, quote_identifier as quote, value::DbValue},
};
mod catalog;
pub use catalog::list;
mod draft;
pub use draft::{Draft, Event, Operation, Timing};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Table,
    View,
    Materialized,
    Index,
    Trigger,
    Function,
    Procedure,
    Sequence,
    Event,
    Schema,
    Database,
}
impl Kind {
    pub fn available(db: &Db) -> Vec<Self> {
        use Kind::*;
        match db {
            Db::Sqlite => vec![Table, View, Index, Trigger],
            Db::Postgres => vec![
                Table,
                View,
                Materialized,
                Index,
                Trigger,
                Function,
                Procedure,
                Sequence,
                Schema,
                Database,
            ],
            Db::Mysql => vec![
                Table, View, Index, Trigger, Function, Procedure, Event, Database,
            ],
            Db::SqlServer => vec![
                Table, View, Index, Trigger, Function, Procedure, Sequence, Schema, Database,
            ],
            Db::Clickhouse => vec![Table, View, Database],
            _ => vec![],
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Table => "表",
            Self::View => "视图",
            Self::Index => "索引",
            Self::Trigger => "触发器",
            Self::Function => "函数",
            Self::Procedure => "存储过程",
            Self::Sequence => "序列",
            Self::Event => "事件",
            Self::Schema => "模式",
            Self::Database => "数据库",
            Self::Materialized => "物化视图",
        }
    }
    fn keyword(self) -> &'static str {
        match self {
            Self::Table => "TABLE",
            Self::View => "VIEW",
            Self::Index => "INDEX",
            Self::Trigger => "TRIGGER",
            Self::Function => "FUNCTION",
            Self::Procedure => "PROCEDURE",
            Self::Sequence => "SEQUENCE",
            Self::Event => "EVENT",
            Self::Schema => "SCHEMA",
            Self::Database => "DATABASE",
            Self::Materialized => "MATERIALIZED VIEW",
        }
    }
    fn root(self) -> bool {
        matches!(self, Self::Database | Self::Schema)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub kind: Kind,
    pub name: String,
    pub parent: String,
    pub schema: String,
    pub arguments: String,
    pub description: String,
    definition: String,
}
impl Object {
    pub fn display(&self) -> String {
        if matches!(self.kind, Kind::Function | Kind::Procedure) && !self.arguments.is_empty() {
            format!("{}({})", self.name, self.arguments)
        } else if !self.parent.is_empty() {
            format!("{}.{}", self.parent, self.name)
        } else if self.schema.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.schema, self.name)
        }
    }
    fn qualified(&self, db: &Source) -> String {
        if self.kind.root() || db.kind == Db::SqlServer && self.kind == Kind::Index {
            return quote(&db.kind, &self.name);
        }
        let name = if !self.schema.is_empty() {
            format!(
                "{}.{}",
                quote(&db.kind, &self.schema),
                quote(&db.kind, &self.name)
            )
        } else {
            object_name(&db.kind, &db.namespace, &self.name)
        };
        if db.kind == Db::Postgres && matches!(self.kind, Kind::Function | Kind::Procedure) {
            format!("{name}({})", self.arguments)
        } else {
            name
        }
    }
    fn table(&self, db: &Source) -> String {
        if !self.schema.is_empty() {
            format!(
                "{}.{}",
                quote(&db.kind, &self.schema),
                quote(&db.kind, &self.parent)
            )
        } else {
            db.object(&self.parent)
        }
    }
    pub fn drop_sql(&self, db: &Source) -> Result<String> {
        let name = self.qualified(db);
        let key = self.kind.keyword();
        let table = self.table(db);
        match (&db.kind, self.kind) {
            (Db::Mysql, Kind::Index) if self.name == "PRIMARY" => {
                Ok(format!("ALTER TABLE {table} DROP PRIMARY KEY;"))
            }
            (Db::Mysql | Db::SqlServer, Kind::Index) => Ok(format!(
                "DROP INDEX {} ON {table};",
                quote(&db.kind, &self.name)
            )),
            (Db::Postgres, Kind::Trigger) => Ok(format!(
                "DROP TRIGGER {} ON {table};",
                quote(&db.kind, &self.name)
            )),
            _ => Ok(format!("DROP {key} {name};")),
        }
    }
    pub fn can_rename(&self, db: &Db) -> bool {
        match db {
            Db::Postgres => true,
            Db::Sqlite => self.kind == Kind::Table,
            Db::Mysql => {
                matches!(self.kind, Kind::Table | Kind::View)
                    || self.kind == Kind::Index && self.name != "PRIMARY"
            }
            Db::Clickhouse => matches!(self.kind, Kind::Table | Kind::View),
            _ => false,
        }
    }
    pub fn rename_sql(&self, db: &Source, new: &str) -> Result<String> {
        ensure!(self.can_rename(&db.kind), "当前方言不提供此类重命名");
        let dest = identifier(&db.kind, new)?;
        ensure!(new.trim() != self.name, "请填写不同的名称");
        let old = self.qualified(db);
        let keyword = self.kind.keyword();
        Ok(match (&db.kind, self.kind) {
            (Db::Postgres, Kind::Trigger) => format!(
                "ALTER TRIGGER {} ON {} RENAME TO {dest};",
                quote(&db.kind, &self.name),
                self.table(db)
            ),
            (Db::Mysql, Kind::Index) => format!(
                "ALTER TABLE {} RENAME INDEX {} TO {dest};",
                self.table(db),
                quote(&db.kind, &self.name)
            ),
            (Db::Mysql | Db::Clickhouse, _) => {
                format!("RENAME TABLE {old} TO {};", db.object(new.trim()))
            }
            _ => format!("ALTER {keyword} {old} RENAME TO {dest};"),
        })
    }
}
fn identifier(db: &Db, new: &str) -> Result<String> {
    let s = new.trim();
    ensure!(!s.is_empty(), "请输入对象名称");
    ensure!(!s.chars().any(char::is_control), "名称中不能包含控制字符");
    ensure!(
        *db != Db::Postgres || s.len() <= 63,
        "PostgreSQL 标识符最多 63 字节"
    );
    if *db == Db::Mysql {
        ensure!(s.chars().count() <= 64, "MySQL 标识符最多 64 个字符")
    }
    Ok(quote(db, s))
}

fn field(row: &[DbValue], i: usize) -> String {
    row.get(i)
        .filter(|v| !matches!(v, DbValue::Null))
        .map(|v| match v {
            DbValue::Bytes(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            _ => v.display(),
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        config::connection::ConnectionConfig,
        db::{network::NetworkDriver, sqlite::SqliteDriver},
    };

    async fn round_trip(db: &Source) -> Result<()> {
        let t = "test_ledger";
        ensure!(
            db.driver.list_tables(&db.namespace).await?.is_empty()
                && db.driver.list_views(&db.namespace).await?.is_empty(),
            "Use a disposable empty database"
        );
        let mut make = Draft::new(Kind::Table, t.into());
        make.name = t.to_string();
        db.driver.execute_sql(&make.sql(db)?).await?;
        let kinds = Kind::available(&db.kind);
        for &kind in &kinds {
            list(db, kind)
                .await
                .with_context(|| format!("读取 {kind:?}"))?;
        }
        for (kind, name) in [
            (Kind::View, "test_read"),
            (Kind::Index, "test_by_name"),
            (Kind::Trigger, "test_audit"),
            (Kind::Function, "test_double"),
            (Kind::Procedure, "test_proc"),
            (Kind::Sequence, "test_seq"),
            (Kind::Materialized, "test_summary"),
        ] {
            if !kinds.contains(&kind) {
                continue;
            }
            let mut draft = Draft::new(kind, t.into());
            draft.name = name.into();
            if kind == Kind::Index {
                draft.columns = vec!["name".into(), "id".into()];
            }
            if kind == Kind::Trigger {
                db.driver
                    .execute_sql("CREATE TABLE test_log (source_id INT)")
                    .await?;
                draft.body = "INSERT INTO test_log(source_id) VALUES (NEW.id)".to_string();
            }
            let sql = draft.sql(db)?;
            db.driver
                .execute_sql(&sql)
                .await
                .with_context(|| format!("create {name}"))?;
            let row = list(db, kind)
                .await?
                .into_iter()
                .find(|r| r.name == name)
                .with_context(|| format!("read {name}"))?;
            let definition = row.definition(db).await?;
            assert!(
                definition.contains(name),
                "{kind:?} did not return the object definition"
            );
            if kind == Kind::Trigger {
                db.driver
                    .execute_sql("INSERT INTO test_ledger(id,name) VALUES (42,'active')")
                    .await?;
                assert_eq!(
                    field(&db.rows("SELECT source_id FROM test_log").await?.rows[0], 0),
                    "42"
                );
            }
            if kind == Kind::Function {
                assert_eq!(
                    field(&db.rows("SELECT test_double(21)").await?.rows[0], 0),
                    "42"
                );
            }
            db.driver
                .execute_sql(&row.drop_sql(db)?)
                .await
                .with_context(|| format!("drop {name}"))?;
            if kind == Kind::Trigger {
                db.driver.execute_sql("DROP TABLE test_log").await?;
                if db.kind == Db::Postgres {
                    db.driver
                        .execute_sql("DROP FUNCTION test_audit_fn()")
                        .await?;
                }
            }
        }
        let table = list(db, Kind::Table)
            .await?
            .into_iter()
            .find(|r| r.name == t)
            .context("read table")?;
        ensure!(table.rename_sql(db, "\n").is_err());
        db.driver
            .execute_sql(&table.rename_sql(db, "test renamed")?)
            .await?;
        let renamed = list(db, Kind::Table)
            .await?
            .into_iter()
            .find(|r| r.name == "test renamed")
            .context("rename table")?;
        db.driver.execute_sql(&renamed.drop_sql(db)?).await?;
        Ok(())
    }
    #[tokio::test]
    async fn sqlite_create_inspect_trigger_execute_and_rename() -> Result<()> {
        let db = Source {
            kind: Db::Sqlite,
            namespace: "main".into(),
            driver: Arc::new(SqliteDriver::open(":memory:")?),
        };
        round_trip(&db).await
    }

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_STUDIO_URI pointing to an empty throwaway PostgreSQL, MySQL \
                or MariaDB schema"]
    async fn live_relational_object_designer() -> Result<()> {
        let uri = std::env::var("TABULA_TEST_STUDIO_URI")?;
        let config = ConnectionConfig::from_uri("test", &uri)?;
        let url = url::Url::parse(&uri)?;
        let password = url
            .password()
            .map(|s| percent_encoding::percent_decode_str(s).decode_utf8_lossy());
        ensure!(matches!(config.kind, Db::Postgres | Db::Mysql));
        let driver = NetworkDriver::connect(&config, password.as_deref(), None).await?;
        let ns = if config.kind == Db::Postgres {
            "public"
        } else {
            config.catalog_namespace()
        };
        let db = Source {
            kind: config.kind.clone(),
            namespace: ns.to_owned(),
            driver: Arc::new(driver),
        };
        round_trip(&db).await
    }
}

//! Database objects and SQL generation. Creating, changing or dropping an
//! object always produces an editor draft for inspection.
use anyhow::{Context, Result, bail, ensure};

use super::{Source, object_name, text_literal};
use crate::{
    config::connection::DatabaseKind as Db,
    db::{quote_identifier as quote, sql_splitter::split_sql_with_kind, value::DbValue},
    engine::Objects,
    i18n::tr,
};
mod catalog;
pub use catalog::list;
pub(crate) use catalog::{owner_definition, schema_or};
mod draft;
pub(crate) use draft::dollar;
pub use draft::{Draft, Event, Operation, Timing};

fn objects(kind: &Db) -> Result<&'static dyn Objects> {
    kind.engine()
        .objects()
        .with_context(|| tr("当前数据库不支持浏览这类对象"))
}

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
    EnumType,
    Extension,
    Schema,
    Database,
    Domain,
    Composite,
    Aggregate,
    Rule,
    /// One partition. Its parent is the partitioned table.
    Partition,
    Tablespace,
    Package,
    PackageBody,
    ObjectType,
    Synonym,
}
impl Kind {
    pub fn available(db: &Db) -> Vec<Self> {
        db.engine()
            .objects()
            .map(|objects| objects.kinds().to_vec())
            .unwrap_or_default()
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Table => tr("表"),
            Self::View => tr("视图"),
            Self::Index => tr("索引"),
            Self::Trigger => tr("触发器"),
            Self::Function => tr("函数"),
            Self::Procedure => tr("存储过程"),
            Self::Sequence => tr("序列"),
            Self::Event => tr("事件"),
            Self::EnumType => tr("枚举类型"),
            Self::Extension => tr("扩展"),
            Self::Schema => tr("模式"),
            Self::Database => tr("数据库"),
            Self::Materialized => tr("物化视图"),
            Self::Domain => tr("域"),
            Self::Composite => tr("复合类型"),
            Self::Aggregate => tr("聚合函数"),
            Self::Rule => tr("规则"),
            Self::Partition => tr("分区"),
            Self::Tablespace => tr("表空间"),
            Self::Package => tr("包"),
            Self::PackageBody => tr("包体"),
            Self::ObjectType => tr("对象类型"),
            Self::Synonym => tr("同义词"),
        }
    }
    pub(crate) fn keyword(self) -> &'static str {
        match self {
            Self::Table => "TABLE",
            Self::View => "VIEW",
            Self::Index => "INDEX",
            Self::Trigger => "TRIGGER",
            Self::Function => "FUNCTION",
            Self::Procedure => "PROCEDURE",
            Self::Sequence => "SEQUENCE",
            Self::Event => "EVENT",
            Self::EnumType | Self::Composite | Self::ObjectType => "TYPE",
            Self::Domain => "DOMAIN",
            Self::Aggregate => "AGGREGATE",
            Self::Rule => "RULE",
            Self::Partition => "TABLE",
            Self::Tablespace => "TABLESPACE",
            Self::Package => "PACKAGE",
            Self::PackageBody => "PACKAGE BODY",
            Self::Synonym => "SYNONYM",
            Self::Extension => "EXTENSION",
            Self::Schema => "SCHEMA",
            Self::Database => "DATABASE",
            Self::Materialized => "MATERIALIZED VIEW",
        }
    }
    fn root(self) -> bool {
        matches!(
            self,
            Self::Database | Self::Schema | Self::Extension | Self::Tablespace
        )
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
    /// The definition, if the list already has it. Otherwise what is needed to read it.
    pub(crate) definition: String,
}
impl Object {
    pub fn display(&self) -> String {
        if matches!(
            self.kind,
            Kind::Function | Kind::Procedure | Kind::Aggregate
        ) && !self.arguments.is_empty()
        {
            format!("{}({})", self.name, self.arguments)
        } else if !self.parent.is_empty() {
            format!("{}.{}", self.parent, self.name)
        } else if self.schema.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.schema, self.name)
        }
    }
    /// The name in a list of `namespace`, which goes without saying there.
    pub fn label(&self, namespace: &str) -> String {
        let display = self.display();
        match display.strip_prefix(&format!("{namespace}.")) {
            Some(name) if self.schema == namespace && self.parent.is_empty() => name.to_owned(),
            _ => display,
        }
    }
    /// Whether the catalog says that a trigger or an event is on. Some have other states.
    pub fn is_enabled(&self) -> Option<bool> {
        if self.description == tr("已启用") {
            Some(true)
        } else {
            (self.description == tr("已停用")).then_some(false)
        }
    }
    /// Whether `text` is how the catalog in the sidebar names exactly this object.
    pub(crate) fn is_called(&self, text: &str) -> bool {
        self.display() == text
            || self.kind == Kind::Function
                && text
                    .strip_prefix(self.name.as_str())
                    .and_then(|rest| rest.strip_prefix('('))
                    .and_then(|rest| rest.strip_suffix(')'))
                    .is_some_and(|arguments| arguments == self.arguments)
    }
    /// The name with its namespace, for an object that belongs to one.
    pub(crate) fn path(&self, db: &Source) -> String {
        if self.kind.root() {
            quote(&db.kind, &self.name)
        } else if !self.schema.is_empty() {
            format!(
                "{}.{}",
                quote(&db.kind, &self.schema),
                quote(&db.kind, &self.name)
            )
        } else {
            object_name(&db.kind, &db.namespace, &self.name)
        }
    }
    /// The object as `DROP` and `ALTER` name it.
    pub(crate) fn target(&self, db: &Source) -> String {
        match db.kind.engine().objects() {
            Some(objects) if !self.kind.root() => objects.target(db, self),
            _ => self.path(db),
        }
    }
    pub(crate) fn table(&self, db: &Source) -> String {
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
        Ok(objects(&db.kind)?.drop(db, self))
    }
    pub fn can_rename(&self, db: &Db) -> bool {
        db.engine()
            .objects()
            .is_some_and(|objects| objects.renames(self))
    }
    pub fn rename_sql(&self, db: &Source, new: &str) -> Result<String> {
        ensure!(self.can_rename(&db.kind), tr("当前方言不提供此类重命名"));
        identifier(&db.kind, new)?;
        let new = new.trim();
        ensure!(new != self.name, tr("请填写不同的名称"));
        Ok(objects(&db.kind)?.rename(db, self, new))
    }
    pub fn can_refresh(&self, db: &Db) -> bool {
        self.kind == Kind::Materialized
            && db
                .engine()
                .objects()
                .is_some_and(|objects| objects.rules().refreshes)
    }
    pub fn refresh_sql(&self, db: &Source) -> Result<String> {
        ensure!(self.can_refresh(&db.kind), tr("当前对象不支持刷新物化视图"));
        objects(&db.kind)?
            .refresh(db, self)
            .with_context(|| tr("当前对象不支持刷新物化视图"))
    }
    pub fn can_toggle_enabled(&self, db: &Db) -> bool {
        db.engine()
            .objects()
            .is_some_and(|objects| objects.rules().toggles.contains(&self.kind))
    }
    pub fn toggle_enabled_sql(&self, db: &Source, enable: bool) -> Result<String> {
        ensure!(
            self.can_toggle_enabled(&db.kind),
            tr("当前对象不支持启用/禁用切换")
        );
        let state = if enable { "ENABLE" } else { "DISABLE" };
        objects(&db.kind)?
            .toggle(db, self, state)
            .with_context(|| tr("当前对象不支持启用/禁用切换"))
    }
    pub fn can_execute(&self) -> bool {
        matches!(self.kind, Kind::Function | Kind::Procedure)
    }
    pub fn execute_sql(&self, db: &Source, args: &str) -> Result<String> {
        ensure!(self.can_execute(), tr("当前对象不支持直接执行"));
        ensure!(args.len() <= 16 * 1024, tr("参数列表过长（最多 16 KiB）"));
        ensure!(
            !args
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')),
            tr("参数中不能包含控制字符")
        );
        let args = args.trim();
        ensure!(
            !has_unquoted_semicolon(args),
            tr("参数中不能包含未加引号的分号")
        );
        let sql = objects(&db.kind)?
            .call(db, self, args)
            .with_context(|| tr("当前对象不支持直接执行"))?;
        ensure!(
            split_sql_with_kind(&sql, Some(&db.kind)).len() == 1,
            tr("生成了多条语句，请检查参数内容")
        );
        Ok(sql)
    }
}
fn has_unquoted_semicolon(input: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' if !in_double => {
                if in_single && chars.peek() == Some(&'\'') {
                    chars.next();
                } else {
                    in_single = !in_single;
                }
            }
            '"' if !in_single => {
                if in_double && chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    in_double = !in_double;
                }
            }
            ';' if !in_single && !in_double => return true,
            _ => {}
        }
    }
    false
}
pub(crate) fn identifier(db: &Db, new: &str) -> Result<String> {
    let s = new.trim();
    ensure!(!s.is_empty(), tr("请输入对象名称"));
    ensure!(
        !s.chars().any(char::is_control),
        tr("名称中不能包含控制字符")
    );
    ensure!(
        db.rules().text.name_limit.allows(s),
        tr("名称超过此数据库的长度限制")
    );
    Ok(quote(db, s))
}

pub(crate) fn field(row: &[DbValue], i: usize) -> String {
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
        db::listed_name,
        engine::{network::NetworkDriver, sqlite::driver::SqliteDriver},
    };

    async fn round_trip(db: &Source) -> Result<()> {
        let t = &listed_name(&db.kind, "test_ledger");
        ensure!(
            db.driver.list_tables(&db.namespace).await?.is_empty()
                && db.driver.list_views(&db.namespace).await?.is_empty(),
            "Use a disposable empty database"
        );
        let mut make = Draft::new(Kind::Table, t.clone());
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
            let mut draft = Draft::new(kind, t.clone());
            draft.name = name.into();
            if kind == Kind::Index {
                draft.columns = vec!["name".into(), "id".into()];
            }
            if kind == Kind::Trigger {
                db.driver
                    .execute_sql("CREATE TABLE test_log (source_id INT)")
                    .await?;
                draft.body = if db.kind == Db::SqlServer {
                    "INSERT INTO test_log(source_id) SELECT id FROM inserted".to_string()
                } else {
                    "INSERT INTO test_log(source_id) VALUES (NEW.id)".to_string()
                };
            }
            let sql = draft.sql(db)?;
            db.driver
                .execute_sql(&sql)
                .await
                .with_context(|| format!("create {name}"))?;
            let row = list(db, kind)
                .await?
                .into_iter()
                .find(|r| r.name == name || r.name == listed_name(&db.kind, name))
                .with_context(|| format!("read {name}"))?;
            let definition = row.definition(db).await?;
            assert!(
                definition.contains(name),
                "{kind:?} did not return the object definition"
            );
            if kind == Kind::Trigger {
                db.driver
                    .execute_sql(if db.kind == Db::SqlServer {
                        "SET IDENTITY_INSERT test_ledger ON; INSERT INTO test_ledger(id,name) \
                         VALUES (42,'active'); SET IDENTITY_INSERT test_ledger OFF"
                    } else {
                        "INSERT INTO test_ledger(id,name) VALUES (42,'active')"
                    })
                    .await?;
                assert_eq!(
                    field(&db.rows("SELECT source_id FROM test_log").await?.rows[0], 0),
                    "42"
                );
            }
            if kind == Kind::Sequence && matches!(db.kind, Db::MariaDb | Db::SqlServer) {
                for expected in ["1", "2"] {
                    let result = db.rows("SELECT NEXT VALUE FOR test_seq").await?;
                    assert_eq!(field(&result.rows[0], 0), expected);
                }
            }
            if kind == Kind::Function {
                assert_eq!(
                    field(&db.rows(&row.execute_sql(db, "21")?).await?.rows[0], 0),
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
            .find(|r| r.name == *t)
            .context("read table")?;
        ensure!(table.rename_sql(db, "\n").is_err());
        db.driver
            .execute_sql(&table.rename_sql(db, "test renamed")?)
            .await?;
        let renamed = list(db, Kind::Table)
            .await?
            .into_iter()
            .find(|r| r.name == listed_name(&db.kind, "test renamed"))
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

    fn dummy_source(kind: Db, namespace: &str) -> Result<Source> {
        Ok(Source {
            kind,
            namespace: namespace.into(),
            driver: Arc::new(SqliteDriver::open(":memory:")?),
        })
    }

    fn sample_object(
        kind: Kind,
        name: &str,
        parent: &str,
        schema: &str,
        arguments: &str,
    ) -> Object {
        Object {
            kind,
            name: name.into(),
            parent: parent.into(),
            schema: schema.into(),
            arguments: arguments.into(),
            description: String::new(),
            definition: String::new(),
        }
    }

    #[test]
    fn test_should_leave_out_the_schema_that_a_list_is_about() {
        let mut object = Object {
            kind: Kind::Event,
            name: "nightly".into(),
            parent: String::new(),
            schema: "shop".into(),
            arguments: String::new(),
            description: tr("已启用").into(),
            definition: String::new(),
        };
        assert_eq!(object.label("shop"), "nightly");
        assert_eq!(object.label("other"), "shop.nightly");
        assert_eq!(object.is_enabled(), Some(true));
        object.description = "SLAVESIDE_DISABLED".into();
        assert_eq!(object.is_enabled(), None);
        object.parent = "orders".into();
        assert_eq!(object.label("shop"), "orders.nightly");
    }

    #[test]
    fn test_should_tell_functions_with_the_same_name_apart() {
        let number = sample_object(Kind::Function, "twice", "", "public", "x integer");
        let text = sample_object(Kind::Function, "twice", "", "public", "x text");
        let plain = sample_object(Kind::Function, "twice", "", "public", "");
        assert!(number.is_called("twice(x integer)"));
        assert!(!text.is_called("twice(x integer)"));
        assert!(plain.is_called("twice()"));
        for function in [&number, &text, &plain] {
            assert!(!function.is_called("twice"));
        }
    }

    #[test]
    fn test_should_generate_pg_enum_extension_sequence_and_event_draft_sql() -> Result<()> {
        let pg = dummy_source(Db::Postgres, "public")?;
        let mut enum_draft = Draft::new(Kind::EnumType, String::new());
        enum_draft.name = "order_status".into();
        enum_draft.body = "active, pending\narchived".into();
        assert_eq!(
            enum_draft.sql(&pg)?,
            "CREATE TYPE \"public\".\"order_status\" AS ENUM ('active', 'pending', 'archived');"
        );

        let mut ext_draft = Draft::new(Kind::Extension, String::new());
        ext_draft.name = "pg_trgm".into();
        assert_eq!(
            ext_draft.sql(&pg)?,
            "CREATE EXTENSION IF NOT EXISTS \"pg_trgm\";"
        );

        let mut seq_draft = Draft::new(Kind::Sequence, String::new());
        seq_draft.name = "invoice_seq".into();
        seq_draft.seq_start = "100".into();
        seq_draft.seq_increment = "5".into();
        seq_draft.seq_cycle = true;
        assert_eq!(
            seq_draft.sql(&pg)?,
            "CREATE SEQUENCE \"public\".\"invoice_seq\"\n    AS BIGINT START WITH 100 INCREMENT \
             BY 5 CYCLE;"
        );

        seq_draft.seq_increment = "0".into();
        assert!(seq_draft.sql(&pg).is_err());

        let mysql = dummy_source(Db::MariaDb, "app")?;
        let mut event_draft = Draft::new(Kind::Event, String::new());
        event_draft.name = "cleanup_old_rows".into();
        event_draft.event_schedule = "EVERY 1 HOUR".into();
        event_draft.event_enabled = true;
        event_draft.body = "DELETE FROM logs WHERE created_at < NOW()".into();
        let event_sql = event_draft.sql(&mysql)?;
        assert!(event_sql.contains("ON SCHEDULE EVERY 1 HOUR\nENABLE"));

        event_draft.event_schedule = "EVERY 1 HOUR; DROP TABLE logs".into();
        assert!(event_draft.sql(&mysql).is_err());
        Ok(())
    }

    #[test]
    fn test_should_generate_execute_refresh_toggle_and_sp_rename_sql() -> Result<()> {
        let pg = dummy_source(Db::Postgres, "public")?;
        let pg_fn = sample_object(Kind::Function, "add_nums", "", "public", "integer, integer");
        assert_eq!(
            pg_fn.execute_sql(&pg, "1, 2")?,
            "SELECT \"public\".\"add_nums\"(1, 2);"
        );
        assert!(pg_fn.execute_sql(&pg, "1; DROP TABLE users").is_err());
        assert_eq!(
            pg_fn.execute_sql(&pg, "'a;b', 2")?,
            "SELECT \"public\".\"add_nums\"('a;b', 2);"
        );
        let pg_proc = sample_object(Kind::Procedure, "do_work", "", "public", "text");
        assert_eq!(
            pg_proc.execute_sql(&pg, "'ok'")?,
            "CALL \"public\".\"do_work\"('ok');"
        );
        let pg_mv = sample_object(Kind::Materialized, "daily_sales", "", "public", "");
        assert_eq!(
            pg_mv.refresh_sql(&pg)?,
            "REFRESH MATERIALIZED VIEW \"public\".\"daily_sales\";"
        );
        let pg_trg = sample_object(Kind::Trigger, "audit_trg", "orders", "public", "");
        assert_eq!(
            pg_trg.toggle_enabled_sql(&pg, false)?,
            "ALTER TABLE \"public\".\"orders\" DISABLE TRIGGER \"audit_trg\";"
        );

        let mssql = dummy_source(Db::SqlServer, "dbo")?;
        let mssql_proc = sample_object(Kind::Procedure, "sync_orders", "", "dbo", "");
        assert_eq!(
            mssql_proc.execute_sql(&mssql, "")?,
            "EXEC [dbo].[sync_orders];"
        );
        assert_eq!(
            mssql_proc.execute_sql(&mssql, "@id = 7")?,
            "EXEC [dbo].[sync_orders] @id = 7;"
        );
        let mssql_idx = sample_object(Kind::Index, "idx_old", "orders", "dbo", "");
        assert_eq!(
            mssql_idx.rename_sql(&mssql, "idx_new")?,
            "EXEC sp_rename N'[dbo].[orders].[idx_old]', N'idx_new', N'INDEX';"
        );
        let mssql_tbl = sample_object(Kind::Table, "old_tbl", "", "dbo", "");
        assert_eq!(
            mssql_tbl.rename_sql(&mssql, "new_tbl")?,
            "EXEC sp_rename N'[dbo].[old_tbl]', N'new_tbl';"
        );
        let mssql_trg = sample_object(Kind::Trigger, "tr_audit", "orders", "dbo", "");
        assert_eq!(
            mssql_trg.toggle_enabled_sql(&mssql, true)?,
            "ENABLE TRIGGER [tr_audit] ON [dbo].[orders];"
        );

        let oracle = dummy_source(Db::Oracle, "HR")?;
        let ora_fn = sample_object(Kind::Function, "CALC_TAX", "", "HR", "");
        assert_eq!(
            ora_fn.execute_sql(&oracle, "100")?,
            "SELECT \"HR\".\"CALC_TAX\"(100) FROM DUAL;"
        );
        let ora_proc = sample_object(Kind::Procedure, "RUN_JOB", "", "HR", "");
        assert_eq!(
            ora_proc.execute_sql(&oracle, "42")?,
            "BEGIN \"HR\".\"RUN_JOB\"(42); END;"
        );
        let ora_mv = sample_object(Kind::Materialized, "MV_SALES", "", "HR", "");
        assert_eq!(
            ora_mv.refresh_sql(&oracle)?,
            "BEGIN DBMS_MVIEW.REFRESH('\"HR\".\"MV_SALES\"'); END;"
        );
        let ora_trg = sample_object(Kind::Trigger, "TRG_LOG", "ORDERS", "HR", "");
        assert_eq!(
            ora_trg.toggle_enabled_sql(&oracle, false)?,
            "ALTER TRIGGER \"HR\".\"TRG_LOG\" DISABLE;"
        );

        let maria = dummy_source(Db::MariaDb, "app")?;
        let event = sample_object(Kind::Event, "ev_clean", "", "app", "");
        assert_eq!(
            event.toggle_enabled_sql(&maria, true)?,
            "ALTER EVENT `app`.`ev_clean` ENABLE;"
        );
        Ok(())
    }

    /// Creates, reads, recreates from the definition, renames and drops each additional kind.
    #[tokio::test]
    #[ignore = "requires an empty disposable database started by scripts/docker-tests.py"]
    async fn live_extended_object_kinds() -> Result<()> {
        let db = crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?;
        let run = async |sql: &str| {
            db.driver
                .execute_sql(sql)
                .await
                .with_context(|| sql.to_owned())
        };
        let plan: &[(Kind, &str, &str, &str)] = match db.kind {
            Db::Postgres => {
                run(
                    "CREATE TABLE \"visit log\" (year int, note text) PARTITION BY RANGE (year); \
                     CREATE TABLE plain (id int)",
                )
                .await?;
                &[
                    (
                        Kind::Domain,
                        "short code",
                        "",
                        "varchar(8) CHECK (VALUE <> ';')",
                    ),
                    (
                        Kind::Composite,
                        "address",
                        "",
                        "\"zip code\" varchar(12), city text",
                    ),
                    (
                        Kind::Aggregate,
                        "total",
                        "",
                        "integer\nSFUNC = int4pl, STYPE = integer, INITCOND = '0'",
                    ),
                    (Kind::Rule, "keep rows", "plain", "INSTEAD NOTHING"),
                    (
                        Kind::Partition,
                        "log 2026",
                        "visit log",
                        "FOR VALUES FROM (2026) TO (2027)",
                    ),
                ]
            }
            Db::Mysql | Db::MariaDb => {
                run("CREATE TABLE `visit log` (year int, note text)").await?;
                let mut whole = Draft::new(Kind::Partition, "visit log".into());
                whole.name = "unused".into();
                whole.body =
                    "PARTITION BY RANGE (year) (PARTITION old VALUES LESS THAN (2026))".into();
                run(&whole.sql(&db)?).await?;
                &[(
                    Kind::Partition,
                    "log 2026",
                    "visit log",
                    "VALUES LESS THAN (2027)",
                )]
            }
            Db::Oracle => {
                run("CREATE TABLE \"visit log\" (id NUMBER)").await?;
                &[
                    (
                        Kind::Package,
                        "KIT",
                        "",
                        "FUNCTION twice(x NUMBER) RETURN NUMBER",
                    ),
                    (
                        Kind::PackageBody,
                        "KIT",
                        "",
                        "FUNCTION twice(x NUMBER) RETURN NUMBER IS BEGIN RETURN x * 2; END",
                    ),
                    (
                        Kind::ObjectType,
                        "ADDRESS",
                        "",
                        "city VARCHAR2(60), zip VARCHAR2(12)",
                    ),
                    (Kind::Synonym, "VISITS", "visit log", ""),
                ]
            }
            Db::SqlServer => {
                run("CREATE TABLE [visit log] (id int)").await?;
                &[
                    (
                        Kind::ObjectType,
                        "short code",
                        "",
                        "FROM nvarchar(8) NOT NULL",
                    ),
                    (
                        Kind::ObjectType,
                        "id list",
                        "",
                        "AS TABLE (id int NOT NULL, note nvarchar(20) NULL, amount decimal(9,2) \
                         NULL)",
                    ),
                    (Kind::Synonym, "visits", "dbo.visit log", ""),
                ]
            }
            _ => bail!("no additional kinds"),
        };
        for &(kind, name, table, body) in plan {
            let mut draft = Draft::new(kind, table.into());
            draft.name = name.into();
            draft.body = body.into();
            run(&draft.sql(&db)?).await?;
            let find = async |name: &str| -> Result<Option<Object>> {
                Ok(list(&db, kind).await?.into_iter().find(|o| o.name == name))
            };
            let made = find(name)
                .await?
                .with_context(|| format!("{kind:?} is missing"))?;
            let definition = made.definition(&db).await?;
            ensure!(definition.contains(name), "{definition}");
            if kind == Kind::Package {
                continue;
            }
            run(&made.drop_sql(&db)?).await?;
            ensure!(find(name).await?.is_none(), "{kind:?} was not dropped");
            // MySQL returns the whole table, which still exists.
            if matches!(db.kind, Db::Mysql | Db::MariaDb) {
                continue;
            }
            run(&definition).await?;
            let made = find(name)
                .await?
                .context("the definition did not recreate it")?;
            ensure!(made.definition(&db).await? == definition, "{definition}");
            let last = if made.can_rename(&db.kind) {
                run(&made.rename_sql(&db, "renamed one")?).await?;
                find("renamed one").await?.context("not renamed")?
            } else {
                made
            };
            if kind == Kind::PackageBody {
                let twice = db.rows("SELECT KIT.twice(21) FROM DUAL").await?;
                ensure!(field(&twice.rows[0], 0) == "42");
            }
            run(&last.drop_sql(&db)?).await?;
        }
        if db.kind == Db::Postgres {
            let spaces = list(&db, Kind::Tablespace).await?;
            ensure!(spaces.iter().any(|s| s.name == "pg_default"));
        }
        let mut hidden = Draft::new(Kind::Partition, "t".into());
        hidden.name = "p".into();
        hidden.body = "VALUES LESS THAN (1)); DROP TABLE t; --".into();
        if db.kind != Db::Oracle {
            ensure!(hidden.sql(&db).is_err());
        }
        let left: &[&str] = if db.kind == Db::Postgres {
            &["visit log", "plain"]
        } else {
            &["visit log"]
        };
        for table in left {
            run(&format!("DROP TABLE {}", db.object(table))).await?;
        }
        if db.kind == Db::Oracle {
            run("DROP PACKAGE KIT").await?;
        }
        Ok(())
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
        if config.kind == Db::SqlServer {
            return round_trip(&crate::studio::checks::temporary().await?).await;
        }
        ensure!(matches!(
            config.kind,
            Db::Postgres | Db::Mysql | Db::MariaDb
        ));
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

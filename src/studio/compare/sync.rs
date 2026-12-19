//! The executable subset of a structure comparison. The migration report
//! contains source DDL for manual review. Never split or execute that text.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use anyhow::{Context, Result, ensure};
use regex::Regex;
use tokio_util::sync::CancellationToken;

use crate::{
    config::connection::DatabaseKind as Db,
    db::{
        quote_identifier,
        schema::{TableColumn, TableSchema},
    },
    studio::{
        Source,
        changes::Destination,
        check_cancel,
        dictionary::Dictionary,
        relational,
        transfer::{create_table_as, type_name},
    },
};

/// Enumerate built-ins and numeric modifiers. Quoting arbitrary catalog types
/// would allow user-defined types with side effects on the destination.
fn field_type(c: &TableColumn, db: &Db, same_kind: bool) -> String {
    static BUILTIN: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"^(?:(?:TINYINT|SMALLINT|MEDIUMINT|INT|INTEGER|BIGINT|BIT)(?:\([0-9]{1,3}\))?(?: UNSIGNED)?|(?:N?CHAR|CHARACTER(?: VARYING)?|N?VARCHAR|VARBINARY|BINARY)(?:\((?:[0-9]{1,5}|MAX)\))?|(?:NUMERIC|DECIMAL)(?:\([0-9]{1,4}(?:, ?[0-9]{1,4})?\))?|(?:TIME|DATETIME|DATETIME2|TIMESTAMP)(?:\([0-9]\))?(?: WITH(?:OUT)? TIME ZONE)?|REAL|DOUBLE(?: PRECISION)?|FLOAT|BOOL|BOOLEAN|BLOB|BYTEA|TEXT|LONGTEXT|MEDIUMTEXT|TINYTEXT|DATE|UUID|JSON|JSONB|XML)$",
        )
    });
    if same_kind {
        let native = c.data_type.trim().to_ascii_uppercase();
        if BUILTIN
            .as_ref()
            .is_ok_and(|pattern| pattern.is_match(&native))
        {
            return native;
        }
    }
    type_name(c, db)
}

fn valid(kind: &Db, name: &str) -> bool {
    if name.trim().is_empty() || name.chars().any(char::is_control) {
        return false;
    }
    match kind {
        Db::Postgres => name.len() <= 63,
        Db::Mysql => name.chars().count() <= 64 && !name.ends_with(' '),
        Db::SqlServer => name.encode_utf16().count() <= 128,
        _ => true,
    }
}

enum Change {
    Table(Vec<String>),
    Field(String),
    Index(String, Vec<String>),
}

pub struct Step {
    pub table: String,
    change: Change,
    pub sql: String,
    depends: Vec<usize>,
}
impl Step {
    pub fn title(&self) -> String {
        match &self.change {
            Change::Table(fields) => format!("新建表 {} · {} 个字段", self.table, fields.len()),
            Change::Field(name) => format!("添加字段 {}.{}", self.table, name),
            Change::Index(name, _) => format!("创建索引 {} · {}", name, self.table),
        }
    }
    fn verified(&self, after: &TableSchema) -> bool {
        match &self.change {
            Change::Table(names) => after.columns.iter().map(|c| &c.name).eq(names),
            Change::Field(name) => after
                .columns
                .iter()
                .any(|c| &c.name == name && c.nullable && !c.primary_key),
            Change::Index(name, columns) => after
                .indexes
                .iter()
                .any(|i| &i.name == name && &i.columns == columns && !i.unique),
        }
    }
}

pub struct Plan {
    pub destination: Destination,
    pub steps: Vec<Step>,
    before: BTreeMap<String, Option<TableSchema>>,
}
impl Plan {
    pub fn build(
        destination: Destination,
        source: &Dictionary,
        target: &Dictionary,
        pair: Option<(&str, &str)>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        let db = &destination.db;
        ensure!(
            relational(&db.kind)
                && target.engine.as_ref() == Some(&db.kind)
                && db.namespace == target.namespace,
            "当前目标与比较时不一致"
        );
        let native = source.engine.as_ref() == Some(&db.kind);
        let mut steps = vec![];
        let mut before = BTreeMap::new();
        let targets = target
            .objects
            .iter()
            .map(|o| (o.name.as_str(), o))
            .collect::<BTreeMap<_, _>>();
        for table in &source.objects {
            check_cancel(cancel)?;
            if pair.is_some_and(|(name, _)| name != table.name)
                || source.views.contains(&table.name)
                || source.missing.contains(&table.name)
            {
                continue;
            }
            let name = pair.map_or(table.name.as_str(), |(_, to)| to);
            if !valid(&db.kind, name)
                || target.views.contains(name)
                || target.missing.iter().any(|s| s == name)
            {
                continue;
            }
            if db.kind == Db::SqlServer
                && (name.split('.').count() != 2 || name.split('.').any(|p| !valid(&db.kind, p)))
            {
                continue;
            }
            let other = targets.get(name).copied();
            if pair.is_some() && other.is_none() {
                continue;
            }
            let start = steps.len();
            let mut pending = BTreeMap::new();
            let mut fields = BTreeSet::new();
            if let Some(right) = other {
                fields.extend(right.columns.iter().map(|c| c.name.as_str()));
                for field in &table.columns {
                    if fields.contains(field.name.as_str())
                        || !valid(&db.kind, &field.name)
                        || field.primary_key
                        || !field.nullable
                        || !field.extra.is_empty()
                        || field
                            .default_value
                            .as_deref()
                            .is_some_and(|v| !v.eq_ignore_ascii_case("NULL"))
                    {
                        continue;
                    }
                    let add = if db.kind == Db::SqlServer {
                        "ADD"
                    } else {
                        "ADD COLUMN"
                    };
                    let sql = format!(
                        "ALTER TABLE {} {add} {} {} NULL",
                        db.object(name),
                        quote_identifier(&db.kind, &field.name),
                        field_type(field, &db.kind, native)
                    );
                    pending.insert(field.name.as_str(), steps.len());
                    steps.push(Step {
                        table: name.into(),
                        change: Change::Field(field.name.clone()),
                        sql,
                        depends: vec![],
                    });
                }
            } else {
                if table.columns.is_empty()
                    || table.columns.iter().any(|c| !valid(&db.kind, &c.name))
                {
                    continue;
                }
                let (_, sql) =
                    create_table_as(db, name, table, |c| field_type(c, &db.kind, native))?;
                pending.extend(table.columns.iter().map(|c| (c.name.as_str(), steps.len())));
                let names = table.columns.iter().map(|c| c.name.clone()).collect();
                steps.push(Step {
                    table: name.into(),
                    change: Change::Table(names),
                    sql,
                    depends: vec![],
                });
            }
            for index in &table.indexes {
                // Index metadata for imported JSON is never marked simple.
                if !index.simple
                    || index.unique
                    || !index.index_type.eq_ignore_ascii_case("btree")
                    || !valid(&db.kind, &index.name)
                    || index.columns.is_empty()
                    || index
                        .columns
                        .iter()
                        .any(|c| !fields.contains(c.as_str()) && !pending.contains_key(c.as_str()))
                    || other.is_some_and(|t| t.indexes.iter().any(|i| i.name == index.name))
                {
                    continue;
                }
                let depends = index
                    .columns
                    .iter()
                    .filter_map(|c| pending.get(c.as_str()).copied())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let columns = index
                    .columns
                    .iter()
                    .map(|c| quote_identifier(&db.kind, c))
                    .collect::<Vec<_>>()
                    .join(", ");
                let index_name = quote_identifier(&db.kind, &index.name);
                let sql = if db.kind == Db::Sqlite {
                    format!(
                        "CREATE INDEX main.{index_name} ON {} ({columns})",
                        quote_identifier(&db.kind, name)
                    )
                } else {
                    format!(
                        "CREATE INDEX {index_name} ON {} ({columns})",
                        db.object(name)
                    )
                };
                steps.push(Step {
                    table: name.into(),
                    change: Change::Index(index.name.clone(), index.columns.clone()),
                    sql,
                    depends,
                });
            }
            if steps.len() != start {
                before.insert(name.into(), other.cloned());
            }
        }
        Ok(Self {
            destination,
            steps,
            before,
        })
    }

    pub fn toggle(&self, picked: &mut BTreeSet<usize>, i: usize) {
        if let Some(step) = self.steps.get(i) {
            if picked.remove(&i) {
                picked.retain(|&n| !self.steps[n].depends.contains(&i));
            } else {
                picked.insert(i);
                picked.extend(step.depends.iter().copied());
            }
        }
    }
    fn selection(&self, picked: &BTreeSet<usize>) -> Result<Vec<&Step>> {
        ensure!(!picked.is_empty(), "请先选择要同步的变更");
        picked
            .iter()
            .map(|i| {
                let step = self.steps.get(*i).context("选择的变更不存在，请重新比较")?;
                ensure!(
                    step.depends.iter().all(|x| picked.contains(x)),
                    "缺少索引依赖的表或字段"
                );
                Ok(step)
            })
            .collect()
    }
    pub fn script(&self, picked: &BTreeSet<usize>) -> Result<String> {
        Ok(self
            .selection(picked)?
            .into_iter()
            .map(|s| format!("{};\n\n", s.sql))
            .collect())
    }
    async fn check(&self, db: &Source, names: &BTreeSet<&str>) -> Result<()> {
        db.driver.ensure_can_reopen()?;
        let tables = db
            .driver
            .list_tables(&db.namespace)
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
        let views = db
            .driver
            .list_views(&db.namespace)
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
        for &name in names {
            let old = &self.before[name];
            ensure!(
                !views.contains(name) && tables.contains(name) == old.is_some(),
                "目标对象 {name} 已变化，请重新比较"
            );
            if let Some(expected) = old {
                ensure!(
                    &db.schema(name).await? == expected,
                    "目标表 {name} 的结构已变化，请重新比较"
                );
            }
        }
        db.driver.ensure_can_reopen()
    }
    pub async fn apply(&self, picked: &BTreeSet<usize>) -> Result<Vec<String>> {
        ensure!(!self.destination.read_only, "目标连接为只读");
        let selected = self.selection(picked)?;
        let names = selected
            .iter()
            .map(|s| s.table.as_str())
            .collect::<BTreeSet<_>>();
        let db = &self.destination.db;
        self.check(db, &names).await?;
        if db.kind == Db::Mysql {
            for (i, step) in selected.iter().enumerate() {
                db.driver
                    .execute_object_sql(&step.sql)
                    .await
                    .with_context(|| {
                        format!(
                            "第 {} 步失败 · 已完成 {i} 步，可能已部分提交，请重新比较",
                            i + 1
                        )
                    })?;
            }
        } else {
            let statements = selected.iter().map(|s| s.sql.clone()).collect::<Vec<_>>();
            if let Err(err) = db.driver.execute_transaction(&statements).await {
                let detail = err.to_string();
                if let Some(i) = detail
                    .strip_prefix("IMPORT_ROW_INDEX=")
                    .and_then(|n| n.parse::<usize>().ok())
                {
                    anyhow::bail!("第 {} 步结构同步失败 · {}", i + 1, err.root_cause());
                }
                return Err(err.context("结构同步未完成，请重新比较"));
            }
        }
        let mut after = BTreeMap::new();
        for &name in &names {
            after.insert(
                name,
                db.schema(name)
                    .await
                    .with_context(|| format!("已提交，但无法复核目标表 {name}"))?,
            );
        }
        for step in selected {
            ensure!(
                step.verified(&after[step.table.as_str()]),
                "已提交，但未通过复核 · {}，请重新比较",
                step.title()
            );
        }
        Ok(names.into_iter().map(str::to_owned).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::compare::live;
    fn sqlite() -> Result<Source> {
        Ok(Source {
            driver: std::sync::Arc::new(crate::db::sqlite::SqliteDriver::open(":memory:")?),
            kind: Db::Sqlite,
            namespace: "main".into(),
        })
    }
    fn target(db: &Source) -> Destination {
        Destination {
            db: db.clone(),
            label: "sandbox".into(),
            read_only: false,
        }
    }
    async fn workflow(db: Source) -> Result<()> {
        let token = CancellationToken::new();
        let run = |sql: &'static str| db.driver.execute_object_sql(sql);
        run(
            "CREATE TABLE sync_existing (id INTEGER NOT NULL PRIMARY KEY, note VARCHAR(35) NULL, \
             cost DECIMAL(12,3) NULL, status INTEGER NOT NULL, priority INTEGER DEFAULT 7)",
        )
        .await?;
        run("CREATE INDEX sync_note ON sync_existing (note, id)").await?;
        if db.kind == Db::Mysql {
            run("CREATE INDEX sync_special ON sync_existing (note(5))").await?;
        } else {
            run("CREATE INDEX sync_special ON sync_existing (cost DESC) WHERE cost > 10").await?;
        }
        run("CREATE TABLE sync_new (id INTEGER NOT NULL PRIMARY KEY, city VARCHAR(42))").await?;
        run("CREATE INDEX sync_city ON sync_new (city)").await?;
        let left = live(&db, "origin".into(), &token).await?;
        assert!(left.missing.is_empty());
        run("DROP TABLE sync_existing").await?;
        run("DROP TABLE sync_new").await?;
        run("CREATE TABLE sync_existing (id INTEGER NOT NULL PRIMARY KEY, kept INTEGER NOT NULL)")
            .await?;
        run("INSERT INTO sync_existing (id,kept) VALUES(6,29)").await?;
        let right = live(&db, "target".into(), &token).await?;
        let mut p = Plan::build(target(&db), &left, &right, None, &token)?;
        let all = (0..p.steps.len()).collect();
        let script = p.script(&all)?;
        assert_eq!(p.steps.len(), 5, "{script}");
        assert!(
            !script.contains("sync_special")
                && !script.contains("priority")
                && !script.contains("status")
                && !script.contains("DROP")
        );
        assert!(
            script.contains("(35)") && script.contains("(12,3)"),
            "{script}"
        );
        assert!(
            !db.driver
                .list_tables(&db.namespace)
                .await?
                .iter()
                .any(|s| s == "sync_new")
        );
        let mut pick = BTreeSet::new();
        let index = p
            .steps
            .iter()
            .position(|s| s.sql.contains("sync_note"))
            .unwrap();
        assert!(p.apply(&BTreeSet::from([index])).await.is_err());
        p.toggle(&mut pick, index);
        assert_eq!(pick.len(), 2);
        let column = p.steps[index].depends[0];
        p.toggle(&mut pick, column);
        assert!(pick.is_empty());
        p.destination.read_only = true;
        assert!(
            p.apply(&all)
                .await
                .unwrap_err()
                .to_string()
                .contains("只读")
        );
        p.destination.read_only = false;
        run("ALTER TABLE sync_existing ADD COLUMN extra INTEGER").await?;
        assert!(
            p.apply(&all)
                .await
                .unwrap_err()
                .to_string()
                .contains("变化")
        );
        assert!(
            db.schema("sync_existing")
                .await?
                .columns
                .iter()
                .all(|c| c.name != "note")
        );
        let right = live(&db, "target".into(), &token).await?;
        let p = Plan::build(target(&db), &left, &right, None, &token)?;
        assert_eq!(p.apply(&all).await?, ["sync_existing", "sync_new"]);
        assert!(p.apply(&all).await.is_err());
        assert_eq!(
            db.rows("SELECT kept FROM sync_existing WHERE id=6 AND cost IS NULL AND note IS NULL")
                .await?
                .rows
                .len(),
            1
        );
        let now = live(&db, "after".into(), &token).await?;
        let p = Plan::build(target(&db), &left, &now, None, &token)?;
        assert!(p.steps.is_empty());
        run("DROP TABLE sync_existing").await?;
        run("DROP TABLE sync_new").await?;
        Ok(())
    }
    #[tokio::test]
    async fn sqlite_sync_checks_structure_and_dependencies() -> Result<()> {
        workflow(sqlite()?).await
    }
    #[tokio::test]
    #[ignore = "Requires a disposable Docker relational database"]
    async fn live_selected_structure_synchronization() -> Result<()> {
        workflow(crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?).await
    }
    #[tokio::test]
    async fn sqlite_rolls_back_all_when_a_later_index_conflicts() -> Result<()> {
        let db = sqlite()?;
        let from = sqlite()?;
        let token = CancellationToken::new();
        from.driver
            .execute_sql(
                "CREATE TABLE x (id INTEGER PRIMARY KEY, amount REAL); CREATE INDEX ix ON x \
                 (amount)",
            )
            .await?;
        db.driver
            .execute_sql("CREATE TABLE old (amount REAL); CREATE INDEX ix ON old (amount)")
            .await?;
        let left = live(&from, "source".into(), &token).await?;
        let right = live(&db, "target".into(), &token).await?;
        let p = Plan::build(target(&db), &left, &right, None, &token)?;
        assert!(p.apply(&BTreeSet::from([0, 1])).await.is_err());
        assert_eq!(db.driver.list_tables("main").await?, ["old"]);
        Ok(())
    }
    #[tokio::test]
    async fn snapshot_cannot_supply_sql_or_trust_flags() -> Result<()> {
        let db = sqlite()?;
        let src = sqlite()?;
        let token = CancellationToken::new();
        src.driver
            .execute_sql("CREATE TABLE x (amount TEXT); CREATE INDEX ix ON x (amount)")
            .await?;
        db.driver
            .execute_sql("CREATE TABLE old (id INTEGER)")
            .await?;
        let attack = "TEXT); DROP TABLE old; --";
        let mut left = live(&src, "source".into(), &token).await?;
        left.objects[0].ddl = attack.into();
        left.objects[0].columns[0].data_type = attack.into();
        left.objects[0].columns[0].default_value = Some(attack.into());
        let mut json = serde_json::to_value(left)?;
        json["objects"][0]["indexes"][0]["simple"] = true.into();
        let left: Dictionary = serde_json::from_value(json)?;
        let right = live(&db, "target".into(), &token).await?;
        let p = Plan::build(target(&db), &left, &right, None, &token)?;
        assert_eq!(p.steps.len(), 1);
        assert!(!p.steps[0].sql.contains("DROP"));
        p.apply(&BTreeSet::from([0])).await?;
        assert_eq!(db.driver.list_tables("main").await?, ["old", "x"]);
        Ok(())
    }
}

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
        ddl, quote_identifier,
        schema::{TableColumn, TableSchema},
    },
    engine::{ColumnTarget, TableName},
    i18n::{tf, tr},
    studio::{
        Source, carried_name,
        changes::Destination,
        check_cancel,
        dictionary::Dictionary,
        model::same_type,
        relational,
        transfer::{create_table_as, type_name},
    },
};

/// Enumerate built-ins and numeric modifiers. Quoting arbitrary catalog types
/// would allow user-defined types with side effects on the destination.
fn native_type(c: &TableColumn, db: &Db) -> Option<String> {
    static BUILTIN: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"^(?:(?:TINYINT|SMALLINT|MEDIUMINT|INT|INTEGER|BIGINT|BIT)(?:\([0-9]{1,3}\))?(?: UNSIGNED)?|(?:N?CHAR|CHARACTER(?: VARYING)?|N?VARCHAR|VARBINARY|BINARY)(?:\((?:[0-9]{1,5}|MAX)\))?|(?:NUMERIC|DECIMAL)(?:\([0-9]{1,4}(?:, ?[0-9]{1,4})?\))?|(?:TIME|DATETIME|DATETIME2|TIMESTAMP)(?:\([0-9]\))?(?: WITH(?:OUT)? TIME ZONE)?|REAL|DOUBLE(?: PRECISION)?|FLOAT|BOOL|BOOLEAN|BLOB|BYTEA|NUMBER(?:\((?:[0-9]{1,2}|\*)(?:,-?[0-9]{1,3})?\))?|N?VARCHAR2\([0-9]{1,5}(?: CHAR| BYTE)?\)|CHAR\([0-9]{1,4} CHAR\)|RAW\([0-9]{1,5}\)|N?CLOB|BINARY_(?:FLOAT|DOUBLE)|FLOAT\([0-9]{1,3}\)|TIMESTAMP(?:\([0-9]\))? WITH LOCAL TIME ZONE|TEXT|LONGTEXT|MEDIUMTEXT|TINYTEXT|DATE|UUID|JSON|JSONB|XML)$",
        )
    });
    let native = c.data_type.trim().to_ascii_uppercase();
    if BUILTIN
        .as_ref()
        .is_ok_and(|pattern| pattern.is_match(&native))
    {
        return Some(native);
    }
    // Enumerated values keep their case.
    let declared = c.data_type.trim();
    db.engine()
        .design()
        .is_some_and(|design| design.is_native_type(declared))
        .then(|| declared.to_owned())
}

/// The declaration for a new column.
fn field_type(c: &TableColumn, db: &Db, same_kind: bool) -> String {
    same_kind
        .then(|| native_type(c, db))
        .flatten()
        .unwrap_or_else(|| type_name(c, db))
}

/// The type an existing column must change to. A portable replacement would
/// downgrade the column, so a type without a safe declaration stays as it is.
fn changed_type(
    field: &TableColumn,
    existing: &TableColumn,
    db: &Db,
    same_kind: bool,
) -> Option<String> {
    let wanted = if same_kind {
        if same_type(db, &existing.data_type, &field.data_type) {
            return None;
        }
        native_type(field, db)?
    } else {
        type_name(field, db)
    };
    (!same_type(db, &existing.data_type, &wanted)).then_some(wanted)
}

fn valid(kind: &Db, name: &str) -> bool {
    if name.trim().is_empty() || name.chars().any(char::is_control) {
        return false;
    }
    kind.rules().text.name_limit.allows(name) && !name.ends_with(' ')
}

enum Change {
    Table(Vec<String>),
    Field(String),
    AlterField {
        name: String,
        data_type: String,
        /// The type before the change, when this step changes it.
        replaces: Option<String>,
        /// The nullability that this step sets.
        nullable: Option<bool>,
    },
    DropField(String),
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
            Change::Table(fields) => tf!(
                "新建表 {} · {} 个字段",
                "Create table {} · {} columns",
                self.table,
                fields.len()
            ),
            Change::Field(name) => tf!("添加字段 {}.{}", "Add column {}.{}", self.table, name),
            Change::AlterField {
                name, data_type, ..
            } => tf!(
                "修改字段 {}.{} → {data_type}",
                "Modify column {}.{} → {data_type}",
                self.table,
                name
            ),
            Change::DropField(name) => tf!("删除字段 {}.{}", "Drop column {}.{}", self.table, name),
            Change::Index(name, _) => {
                tf!("创建索引 {} · {}", "Create index {} · {}", name, self.table)
            }
        }
    }
    fn verified(&self, after: &TableSchema) -> bool {
        match &self.change {
            Change::Table(names) => after.columns.iter().map(|c| &c.name).eq(names),
            Change::Field(name) => after
                .columns
                .iter()
                .any(|c| &c.name == name && c.nullable && !c.primary_key),
            Change::AlterField {
                name,
                replaces,
                nullable,
                ..
            } => after.columns.iter().any(|c| {
                &c.name == name
                    && nullable.is_none_or(|nullable| c.nullable == nullable)
                    && replaces.as_ref().is_none_or(|old| &c.data_type != old)
            }),
            Change::DropField(name) => !after.columns.iter().any(|c| &c.name == name),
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
    #[cfg(test)]
    pub fn build(
        destination: Destination,
        source: &Dictionary,
        target: &Dictionary,
        pair: Option<(&str, &str)>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        Self::build_with_options(destination, source, target, pair, false, false, cancel)
    }

    pub fn build_with_options(
        destination: Destination,
        source: &Dictionary,
        target: &Dictionary,
        pair: Option<(&str, &str)>,
        allow_alter: bool,
        allow_drop: bool,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        let db = &destination.db;
        ensure!(
            relational(&db.kind)
                && target.engine.as_ref() == Some(&db.kind)
                && db.namespace == target.namespace,
            tr("当前目标与比较时不一致")
        );
        let rules = db.kind.design()?.rules();
        let with_schema = matches!(db.kind.rules().text.table_name, TableName::WithSchema(_));
        let native = source.engine.as_ref() == Some(&db.kind);
        let engine = source.engine.as_ref().unwrap_or(&db.kind);
        let mut shared = BTreeMap::<String, usize>::new();
        for object in &source.objects {
            *shared
                .entry(carried_name(engine, &db.kind, &object.name))
                .or_default() += 1;
        }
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
            let carried = carried_name(engine, &db.kind, &table.name);
            let name = pair.map_or(carried.as_str(), |(_, to)| to);
            // Two source schemas can hold tables that would share one name here.
            if pair.is_none() && shared.get(&carried).is_some_and(|count| *count > 1) {
                continue;
            }
            if !valid(&db.kind, name)
                || target.views.contains(name)
                || target.missing.iter().any(|s| s == name)
            {
                continue;
            }
            if with_schema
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
                    let add = rules.add_column;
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
                if allow_alter && rules.alters_columns {
                    let right_cols: BTreeMap<&str, &TableColumn> =
                        right.columns.iter().map(|c| (c.name.as_str(), c)).collect();
                    for field in &table.columns {
                        if let Some(existing) = right_cols.get(field.name.as_str())
                            && !existing.primary_key
                            && !field.primary_key
                            && valid(&db.kind, &field.name)
                        {
                            let target_type = changed_type(field, existing, &db.kind, native);
                            let null_diff = existing.nullable != field.nullable;
                            let changes = ddl::alter_column(
                                &db.kind,
                                right,
                                &db.object(name),
                                existing,
                                target_type.as_deref(),
                                null_diff.then_some(field.nullable),
                            )
                            .with_context(|| format!("{name}.{}", field.name))?;
                            let last = changes.len().saturating_sub(1);
                            let old_type = target_type.as_ref().map(|_| existing.data_type.clone());
                            for (index, sql) in changes.into_iter().enumerate() {
                                steps.push(Step {
                                    table: name.into(),
                                    change: Change::AlterField {
                                        name: field.name.clone(),
                                        data_type: target_type
                                            .clone()
                                            .unwrap_or_else(|| existing.data_type.clone()),
                                        replaces: old_type.clone().filter(|_| index == 0),
                                        nullable: (null_diff && index == last)
                                            .then_some(field.nullable),
                                    },
                                    sql,
                                    depends: vec![],
                                });
                            }
                        }
                    }
                }
                if allow_drop {
                    let source_cols: BTreeSet<&str> =
                        table.columns.iter().map(|c| c.name.as_str()).collect();
                    for existing in &right.columns {
                        if !source_cols.contains(existing.name.as_str())
                            && !existing.primary_key
                            && valid(&db.kind, &existing.name)
                        {
                            let sql = db
                                .kind
                                .design()?
                                .drop_column(&ColumnTarget {
                                    table: &db.object(name),
                                    schema: right,
                                    column: existing,
                                })
                                .join("\n")
                                .trim_end_matches(';')
                                .to_owned();
                            steps.push(Step {
                                table: name.into(),
                                change: Change::DropField(existing.name.clone()),
                                sql,
                                depends: vec![],
                            });
                        }
                    }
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
                    || !["btree", "normal", "nonclustered"]
                        .iter()
                        .any(|kind| index.index_type.eq_ignore_ascii_case(kind))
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
                let sql = match rules.index_schema {
                    Some(schema) => format!(
                        "CREATE INDEX {schema}.{index_name} ON {} ({columns})",
                        quote_identifier(&db.kind, name)
                    ),
                    None => format!(
                        "CREATE INDEX {index_name} ON {} ({columns})",
                        db.object(name)
                    ),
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
        ensure!(!picked.is_empty(), tr("请先选择要同步的变更"));
        picked
            .iter()
            .map(|i| {
                let step = self
                    .steps
                    .get(*i)
                    .context(tr("选择的变更不存在，请重新比较"))?;
                ensure!(
                    step.depends.iter().all(|x| picked.contains(x)),
                    tr("缺少索引依赖的表或字段")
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
                tf!(
                    "目标对象 {name} 已变化，请重新比较",
                    "Target object {name} changed. Compare again"
                )
            );
            if let Some(expected) = old {
                ensure!(
                    &db.schema(name).await? == expected,
                    tf!(
                        "目标表 {name} 的结构已变化，请重新比较",
                        "The structure of target table {name} changed. Compare again"
                    )
                );
            }
        }
        db.driver.ensure_can_reopen()
    }
    pub async fn apply(&self, picked: &BTreeSet<usize>) -> Result<Vec<String>> {
        ensure!(!self.destination.read_only, tr("目标连接为只读"));
        let selected = self.selection(picked)?;
        let names = selected
            .iter()
            .map(|s| s.table.as_str())
            .collect::<BTreeSet<_>>();
        let db = &self.destination.db;
        self.check(db, &names).await?;
        if !db.kind.info().transactional_ddl {
            for (i, step) in selected.iter().enumerate() {
                db.driver
                    .execute_object_sql(&step.sql)
                    .await
                    .with_context(|| {
                        tf!(
                            "第 {} 步失败 · 已完成 {i} 步，可能已部分提交，请重新比较",
                            "Step {} failed · {i} steps completed. Some changes may be committed, \
                             so compare again",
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
                    anyhow::bail!(tf!(
                        "第 {} 步结构同步失败 · {}",
                        "Structure sync step {} failed · {}",
                        i + 1,
                        err.root_cause()
                    ));
                }
                return Err(err.context(tr("结构同步未完成，请重新比较")));
            }
        }
        let mut after = BTreeMap::new();
        for &name in &names {
            after.insert(
                name,
                db.schema(name).await.with_context(|| {
                    tf!(
                        "已提交，但无法复核目标表 {name}",
                        "Committed, but target table {name} could not be checked again"
                    )
                })?,
            );
        }
        for step in selected {
            ensure!(
                step.verified(&after[step.table.as_str()]),
                tf!(
                    "已提交，但未通过复核 · {}，请重新比较",
                    "Committed, but the check failed · {}. Compare again",
                    step.title()
                )
            );
        }
        Ok(names.into_iter().map(str::to_owned).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::listed_name, studio::compare::live};
    fn sqlite() -> Result<Source> {
        Ok(Source {
            driver: std::sync::Arc::new(crate::engine::sqlite::driver::SqliteDriver::open(
                ":memory:",
            )?),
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
        if db.kind.is_mysql_family() {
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
                .any(|s| s.ends_with("sync_new"))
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
        run(if db.kind == Db::SqlServer {
            "ALTER TABLE sync_existing ADD extra INTEGER"
        } else {
            "ALTER TABLE sync_existing ADD COLUMN extra INTEGER"
        })
        .await?;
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
        let tables = ["sync_existing", "sync_new"].map(|name| listed_name(&db.kind, name));
        assert_eq!(p.apply(&all).await?, tables);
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
    #[ignore = "Requires a disposable Docker relational database"]
    async fn live_column_changes_keep_defaults_and_comments() -> Result<()> {
        let db = crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?;
        let token = CancellationToken::new();
        let comment = if db.kind.is_mysql_family() {
            " COMMENT 'kept'"
        } else {
            ""
        };
        let create = |a: &str, b: &str, c: &str| {
            format!(
                "CREATE TABLE alter_me (id INTEGER NOT NULL PRIMARY KEY, a {a}{comment}, b \
                 INTEGER {b}, c {c})"
            )
        };
        let run = async |sql: String| db.driver.execute_object_sql(&sql).await;
        run(create(
            "VARCHAR(30) DEFAULT 'x' NOT NULL",
            "DEFAULT 4 NOT NULL",
            "VARCHAR(9)",
        ))
        .await?;
        let wanted = live(&db, "wanted".into(), &token).await?;
        run("DROP TABLE alter_me".into()).await?;
        run(create(
            "VARCHAR(10) DEFAULT 'x'",
            "DEFAULT 4",
            "VARCHAR(40)",
        ))
        .await?;
        run("INSERT INTO alter_me (id, c) VALUES (1, 'short')".into()).await?;
        let plan = |now: Dictionary| {
            Plan::build_with_options(target(&db), &wanted, &now, None, true, true, &token)
        };
        let changes = plan(live(&db, "now".into(), &token).await?)?;
        changes.apply(&(0..changes.steps.len()).collect()).await?;
        let table = db.schema("alter_me").await?;
        let [_, a, b, c] = table.columns.as_slice() else {
            anyhow::bail!("unexpected columns")
        };
        assert!(a.data_type.contains("30") && !a.nullable, "{a:?}");
        assert!(a.default_value.as_deref().is_some_and(|v| v.contains('x')));
        assert!(comment.is_empty() || a.comment.as_deref() == Some("kept"));
        assert!(!b.nullable && b.default_value.as_deref().is_some_and(|v| v.contains('4')));
        assert!(c.data_type.contains('9') && c.nullable, "{c:?}");
        let rest = plan(live(&db, "after".into(), &token).await?)?;
        assert!(
            rest.steps.is_empty(),
            "{}",
            rest.script(&(0..rest.steps.len()).collect())?
        );
        run("DROP TABLE alter_me".into()).await?;
        Ok(())
    }
    #[test]
    fn test_should_never_downgrade_types_of_existing_columns() {
        let column = |data_type: &str| TableColumn {
            name: "x".into(),
            data_type: data_type.into(),
            nullable: true,
            default_value: None,
            primary_key: false,
            extra: String::new(),
            comment: None,
        };
        for (kind, name) in [
            (Db::Postgres, "mood"),
            (Db::Postgres, "inet"),
            (Db::Postgres, "integer[]"),
            (Db::Mysql, "enum('a','B')"),
            (Db::SqlServer, "hierarchyid"),
            (Db::Oracle, "XMLTYPE"),
        ] {
            assert_eq!(
                changed_type(&column(name), &column(name), &kind, true),
                None,
                "{name}"
            );
        }
        let change =
            |kind: Db, from: &str, to: &str| changed_type(&column(to), &column(from), &kind, true);
        assert_eq!(change(Db::Postgres, "text", "mood"), None);
        assert_eq!(
            change(Db::Postgres, "text", "interval").as_deref(),
            Some("interval")
        );
        assert_eq!(
            change(Db::Mysql, "varchar(9)", "enum('a','B')").as_deref(),
            Some("enum('a','B')")
        );
        for attack in [
            "enum('a'); DROP TABLE x; --')",
            r"enum('a\\'),'b')",
            "inet[]; DROP",
        ] {
            assert_eq!(change(Db::Mysql, "text", attack), None, "{attack}");
            assert_eq!(change(Db::Postgres, "text", attack), None, "{attack}");
        }
    }
    #[tokio::test]
    #[ignore = "Requires a disposable Docker relational database"]
    async fn live_identical_tables_need_no_changes() -> Result<()> {
        let db = crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?;
        let token = CancellationToken::new();
        let (setup, columns, cleanup) = match db.kind {
            Db::Postgres => (
                "CREATE TYPE mood AS ENUM ('ok', 'Bad')",
                "a inet, b interval, c integer[], d mood, e money, f tstzrange, g varchar(20)[], \
                 h bit varying(8), i jsonb, j timestamptz(3), k tsvector, l name",
                "DROP TYPE mood",
            ),
            Db::Mysql | Db::MariaDb => (
                "",
                "a ENUM('x','Y'), b SET('p','Q'), c YEAR, d POINT, e BIGINT UNSIGNED, f LONGBLOB, \
                 g DECIMAL(9,2) UNSIGNED, h BIT(4), i TINYINT(1), j DOUBLE, k TIMESTAMP(3) NULL, \
                 l JSON",
                "",
            ),
            Db::Oracle => (
                "",
                "a XMLTYPE, b INTERVAL DAY(3) TO SECOND(2), c INTERVAL YEAR TO MONTH, d RAW(8), e \
                 NVARCHAR2(9), f TIMESTAMP(3) WITH TIME ZONE, g FLOAT, h NCLOB, i ROWID, j \
                 NUMBER(5,-2), k CHAR(3 CHAR), l DATE",
                "",
            ),
            Db::SqlServer => (
                "CREATE TYPE mood FROM nvarchar(9) NOT NULL",
                "a uniqueidentifier, b money, c datetimeoffset(3), d mood, e varbinary(20), f \
                 nvarchar(max), g decimal(9,2), h bit, i xml, j time(2), k nchar(3), l \
                 smalldatetime",
                "DROP TYPE mood",
            ),
            _ => anyhow::bail!("unexpected test driver"),
        };
        let run = async |sql: &str| {
            if sql.is_empty() {
                return Ok(());
            }
            db.driver.execute_object_sql(sql).await.map(drop)
        };
        run(setup).await?;
        run(&format!(
            "CREATE TABLE same_types (id INTEGER NOT NULL PRIMARY KEY, {columns})"
        ))
        .await?;
        let wanted = live(&db, "wanted".into(), &token).await?;
        let plan = |now: Dictionary| {
            Plan::build_with_options(target(&db), &wanted, &now, None, true, true, &token)
        };
        let same = plan(live(&db, "now".into(), &token).await?)?;
        let same = same.steps.iter().map(|step| &step.sql).collect::<Vec<_>>();
        assert!(same.is_empty(), "{same:?}");
        // A new table keeps the types that have a safe declaration.
        let name = wanted.objects[0].name.clone();
        run(&format!("DROP TABLE {}", db.object(&name))).await?;
        let rebuild = plan(live(&db, "now".into(), &token).await?)?;
        let text = rebuild.script(&(0..rebuild.steps.len()).collect())?;
        rebuild
            .apply(&(0..rebuild.steps.len()).collect())
            .await
            .with_context(|| text.clone())?;
        let after = db.schema(&name).await?;
        let changed = wanted.objects[0]
            .columns
            .iter()
            .zip(&after.columns)
            .filter(|(old, new)| !same_type(&db.kind, &old.data_type, &new.data_type))
            .map(|(old, _)| old.name.to_ascii_lowercase())
            .collect::<Vec<_>>();
        // Only types that need another object, or have no safe declaration, are replaced.
        let replaced: &[&str] = match db.kind {
            Db::Postgres => &["d", "l"],
            Db::Oracle => &["i"],
            Db::SqlServer => &["d"],
            _ => &[],
        };
        assert_eq!(changed, replaced, "{text}");
        run(&format!("DROP TABLE {}", db.object(&name))).await?;
        run(cleanup).await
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

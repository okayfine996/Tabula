//! Interactive table transfer. An incomplete page is never a comparison
//! source. This protects target-only rows when the caller enables deletes.
use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use tokio_util::sync::CancellationToken;

use super::{
    Source,
    changes::{Change, Destination, Plan},
    check_cancel, quote_identifier, short_value,
};
use crate::{
    config::connection::DatabaseKind,
    db::{
        QueryResultSet,
        schema::{TableColumn, TableSchema},
        value::DbValue,
    },
    import,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Method {
    Create,
    Append,
    Sync,
}

#[derive(Clone, Debug)]
pub struct Mapping {
    pub target: String,
    pub source: Option<String>,
}

pub fn by_name(from: &TableSchema, to: &TableSchema, kind: &DatabaseKind) -> Vec<Mapping> {
    to.columns
        .iter()
        .filter(|c| c.primary_key || !import::is_non_importable_column(kind, c))
        .map(|col| {
            let candidates = from
                .columns
                .iter()
                .filter(|c| c.name.eq_ignore_ascii_case(&col.name))
                .collect::<Vec<_>>();
            let source = from
                .columns
                .iter()
                .find(|c| col.name == c.name)
                .or_else(|| {
                    if candidates.len() == 1 {
                        Some(candidates[0])
                    } else {
                        None
                    }
                })
                .map(|c| c.name.clone());
            Mapping {
                target: col.name.clone(),
                source,
            }
        })
        .collect()
}

#[derive(Clone)]
pub struct Request {
    pub from: String,
    pub to: String,
    pub method: Method,
    pub mapping: Vec<Mapping>,
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
    pub limit: usize,
}

fn primary_key_names(table: &TableSchema) -> Vec<String> {
    table
        .columns
        .iter()
        .filter(|c| c.primary_key)
        .map(|c| c.name.clone())
        .collect()
}

pub(super) fn type_name(field: &TableColumn, kind: &DatabaseKind) -> String {
    let ty = field.data_type.to_ascii_lowercase();
    let base = ty.split([' ', '(']).next().unwrap_or_default();
    let key = field.primary_key;
    let is_numeric = matches!(
        base,
        "numeric" | "decimal" | "number" | "money" | "smallmoney"
    );
    if is_numeric
        && let Some((_, tail)) = ty.split_once('(')
        && let Some((params, _)) = tail.split_once(')')
    {
        let numbers = params
            .split(',')
            .map(|s| s.trim().parse::<u16>())
            .collect::<Result<Vec<_>, _>>();
        if let Ok(numbers) = numbers
            && matches!(numbers.len(), 1 | 2)
        {
            let precision = numbers[0];
            let scale = numbers.get(1).copied().unwrap_or(0);
            if (1..=38).contains(&precision) && scale <= precision {
                return format!("DECIMAL({precision},{scale})");
            }
        }
    }
    let native = match base {
        "int" | "integer" | "bigint" | "smallint" | "tinyint" | "mediumint" | "bigserial"
        | "smallserial" | "serial" | "int2" | "int4" | "int8"
            if !ty.contains("unsigned") || base != "bigint" =>
        {
            if *kind == DatabaseKind::Sqlite {
                "INTEGER"
            } else {
                "BIGINT"
            }
        }
        "real" | "double" | "double precision" | "float" | "float4" | "float8" => match kind {
            DatabaseKind::Mysql => "DOUBLE",
            DatabaseKind::Postgres => "DOUBLE PRECISION",
            DatabaseKind::SqlServer => "FLOAT",
            _ => "REAL",
        },
        "blob" | "bytea" | "tinyblob" | "mediumblob" | "longblob" | "varbinary" | "binary"
        | "image" => match kind {
            DatabaseKind::Postgres => "BYTEA",
            DatabaseKind::Mysql => "LONGBLOB",
            DatabaseKind::SqlServer => "VARBINARY(MAX)",
            _ => "BLOB",
        },
        "boolean" | "bool" | "bit" => match kind {
            DatabaseKind::SqlServer => "BIT",
            DatabaseKind::Postgres => "BOOLEAN",
            _ => "BOOLEAN",
        },
        "date" => "DATE",
        "datetime" | "timestamp" | "datetime2" if !ty.contains("with time zone") => match kind {
            DatabaseKind::Postgres => "TIMESTAMP",
            DatabaseKind::SqlServer => "DATETIME2",
            DatabaseKind::Mysql => "DATETIME(6)",
            _ => "DATETIME",
        },
        _ => match kind {
            DatabaseKind::Mysql if key => "VARCHAR(191)",
            DatabaseKind::Mysql => "LONGTEXT",
            DatabaseKind::SqlServer if key => "NVARCHAR(256)",
            DatabaseKind::SqlServer => "NVARCHAR(MAX)",
            DatabaseKind::Postgres if is_numeric => "NUMERIC",
            _ => "TEXT",
        },
    };
    native.into()
}

/// Use a deliberately small, typed set of portable column declarations.
/// Source defaults, indexes, triggers and constraints are not copied as raw SQL.
pub fn portable_table(
    db: &Source,
    name: &str,
    source: &TableSchema,
) -> Result<(TableSchema, String)> {
    create_table_as(db, name, source, |c| type_name(c, &db.kind))
}
pub(super) fn create_table_as(
    db: &Source,
    name: &str,
    source: &TableSchema,
    mapped: impl Fn(&TableColumn) -> String,
) -> Result<(TableSchema, String)> {
    let kind = &db.kind;
    ensure!(
        !name.trim().is_empty() && !name.chars().any(char::is_control),
        "请填写有效的目标表名"
    );
    ensure!(
        *kind != DatabaseKind::SqlServer
            || name.split('.').count() <= 2 && name.split('.').all(|s| !s.is_empty()),
        "SQL Server 目标表名请使用 表名 或 架构.表名"
    );
    ensure!(!source.columns.is_empty(), "源表没有字段");
    let mut columns = vec![];
    let mut fields = vec![];
    for c in &source.columns {
        let ty = mapped(c);
        let nullable = c.nullable && !c.primary_key;
        fields.push(format!(
            "{} {ty}{}",
            quote_identifier(kind, &c.name),
            if nullable { "" } else { " NOT NULL" }
        ));
        columns.push(TableColumn {
            name: c.name.clone(),
            data_type: ty,
            nullable,
            default_value: None,
            primary_key: c.primary_key,
            extra: String::new(),
            comment: None,
        });
    }
    let pk = primary_key_names(source);
    if !pk.is_empty() {
        let names = pk
            .iter()
            .map(|name| quote_identifier(kind, name))
            .collect::<Vec<_>>();
        fields.push(format!("PRIMARY KEY ({})", names.join(", ")));
    }
    let ddl = format!(
        "CREATE TABLE {} (\n  {}\n){}",
        db.object(name),
        fields.join(",\n  "),
        if *kind == DatabaseKind::Mysql {
            " ENGINE=InnoDB"
        } else {
            ""
        }
    );
    Ok((
        TableSchema {
            name: name.into(),
            columns,
            ddl: ddl.clone(),
            indexes: vec![],
            foreign_keys: vec![],
        },
        ddl,
    ))
}

fn index(set: &QueryResultSet, name: &str) -> Result<usize> {
    set.columns
        .iter()
        .position(|col| col.name == name)
        .with_context(|| format!("字段 {name} 不存在，请刷新后重试"))
}

fn canonical(v: &DbValue, col: &TableColumn) -> String {
    if let DbValue::Bytes(b) = v {
        return format!("b:{}", crate::db::value::hex_bytes(b));
    }
    if matches!(v, DbValue::Null) {
        return "null".into();
    }
    let s = v.display();
    let ty = col.data_type.to_ascii_lowercase();
    let base = ty.split([' ', '(']).next().unwrap_or("");
    if matches!(base, "bool" | "boolean" | "bit") || ty.starts_with("tinyint(1)") {
        match s.to_ascii_lowercase().as_str() {
            "true" | "1" => return "bool:1".into(),
            "false" | "0" => return "bool:0".into(),
            _ => {}
        }
    }
    if matches!(
        base,
        "decimal"
            | "numeric"
            | "int"
            | "smallint"
            | "bigint"
            | "integer"
            | "mediumint"
            | "tinyint"
            | "int2"
            | "int4"
            | "int8"
    ) {
        let trimmed = s.trim();
        let raw = trimmed.trim_start_matches(['+', '-']);
        let (whole, frac) = raw.split_once('.').unwrap_or((raw, ""));
        if !raw.is_empty()
            && whole
                .bytes()
                .chain(frac.bytes())
                .all(|b| b.is_ascii_digit())
        {
            let whole = whole.trim_start_matches('0');
            let frac = frac.trim_end_matches('0');
            let sign = if trimmed.starts_with('-') && (!whole.is_empty() || !frac.is_empty()) {
                "-"
            } else {
                ""
            };
            return format!("n:{sign}{whole}.{frac}");
        }
    }
    format!("v:{s}")
}

fn key(row: &[DbValue], columns: &[String], table: &TableSchema) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for field in table.columns.iter().filter(|c| c.primary_key) {
        let i = columns
            .iter()
            .position(|name| name == &field.name)
            .with_context(|| format!("缺少主键映射 {}", field.name))?;
        let value = row.get(i).context("记录缺少主键值")?;
        ensure!(
            !matches!(value, DbValue::Null),
            "主键字段 {} 为空，无法比较",
            field.name
        );
        out.push(canonical(value, field));
    }
    ensure!(!out.is_empty(), "目标表没有主键，无法同步，请选择追加模式");
    Ok(out)
}

fn sample_label(
    names: &[String],
    values: &[DbValue],
    wanted: impl Fn(usize, &str) -> bool,
) -> String {
    names
        .iter()
        .enumerate()
        .filter(|(i, c)| wanted(*i, c))
        .take(4)
        .map(|(i, c)| format!("{c}={}", short_value(&values[i])))
        .collect::<Vec<_>>()
        .join("  ·  ")
}

impl Request {
    pub async fn prepare(
        &self,
        db: &Source,
        dest: Destination,
        cancel: &CancellationToken,
    ) -> Result<Plan> {
        check_cancel(cancel)?;
        ensure!(super::relational(&dest.db.kind), "当前目标不支持表传输");
        ensure!(
            !std::sync::Arc::ptr_eq(&db.driver, &dest.db.driver) || self.from != self.to,
            "源表与目标表相同"
        );
        ensure!(
            self.method == Method::Sync || !self.delete,
            "只有同步模式可以删除目标独有行"
        );
        let schema = db.schema(&self.from).await?;
        let names = dest.db.driver.list_tables(&dest.db.namespace).await?;
        let (table, ddl, mapping) = if self.method == Method::Create {
            ensure!(!names.contains(&self.to), "目标表已存在，请选择其他表名");
            let (table, ddl) = portable_table(&dest.db, &self.to, &schema)?;
            let mapping = by_name(&schema, &table, &dest.db.kind);
            (table, Some(ddl), mapping)
        } else {
            ensure!(names.contains(&self.to), "请选择已有目标表");
            let table = dest.db.schema(&self.to).await?;
            (table, None, self.mapping.clone())
        };
        check_cancel(cancel)?;
        let source = db.sample(&self.from, self.limit).await?;
        ensure!(
            !source.partial(),
            "源表超过 {} 行，请提高上限或使用文件导出。不会对不完整的数据执行同步",
            self.limit
        );
        let mut target = None;
        if self.method == Method::Sync {
            let set = dest.db.sample(&self.to, self.limit).await?;
            ensure!(
                !set.partial(),
                "目标表超过 {} 行，请提高上限再比较",
                self.limit
            );
            target = Some(set.set);
        }
        check_cancel(cancel)?;
        let mut plan = Plan::new(dest, table, ddl);
        self.compare(&mut plan, &source.set, target.as_ref(), &mapping, cancel)?;
        Ok(plan)
    }

    pub(super) fn compare(
        &self,
        plan: &mut Plan,
        source: &QueryResultSet,
        target: Option<&QueryResultSet>,
        mapping: &[Mapping],
        cancel: &CancellationToken,
    ) -> Result<()> {
        let kind = plan.target.db.kind.clone();
        let table = plan.table.clone();
        let mut positions = vec![];
        let mut names = vec![];
        let mut fields = vec![];
        let mut seen = BTreeSet::new();
        for m in mapping {
            let Some(name) = &m.source else { continue };
            let field = table
                .columns
                .iter()
                .find(|c| c.name == m.target)
                .with_context(|| format!("目标字段 {} 不存在", m.target))?;
            ensure!(seen.insert(&m.target), "目标字段 {} 重复映射", m.target);
            let key_only = self.method == Method::Sync && field.primary_key && !self.insert;
            ensure!(
                key_only || !import::is_non_importable_column(&kind, field),
                "目标列 {} 由数据库生成，请取消映射或关闭插入",
                m.target
            );
            positions.push(index(source, name)?);
            names.push(m.target.clone());
            fields.push(field);
        }
        ensure!(!names.is_empty(), "请至少映射一个字段");
        let pk = primary_key_names(&table);
        let target_names: Vec<_> = target
            .into_iter()
            .flat_map(|t| t.columns.iter().map(|c| c.name.clone()))
            .collect();
        let mut target_index = HashMap::new();
        if let Some(target) = target {
            ensure!(!pk.is_empty(), "目标表没有主键，无法进行数据同步");
            for name in &pk {
                ensure!(names.contains(name), "请映射完整主键，缺少 {name}");
            }
            for (i, row) in target.rows.iter().enumerate() {
                check_cancel(cancel)?;
                let k = key(row, &target_names, &table)?;
                ensure!(
                    target_index.insert(k, i).is_none(),
                    "目标中存在重复主键，请检查字段类型"
                );
            }
        }
        let target_positions = names
            .iter()
            .map(|name| {
                if let Some(t) = target {
                    index(t, name)
                } else {
                    Ok(0)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let mut incoming = HashSet::new();
        let mut matched = HashSet::new();
        for (i, row) in source.rows.iter().enumerate() {
            check_cancel(cancel)?;
            let values = positions
                .iter()
                .zip(&fields)
                .map(|(&col, field)| {
                    let v = row.get(col).context("源记录的字段数量不一致")?;
                    let value = import::checked_value(&kind, field, v, i + 1)?;
                    ensure!(
                        !matches!(value, DbValue::Null) || field.nullable,
                        "源数据第 {} 行 · {} 不能为空",
                        i + 1,
                        field.name
                    );
                    Ok(value)
                })
                .collect::<Result<Vec<_>>>()?;
            let key_label = || {
                if pk.is_empty() {
                    format!("第 {} 行", i + 1)
                } else {
                    sample_label(&names, &values, |idx, _| fields[idx].primary_key)
                }
            };
            if let Some(target) = target {
                let k = key(&values, &names, &table)?;
                let existing = target_index.get(&k).copied();
                ensure!(
                    incoming.insert(k),
                    "第 {} 行源记录的映射主键重复 · {}",
                    i + 1,
                    key_label()
                );
                if let Some(row_index) = existing {
                    matched.insert(row_index);
                    let previous = &target.rows[row_index];
                    let mut next = previous.clone();
                    for ((new, field), &j) in values.iter().zip(&fields).zip(&target_positions) {
                        let old = previous.get(j).context("目标记录缺少字段")?;
                        if !field.primary_key && canonical(old, field) != canonical(new, field) {
                            next[j] = new.clone();
                        }
                    }
                    if previous == &next {
                        plan.unchanged += 1;
                        continue;
                    }
                    if !self.update {
                        plan.retained += 1;
                        continue;
                    }
                    plan.update(&target_names, previous, &next)?;
                    if plan.differences.len() < 200 {
                        plan.differences.push(Change {
                            action: "更新",
                            key: key_label(),
                            before: sample_label(&target_names, previous, |j, _| {
                                previous[j] != next[j]
                            }),
                            after: sample_label(&target_names, &next, |j, _| {
                                previous[j] != next[j]
                            }),
                        });
                    }
                    continue;
                }
                if !self.insert {
                    plan.retained += 1;
                    continue;
                }
            }
            plan.insert(&names, &values)
                .with_context(|| format!("源数据第 {} 行", i + 1))?;
            if plan.differences.len() < 200 {
                plan.differences.push(Change {
                    action: "新增",
                    key: key_label(),
                    before: String::new(),
                    after: sample_label(&names, &values, |_, _| true),
                });
            }
        }
        if let Some(target) = target {
            for (i, row) in target.rows.iter().enumerate() {
                check_cancel(cancel)?;
                if matched.contains(&i) {
                    continue;
                }
                if !self.delete {
                    plan.retained += 1;
                    continue;
                }
                plan.delete(&target_names, row)?;
                if plan.differences.len() < 200 {
                    plan.differences.push(Change {
                        action: "删除",
                        key: sample_label(&target_names, row, |_, c| pk.iter().any(|x| x == c)),
                        before: sample_label(&target_names, row, |_, _| true),
                        after: String::new(),
                    });
                }
            }
        }
        check_cancel(cancel)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::demo;
    fn destination(db: &Source) -> Destination {
        Destination {
            db: db.clone(),
            label: "other".into(),
            read_only: false,
        }
    }
    fn request() -> Request {
        Request {
            from: "original".into(),
            to: "mirror".into(),
            method: Method::Sync,
            mapping: vec![],
            insert: true,
            update: true,
            delete: false,
            limit: 1000,
        }
    }
    async fn pair() -> Result<(Source, Source, Request)> {
        let db = demo().await?;
        let to = demo().await?;
        db.driver
            .execute_sql(
                "CREATE TABLE original(a TEXT,b INTEGER,n TEXT);
            INSERT INTO original VALUES('a|x',1,'change'),('b',2,NULL),('c',3,'x''y');",
            )
            .await?;
        to.driver
            .execute_sql(
                "CREATE TABLE mirror(a TEXT,b INTEGER,display TEXT,extra TEXT DEFAULT \
                 'keep',PRIMARY KEY(a,b));
            INSERT INTO mirror(a,b,display) VALUES('a|x',1,'stale'),('b',2,NULL),('a|x',2,'target \
                 only');",
            )
            .await?;
        let mut req = request();
        req.mapping = by_name(
            &db.schema("original").await?,
            &to.schema("mirror").await?,
            &to.kind,
        );
        req.mapping[2].source = Some("n".into());
        Ok((db, to, req))
    }
    #[tokio::test]
    async fn mapped_composite_sync_and_opt_in_deletes_are_idempotent() -> Result<()> {
        let (from, to, mut req) = pair().await?;
        let cancel = CancellationToken::new();
        let plan = req.prepare(&from, destination(&to), &cancel).await?;
        assert_eq!(
            (
                plan.inserts,
                plan.updates,
                plan.unchanged,
                plan.deletes,
                plan.retained
            ),
            (1, 1, 1, 0, 1)
        );
        assert_eq!(plan.apply().await?, 2);
        let no_op = req.prepare(&from, destination(&to), &cancel).await?;
        assert!(no_op.is_empty());
        req.delete = true;
        let delete = req.prepare(&from, destination(&to), &cancel).await?;
        assert_eq!(delete.deletes, 1);
        delete.apply().await?;
        let rows = to
            .rows("SELECT display, extra FROM mirror ORDER BY a")
            .await?;
        assert_eq!(rows.rows.len(), 3);
        assert_eq!(rows.rows[2][0].display(), "x'y");
        assert!(rows.rows.iter().all(|r| r[1].display() == "keep"));
        assert!(
            req.prepare(&from, destination(&to), &cancel)
                .await?
                .is_empty()
        );
        Ok(())
    }
    #[tokio::test]
    async fn sync_refuses_incomplete_duplicate_or_missing_keys() -> Result<()> {
        let (from, to, mut request) = pair().await?;
        let token = CancellationToken::new();
        request.limit = 2;
        request.delete = true;
        assert!(
            request
                .prepare(&from, destination(&to), &token)
                .await
                .is_err()
        );
        request.limit = 20;
        from.rows("INSERT INTO original VALUES ('b',2,'duplicate')")
            .await?;
        assert!(
            request
                .prepare(&from, destination(&to), &token)
                .await
                .is_err()
        );
        request.mapping[0].source = None;
        assert!(
            request
                .prepare(&from, destination(&to), &token)
                .await
                .is_err()
        );
        assert_eq!(to.driver.count_rows("mirror", None).await?, 3);
        Ok(())
    }
    #[tokio::test]
    async fn create_copy_can_be_synced_and_duplicate_append_rolls_back() -> Result<()> {
        let db = demo().await?;
        let mut req = Request {
            from: "orders".into(),
            to: "copy.\"订单".into(),
            method: Method::Create,
            ..request()
        };
        let cancel = CancellationToken::new();
        let plan = req.prepare(&db, destination(&db), &cancel).await?;
        assert_eq!(plan.inserts, 425);
        plan.apply().await?;
        req.method = Method::Sync;
        req.mapping = by_name(
            &db.schema("orders").await?,
            &db.schema(&req.to).await?,
            &db.kind,
        );
        assert!(
            req.prepare(&db, destination(&db), &cancel)
                .await?
                .is_empty()
        );
        req.method = Method::Append;
        assert!(
            req.prepare(&db, destination(&db), &cancel)
                .await?
                .apply()
                .await
                .is_err()
        );
        assert_eq!(db.driver.count_rows(&req.to, None).await?, 425);
        Ok(())
    }
}

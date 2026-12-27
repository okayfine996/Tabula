//! Interactive table transfer. An incomplete page is never a comparison
//! source. This protects target-only rows when the caller enables deletes.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};

use anyhow::{Context, Result, ensure};
use regex::Regex;
use tokio_util::sync::CancellationToken;

use super::{
    Source, carried_name,
    changes::{Change, Destination, Plan},
    check_cancel, listed_name, quote_identifier, short_value,
};
use crate::{
    config::connection::DatabaseKind,
    db::{
        QueryResultSet,
        schema::{TableColumn, TableSchema},
        value::DbValue,
    },
    engine::TableName,
    i18n::{tf, tr},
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

/// The type of a column that holds the values of `field` from any engine.
pub(crate) fn type_name(field: &TableColumn, kind: &DatabaseKind) -> String {
    let Some(data) = kind.engine().data() else {
        return "TEXT".into();
    };
    let types = &data.rules().types;
    let ty = field.data_type.to_ascii_lowercase();
    let base = ty.split([' ', '(']).next().unwrap_or_default();
    let key = field.primary_key;
    let sized = |limit: u16| {
        let (_, tail) = ty.split_once('(')?;
        let digits = tail.split([')', ' ', ',']).next()?;
        digits
            .parse::<u16>()
            .ok()
            .filter(|size| (1..=limit).contains(size))
    };
    if let Some((pattern, limit)) = types.sized_text
        && matches!(
            base,
            "varchar" | "character" | "char" | "nvarchar" | "nchar" | "varchar2" | "nvarchar2"
        )
        && let Some(size) = sized(limit)
    {
        return pattern.replace("{}", &size.to_string());
    }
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
            types.any_integer
        }
        "real" | "double" | "double precision" | "float" | "float4" | "float8" | "binary_float"
        | "binary_double" => types.double,
        "blob" | "bytea" | "tinyblob" | "mediumblob" | "longblob" | "varbinary" | "binary"
        | "image" | "raw" => types.binary,
        "boolean" | "bool" | "bit" => types.boolean,
        "date" => "DATE",
        "datetime" | "timestamp" | "datetime2" if !ty.contains("with time zone") => types.datetime,
        "timestamp" | "timestamptz" | "datetimeoffset" if types.zoned_datetime.is_some() => {
            types.zoned_datetime.unwrap_or(types.text)
        }
        _ if is_numeric && types.number.is_some() => types.number.unwrap_or(types.text),
        _ if key => types.key_text,
        _ => types.text,
    };
    native.into()
}

/// Enumerate built-ins and numeric modifiers. Quoting arbitrary catalog types
/// would allow user-defined types with side effects on the destination.
pub(super) fn native_type(c: &TableColumn, kind: &DatabaseKind) -> Option<String> {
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
    kind.engine()
        .design()
        .is_some_and(|design| design.is_native_type(declared))
        .then(|| declared.to_owned())
}

/// The type of a column in a copy of its table. The same engine keeps the declaration, and another
/// one gets the closest portable type.
pub(super) fn column_type(field: &TableColumn, kind: &DatabaseKind, same_engine: bool) -> String {
    let portable = || type_name(field, kind);
    if !same_engine {
        return portable();
    }
    // A long text can be part of a key only with a prefix length, which the schema does not say.
    let types = kind.engine().data().map(|data| &data.rules().types);
    let short_key = field.primary_key && types.is_some_and(|types| types.key_text != types.text);
    native_type(field, kind)
        .filter(|native| !short_key || !native.ends_with("TEXT"))
        .unwrap_or_else(portable)
}

/// A table with the columns, the primary key and the `NOT NULL` constraints of `source`.
/// `same_engine` says that `source` comes from the engine of `db`, so that it keeps its types.
/// Source defaults, indexes, triggers and constraints are not copied as raw SQL.
pub fn portable_table(
    db: &Source,
    name: &str,
    source: &TableSchema,
    same_engine: bool,
) -> Result<(TableSchema, String)> {
    let kind = &db.kind;
    let name = &listed_name(kind, name);
    ensure!(
        !name.trim().is_empty() && !name.chars().any(char::is_control),
        tr("请填写有效的目标表名")
    );
    ensure!(
        !matches!(kind.rules().text.table_name, TableName::WithSchema(_))
            || name.split('.').count() <= 2 && name.split('.').all(|s| !s.is_empty()),
        tr("目标表名请使用 表名 或 架构.表名")
    );
    ensure!(!source.columns.is_empty(), tr("源表没有字段"));
    let mut columns = vec![];
    let mut fields = vec![];
    for c in &source.columns {
        let ty = column_type(c, kind, same_engine);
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
        kind.data()?.rules().table_suffix
    );
    Ok((
        TableSchema {
            name: name.clone(),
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
        .with_context(|| {
            tf!(
                "字段 {name} 不存在，请刷新后重试",
                "Column {name} does not exist. Refresh and try again"
            )
        })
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
            | "number"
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
            .with_context(|| {
                tf!(
                    "缺少主键映射 {}",
                    "The mapping for primary key {} is missing",
                    field.name
                )
            })?;
        let value = row.get(i).context(tr("记录缺少主键值"))?;
        ensure!(
            !matches!(value, DbValue::Null),
            tf!(
                "主键字段 {} 为空，无法比较",
                "Primary key column {} is null and cannot be compared",
                field.name
            )
        );
        out.push(canonical(value, field));
    }
    ensure!(
        !out.is_empty(),
        tr("目标表没有主键，无法同步，请选择追加模式")
    );
    Ok(out)
}

/// The most fields that a row of the preview spells out.
const MAX_LABEL_FIELDS: usize = 6;

fn sample_label(
    names: &[String],
    values: &[DbValue],
    wanted: impl Fn(usize, &str) -> bool,
) -> String {
    let mut shown = names
        .iter()
        .enumerate()
        .filter(|(i, c)| wanted(*i, c))
        .map(|(i, c)| format!("{c}={}", short_value(&values[i])))
        .collect::<Vec<_>>();
    let hidden = shown.len().saturating_sub(MAX_LABEL_FIELDS);
    if hidden > 0 {
        shown.truncate(MAX_LABEL_FIELDS);
        shown.push(tf!("另有 {hidden} 个字段", "{hidden} more"));
    }
    shown.join(" · ")
}

pub mod stream;

struct Layout {
    source: TableSchema,
    table: TableSchema,
    ddl: Option<String>,
    mapping: Vec<Mapping>,
}

/// A name for a copy that is not used in the target yet. Engines may fold case, so the
/// comparison ignores it.
///
/// # Errors
/// Returns an error when the target cannot be read or every candidate is taken.
pub async fn free_name(from: &DatabaseKind, target: &Source, table: &str) -> Result<String> {
    let table = carried_name(from, &target.kind, table);
    let mut taken = target.driver.list_tables(&target.namespace).await?;
    taken.extend(target.driver.list_views(&target.namespace).await?);
    std::iter::once(table.clone())
        .chain(std::iter::once(format!("{table}_copy")))
        .chain((2..=200).map(|n| format!("{table}_copy{n}")))
        .find(|name| {
            !taken
                .iter()
                .any(|t| t.to_lowercase() == name.to_lowercase())
        })
        .context(tr("目标库中已有过多同名副本，请先整理"))
}

impl Request {
    /// Copies a whole table under a new name.
    pub fn copy(from: String, to: String) -> Self {
        Self {
            from,
            to,
            method: Method::Create,
            mapping: vec![],
            insert: true,
            update: false,
            delete: false,
            limit: 100_000,
        }
    }

    async fn layout(
        &self,
        db: &Source,
        dest: &Destination,
        cancel: &CancellationToken,
    ) -> Result<Layout> {
        check_cancel(cancel)?;
        ensure!(super::relational(&dest.db.kind), tr("当前目标不支持表传输"));
        ensure!(
            !std::sync::Arc::ptr_eq(&db.driver, &dest.db.driver)
                || listed_name(&db.kind, &self.from) != listed_name(&db.kind, &self.to),
            tr("源表与目标表相同")
        );
        ensure!(
            self.method == Method::Sync || !self.delete,
            tr("只有同步模式可以删除目标独有行")
        );
        let mut schema = db.schema(&self.from).await?;
        let date_has_time =
            |kind: &DatabaseKind| kind.data().map(|data| data.rules().reads.date_has_time);
        if date_has_time(&db.kind)? && !date_has_time(&dest.db.kind)? {
            // A DATE on the target would drop the time of day.
            for column in &mut schema.columns {
                if column.data_type == "DATE" {
                    column.data_type = "TIMESTAMP(0)".into();
                }
            }
        }
        let names = dest.db.driver.list_tables(&dest.db.namespace).await?;
        let to = listed_name(&dest.db.kind, &self.to);
        let (table, ddl, mapping) = if self.method == Method::Create {
            ensure!(!names.contains(&to), tr("目标表已存在，请选择其他表名"));
            let (table, ddl) = portable_table(&dest.db, &to, &schema, db.kind == dest.db.kind)?;
            let mapping = by_name(&schema, &table, &dest.db.kind);
            (table, Some(ddl), mapping)
        } else {
            ensure!(names.contains(&to), tr("请选择已有目标表"));
            let table = dest.db.schema(&to).await?;
            (table, None, self.mapping.clone())
        };
        check_cancel(cancel)?;
        Ok(Layout {
            source: schema,
            table,
            ddl,
            mapping,
        })
    }
    pub async fn prepare(
        &self,
        db: &Source,
        dest: Destination,
        cancel: &CancellationToken,
    ) -> Result<Plan> {
        let Layout {
            table,
            ddl,
            mapping,
            ..
        } = self.layout(db, &dest, cancel).await?;
        let source = db.sample(&self.from, self.limit).await?;
        ensure!(
            !source.partial(),
            tf!(
                "源表超过 {} 行，请提高上限或使用文件导出。不会对不完整的数据执行同步",
                "The source table has more than {} rows. Raise the limit or export to a file. \
                 Incomplete data is not synced",
                self.limit
            )
        );
        let mut target = None;
        if self.method == Method::Sync {
            let set = dest.db.sample(&self.to, self.limit).await?;
            ensure!(
                !set.partial(),
                tf!(
                    "目标表超过 {} 行，请提高上限再比较",
                    "The target table has more than {} rows. Raise the limit before you compare",
                    self.limit
                )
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
                .with_context(|| {
                    tf!(
                        "目标字段 {} 不存在",
                        "Target column {} does not exist",
                        m.target
                    )
                })?;
            ensure!(
                seen.insert(&m.target),
                tf!(
                    "目标字段 {} 重复映射",
                    "Target column {} is mapped more than once",
                    m.target
                )
            );
            let key_only = self.method == Method::Sync && field.primary_key && !self.insert;
            ensure!(
                key_only || !import::is_non_importable_column(&kind, field),
                tf!(
                    "目标列 {} 由数据库生成，请取消映射或关闭插入",
                    "The database generates target column {}. Remove the mapping or turn off \
                     inserting",
                    m.target
                )
            );
            positions.push(index(source, name)?);
            names.push(m.target.clone());
            fields.push(field);
        }
        ensure!(!names.is_empty(), tr("请至少映射一个字段"));
        let pk = primary_key_names(&table);
        let target_names: Vec<_> = target
            .into_iter()
            .flat_map(|t| t.columns.iter().map(|c| c.name.clone()))
            .collect();
        let mut target_index = HashMap::new();
        if let Some(target) = target {
            ensure!(!pk.is_empty(), tr("目标表没有主键，无法进行数据同步"));
            for name in &pk {
                ensure!(
                    names.contains(name),
                    tf!(
                        "请映射完整主键，缺少 {name}",
                        "Map the full primary key. {name} is missing"
                    )
                );
            }
            for (i, row) in target.rows.iter().enumerate() {
                check_cancel(cancel)?;
                let k = key(row, &target_names, &table)?;
                ensure!(
                    target_index.insert(k, i).is_none(),
                    tr("目标中存在重复主键，请检查字段类型")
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
                    let v = row.get(col).context(tr("源记录的字段数量不一致"))?;
                    let value = import::checked_value(&kind, field, v, i + 1)?;
                    ensure!(
                        !matches!(value, DbValue::Null) || field.nullable,
                        tf!(
                            "源数据第 {} 行 · {} 不能为空",
                            "Source row {} · {} must not be null",
                            i + 1,
                            field.name
                        )
                    );
                    Ok(value)
                })
                .collect::<Result<Vec<_>>>()?;
            let key_label = || {
                if pk.is_empty() {
                    tf!("第 {} 行", "Row {}", i + 1)
                } else {
                    sample_label(&names, &values, |idx, _| fields[idx].primary_key)
                }
            };
            if let Some(target) = target {
                let k = key(&values, &names, &table)?;
                let existing = target_index.get(&k).copied();
                ensure!(
                    incoming.insert(k),
                    tf!(
                        "第 {} 行源记录的映射主键重复 · {}",
                        "Source row {} maps to a duplicate primary key · {}",
                        i + 1,
                        key_label()
                    )
                );
                if let Some(row_index) = existing {
                    matched.insert(row_index);
                    let previous = &target.rows[row_index];
                    let mut next = previous.clone();
                    for ((new, field), &j) in values.iter().zip(&fields).zip(&target_positions) {
                        let old = previous.get(j).context(tr("目标记录缺少字段"))?;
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
                .with_context(|| tf!("源数据第 {} 行", "Source row {}", i + 1))?;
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

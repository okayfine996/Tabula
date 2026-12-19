#[cfg(test)]
use std::path::Path;

use anyhow::{Context, Result};

use crate::{
    config::connection::DatabaseKind,
    db::{quote_identifier, schema::TableSchema, table_identifier, value::DbValue},
};
mod document;
mod files;
mod office;
pub use files::{DELIMITERS, FileOptions, FileSettings, Format, TextEncoding, load_file};

#[derive(Clone)]
pub struct ImportData {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<DbValue>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictStrategy {
    Abort,
    Ignore,
    Replace,
}

pub fn is_generated_column(kind: &DatabaseKind, column: &crate::db::schema::TableColumn) -> bool {
    let extra = column.extra.to_ascii_lowercase();
    extra.contains("identity")
        || extra.contains("computed")
        || extra.contains("generated") && !extra.contains("default_generated")
        || extra.contains("hidden")
        || extra.contains("auto_increment")
        || *kind == DatabaseKind::SqlServer
            && matches!(
                column.data_type.to_ascii_lowercase().as_str(),
                "timestamp" | "rowversion"
            )
}

pub fn is_non_importable_column(
    kind: &DatabaseKind,
    column: &crate::db::schema::TableColumn,
) -> bool {
    let extra = column.extra.to_ascii_lowercase();
    extra.contains("computed")
        || extra.contains("hidden")
        || extra.contains("generated")
            && !extra.contains("default_generated")
            && !extra.contains("identity")
        || *kind == DatabaseKind::SqlServer
            && (extra.contains("identity")
                || matches!(
                    column.data_type.to_ascii_lowercase().as_str(),
                    "timestamp" | "rowversion"
                ))
        || *kind == DatabaseKind::Postgres && extra.starts_with("generated always as identity")
}

pub struct InferredTable {
    kind: DatabaseKind,
    fields: String,
}

impl InferredTable {
    pub fn sql(&self, name: &str) -> String {
        format!(
            "CREATE TABLE {} (\n  {}\n){};",
            table_identifier(&self.kind, name),
            self.fields,
            if self.kind == DatabaseKind::Mysql {
                " ENGINE=InnoDB"
            } else {
                ""
            }
        )
    }
}

pub fn infer_table(kind: &DatabaseKind, data: &ImportData) -> Result<InferredTable> {
    anyhow::ensure!(!data.columns.is_empty(), "导入文件没有列名");
    let mut seen = std::collections::BTreeSet::new();
    for name in &data.columns {
        anyhow::ensure!(
            !name.trim().is_empty() && !name.contains(char::from(0)),
            "文件中存在空白或无效的列名"
        );
        let key = if *kind == DatabaseKind::Postgres {
            name.clone()
        } else {
            name.to_lowercase()
        };
        anyhow::ensure!(seen.insert(key), "文件中有重名列 · {name}");
    }
    let quote = |name: &str| quote_identifier(kind, name);
    let fields = data
        .columns
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let sample = data.rows.iter().take(100).filter_map(|row| row.get(index));
            let mut seen = false;
            let mut binary = false;
            let mut all_bool = true;
            let mut all_integer = true;
            let mut all_i64 = true;
            let mut all_plain_decimal = true;
            let mut all_numeric = true;
            let mut all_json = true;
            let mut max_integer_precision = 0;
            let mut max_decimal_integer_digits = 0;
            let mut max_decimal_scale = 0;
            for value in sample {
                binary |= matches!(value, DbValue::Bytes(_));
                let Some(text) = inferable_text(value) else {
                    continue;
                };
                seen = true;
                let lower = text.to_ascii_lowercase();
                all_bool &= matches!(lower.as_str(), "true" | "false");
                // Preserve identifiers such as ZIP codes and zero-padded SKU numbers.
                let digits = text.trim_start_matches(['+', '-']);
                let integer =
                    is_integer_text(&text) && !(digits.starts_with('0') && digits.len() > 1);
                all_integer &= integer;
                all_i64 &= text.parse::<i64>().is_ok();
                let decimal_parts = plain_decimal_parts(&text);
                all_plain_decimal &= decimal_parts.is_some();
                if integer {
                    max_integer_precision =
                        max_integer_precision.max(text.trim_start_matches(['-', '+']).len());
                }
                if let Some((integer_digits, scale)) = decimal_parts {
                    max_decimal_integer_digits = max_decimal_integer_digits.max(integer_digits);
                    max_decimal_scale = max_decimal_scale.max(scale);
                }
                all_numeric &= text.parse::<f64>().is_ok();
                all_json &= serde_json::from_str::<serde_json::Value>(&text).is_ok();
            }
            let ty = if binary {
                match kind {
                    DatabaseKind::Postgres => "BYTEA",
                    DatabaseKind::Mysql => "LONGBLOB",
                    DatabaseKind::SqlServer => "VARBINARY(MAX)",
                    _ => "BLOB",
                }
                .to_string()
            } else if !seen {
                if *kind == DatabaseKind::SqlServer {
                    "NVARCHAR(MAX)".to_string()
                } else {
                    "TEXT".to_string()
                }
            } else if all_bool {
                match kind {
                    DatabaseKind::Postgres => "BOOLEAN".to_string(),
                    DatabaseKind::SqlServer => "BIT".to_string(),
                    _ => "INTEGER".to_string(),
                }
            } else if all_integer {
                if all_i64 {
                    match kind {
                        DatabaseKind::Mysql => "BIGINT".to_string(),
                        DatabaseKind::Postgres => "BIGINT".to_string(),
                        DatabaseKind::SqlServer => "BIGINT".to_string(),
                        _ => "INTEGER".to_string(),
                    }
                } else {
                    match kind {
                        DatabaseKind::Mysql if max_integer_precision <= 65 => {
                            format!("DECIMAL({max_integer_precision},0)")
                        }
                        DatabaseKind::Postgres => "NUMERIC".to_string(),
                        DatabaseKind::SqlServer if max_integer_precision <= 38 => {
                            format!("DECIMAL({max_integer_precision},0)")
                        }
                        DatabaseKind::Mysql => "LONGTEXT".to_string(),
                        DatabaseKind::SqlServer | DatabaseKind::Sqlite => "TEXT".to_string(),
                        _ => "TEXT".to_string(),
                    }
                }
            } else if all_plain_decimal {
                let decimal_precision = max_decimal_integer_digits + max_decimal_scale;
                match kind {
                    DatabaseKind::Mysql if decimal_precision <= 65 && max_decimal_scale <= 30 => {
                        format!(
                            "DECIMAL({},{})",
                            decimal_precision.max(1),
                            max_decimal_scale
                        )
                    }
                    DatabaseKind::Postgres => "NUMERIC".to_string(),
                    DatabaseKind::SqlServer if decimal_precision <= 38 => format!(
                        "DECIMAL({},{})",
                        decimal_precision.max(1),
                        max_decimal_scale
                    ),
                    DatabaseKind::Mysql => "LONGTEXT".to_string(),
                    DatabaseKind::SqlServer | DatabaseKind::Sqlite => "TEXT".to_string(),
                    _ => "TEXT".to_string(),
                }
            } else if all_numeric {
                match kind {
                    DatabaseKind::SqlServer => "NVARCHAR(MAX)".to_string(),
                    _ => "TEXT".to_string(),
                }
            } else if all_json {
                match kind {
                    DatabaseKind::Postgres => "JSONB".to_string(),
                    DatabaseKind::Mysql => "JSON".to_string(),
                    DatabaseKind::SqlServer => "NVARCHAR(MAX)".to_string(),
                    _ => "TEXT".to_string(),
                }
            } else {
                match kind {
                    DatabaseKind::Mysql => "LONGTEXT".to_string(),
                    DatabaseKind::Postgres => "TEXT".to_string(),
                    DatabaseKind::SqlServer => "NVARCHAR(MAX)".to_string(),
                    _ => "TEXT".to_string(),
                }
            };
            format!("{} {ty}", quote(name))
        })
        .collect::<Vec<_>>()
        .join(",\n  ");
    Ok(InferredTable {
        kind: kind.clone(),
        fields,
    })
}

fn inferable_text(value: &DbValue) -> Option<String> {
    match value {
        DbValue::Text(value) | DbValue::DateTime(value) | DbValue::Json(value) => {
            Some(value.clone())
        }
        DbValue::Int(value) => Some(value.to_string()),
        DbValue::Float(value) => Some(value.to_string()),
        DbValue::Bool(value) => Some(value.to_string()),
        DbValue::Bytes(_) | DbValue::Null => None,
    }
}

fn is_integer_text(value: &str) -> bool {
    let digits = value
        .strip_prefix('-')
        .or_else(|| value.strip_prefix('+'))
        .unwrap_or(value);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn plain_decimal_parts(value: &str) -> Option<(usize, usize)> {
    let unsigned = value
        .strip_prefix('-')
        .or_else(|| value.strip_prefix('+'))
        .unwrap_or(value);
    let (whole, fraction) = unsigned.split_once('.')?;
    if whole.is_empty()
        || fraction.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((whole.len(), fraction.len()))
}

/// The first preview detects the encoding. A manual selection is strict:
/// silently falling back would present incorrect text under the selected label.
#[cfg(test)]
fn read_file(path: &Path, preferred: Option<TextEncoding>) -> Result<(ImportData, TextEncoding)> {
    let (data, settings) = load_file(
        path,
        FileOptions {
            encoding: preferred,
            ..Default::default()
        },
    )?;
    Ok((
        data,
        settings.options.encoding.unwrap_or(TextEncoding::Utf8),
    ))
}
#[cfg(test)]
fn read_csv(content: &str) -> Result<ImportData> {
    files::delimited(content, &Default::default())
}

fn json_to_db_value(value: &serde_json::Value) -> DbValue {
    match value {
        serde_json::Value::Null => DbValue::Null,
        serde_json::Value::Bool(value) => DbValue::Bool(*value),
        serde_json::Value::Number(value) => value
            .as_i64()
            .map(DbValue::Int)
            .unwrap_or_else(|| DbValue::Text(value.to_string())),
        serde_json::Value::String(value) => DbValue::Text(value.clone()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            DbValue::Json(value.to_string())
        }
    }
}

pub fn default_mapping(
    kind: &DatabaseKind,
    source: &[String],
    schema: &TableSchema,
) -> Vec<Option<String>> {
    source
        .iter()
        .map(|column| {
            schema
                .columns
                .iter()
                .find(|target| target.name == *column && !is_generated_column(kind, target))
                .map(|target| target.name.clone())
        })
        .collect()
}

pub fn apply_mapping(source: &ImportData, mapping: &[Option<String>]) -> Result<ImportData> {
    if source.columns.len() != mapping.len() {
        anyhow::bail!("Column mapping does not match the imported file");
    }
    let mut seen = std::collections::HashSet::new();
    let selected = mapping
        .iter()
        .enumerate()
        .filter_map(|(source_index, target)| target.as_ref().map(|target| (source_index, target)))
        .map(|(source_index, target)| {
            if !seen.insert(target.clone()) {
                anyhow::bail!("Destination column {target} is mapped more than once");
            }
            Ok((source_index, target.clone()))
        })
        .collect::<Result<Vec<_>>>()?;
    if selected.is_empty() {
        anyhow::bail!("Map at least one input column to a destination column");
    }
    let columns = mapping.iter().filter_map(Clone::clone).collect::<Vec<_>>();
    let rows = source
        .rows
        .iter()
        .map(|row| {
            selected
                .iter()
                .map(|(index, _)| {
                    row.get(*index)
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("Input row is missing a mapped value"))
                })
                .collect::<Result<Vec<_>>>()
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(ImportData { columns, rows })
}

pub fn error_log_csv(
    source: &ImportData,
    detail: &str,
    row_index: Option<usize>,
) -> Result<Vec<u8>> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    let mut header = vec!["row_number".to_string()];
    header.extend(source.columns.iter().cloned());
    header.push("error".into());
    writer.write_record(header)?;
    if let Some(index) = row_index.filter(|index| *index < source.rows.len()) {
        let mut record = vec![(index + 1).to_string()];
        record.extend(source.rows[index].iter().map(DbValue::display));
        record.push(detail.to_string());
        writer.write_record(record)?;
    } else {
        let mut record = vec![String::new()];
        record.extend(std::iter::repeat_n(String::new(), source.columns.len()));
        record.push(detail.to_string());
        writer.write_record(record)?;
    }
    Ok(writer.into_inner()?)
}

/// Turn driver context into a one-based record number and keep useful constraint details.
pub fn import_error_detail(detail: &str, row_index: Option<usize>) -> String {
    let detail = detail
        .strip_prefix("IMPORT_VALIDATION_FAILED: ")
        .or_else(|| detail.strip_prefix("IMPORT_PREFLIGHT_FAILED: "))
        .unwrap_or(detail);
    let detail = detail
        .strip_prefix("IMPORT_ROW_INDEX=")
        .and_then(|s| s.split_once(':'))
        .filter(|(index, _)| index.parse::<usize>().is_ok())
        .map_or(detail, |(_, error)| error.trim_start());
    let row = match row_index {
        Some(n) if !detail.starts_with("第 ") => format!("第 {} 行 · ", n + 1),
        _ => String::new(),
    };
    if let Some(constraint) = detail.strip_prefix("UNIQUE constraint failed: ") {
        let field = constraint
            .split(": Error code ")
            .next()
            .unwrap_or(constraint);
        format!("{row}唯一键冲突 · {field}")
    } else if detail.contains("duplicate key value violates unique constraint")
        || detail.contains("Duplicate entry ")
        || detail.contains("Violation of PRIMARY KEY constraint")
        || detail.contains("Violation of UNIQUE KEY constraint")
    {
        format!("{row}唯一键冲突 · {detail}")
    } else {
        format!("{row}{detail}")
    }
}

pub fn error_row_index(detail: &str, row_count: usize) -> Option<usize> {
    let index = detail
        .split("IMPORT_ROW_INDEX=")
        .skip(1)
        .find_map(|context| context.split(':').next()?.trim().parse::<usize>().ok());
    if let Some(index) = index.filter(|index| *index < row_count) {
        return Some(index);
    }

    if let Some((_, suffix)) = detail.split_once("第 ")
        && let Some((n, _)) = suffix.split_once(" 行")
        && let Some(index) = n.parse::<usize>().ok().and_then(|v| v.checked_sub(1))
        && index < row_count
    {
        return Some(index);
    }
    let words = detail
        .split(|character: char| !character.is_ascii_alphanumeric())
        .collect::<Vec<_>>();
    words.windows(2).find_map(|pair| {
        if !pair[0].eq_ignore_ascii_case("row") {
            return None;
        }
        let row_number = pair[1].parse::<usize>().ok()?;
        let index = row_number.checked_sub(1)?;
        (index < row_count).then_some(index)
    })
}

/// Normalize one source value before either a file import or data transfer.
pub(crate) fn checked_value(
    kind: &DatabaseKind,
    field: &crate::db::schema::TableColumn,
    value: &DbValue,
    row: usize,
) -> Result<DbValue> {
    let v = coerce_boolean_import_value(kind, field, value, row)?;
    let v = coerce_binary_import_value(kind, field, &v, row)?;
    if matches!(&v,DbValue::Float(n) if !n.is_finite()) {
        anyhow::bail!(
            "Row {row}, column {} contains a non-finite number",
            field.name
        )
    }
    validate_numeric_value(kind, field, &v)
        .with_context(|| format!("第 {row} 行 · 字段 {}", field.name))?;
    validate_temporal_import_value(kind, field, &v, row)?;
    validate_json_import_value(kind, field, &v, row)?;
    Ok(v)
}

pub fn build_insert_statements(
    kind: &DatabaseKind,
    table: &str,
    columns: &[String],
    rows: &[Vec<DbValue>],
    schema: &TableSchema,
    strategy: ConflictStrategy,
) -> Result<Vec<String>> {
    if *kind == DatabaseKind::MongoDb {
        anyhow::bail!(
            "MongoDB import uses document operations and cannot generate SQL INSERT statements"
        );
    }
    if columns.is_empty() {
        anyhow::bail!("Select at least one mapped column");
    }
    let mut target_columns = Vec::with_capacity(columns.len());
    for column in columns {
        let target_column = schema
            .columns
            .iter()
            .find(|target| target.name == *column)
            .ok_or_else(|| anyhow::anyhow!("Unknown destination column {column}"))?;
        if is_non_importable_column(kind, target_column) {
            anyhow::bail!(
                "Generated or hidden destination column {column} cannot be imported directly"
            );
        }
        target_columns.push(target_column);
    }
    let quote = |identifier: &str| quote_identifier(kind, identifier);
    let target = table_identifier(kind, table);
    let column_sql = columns
        .iter()
        .map(|column| quote(column))
        .collect::<Vec<_>>()
        .join(", ");
    let mut statements = Vec::with_capacity(rows.len());
    for (row_number, row) in rows.iter().enumerate() {
        if row.len() != columns.len() {
            anyhow::bail!(
                "Imported row {} has an inconsistent number of values",
                row_number + 1
            );
        }
        let converted_row = target_columns
            .iter()
            .zip(row)
            .map(|(target, value)| checked_value(kind, target, value, row_number.saturating_add(1)))
            .collect::<Result<Vec<_>>>()?;
        let values = converted_row
            .iter()
            .map(|value| sql_literal(value, kind))
            .collect::<Vec<_>>()
            .join(", ");
        if *kind == DatabaseKind::SqlServer && strategy != ConflictStrategy::Abort {
            let primary_keys = schema
                .columns
                .iter()
                .filter(|column| column.primary_key)
                .map(|column| column.name.clone())
                .collect::<Vec<_>>();
            if primary_keys.is_empty()
                || primary_keys
                    .iter()
                    .any(|primary_key| !columns.contains(primary_key))
            {
                anyhow::bail!(
                    "SQL Server ignore/replace requires every primary-key column to be mapped"
                );
            }
            let predicate = primary_keys
                .iter()
                .map(|column| format!("target.{} = source.{}", quote(column), quote(column)))
                .collect::<Vec<_>>()
                .join(" AND ");
            let source_values = columns
                .iter()
                .map(|column| format!("source.{}", quote(column)))
                .collect::<Vec<_>>()
                .join(", ");
            let updates = if strategy == ConflictStrategy::Replace {
                columns
                    .iter()
                    .filter(|column| !primary_keys.contains(column))
                    .map(|column| format!("{0} = source.{0}", quote(column)))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let matched = if updates.is_empty() {
                String::new()
            } else {
                format!(" WHEN MATCHED THEN UPDATE SET {}", updates.join(", "))
            };
            statements.push(format!(
                "MERGE {target} WITH (HOLDLOCK) AS target USING (VALUES ({values})) AS source \
                 ({column_sql}) ON {predicate}{matched} WHEN NOT MATCHED THEN INSERT \
                 ({column_sql}) VALUES ({source_values});"
            ));
            continue;
        }
        let mut prefix = "INSERT";
        let mut suffix = String::new();
        match (kind, strategy) {
            (_, ConflictStrategy::Abort) => {}
            (DatabaseKind::Mysql, ConflictStrategy::Ignore) => prefix = "INSERT IGNORE",
            (DatabaseKind::Mysql, ConflictStrategy::Replace) => prefix = "REPLACE",
            (DatabaseKind::Postgres | DatabaseKind::Sqlite, ConflictStrategy::Ignore) => {
                suffix = " ON CONFLICT DO NOTHING".into();
            }
            (DatabaseKind::Postgres | DatabaseKind::Sqlite, ConflictStrategy::Replace) => {
                let keys = schema
                    .columns
                    .iter()
                    .filter(|column| column.primary_key && columns.contains(&column.name))
                    .map(|column| column.name.clone())
                    .collect::<Vec<_>>();
                let primary_key_count = schema
                    .columns
                    .iter()
                    .filter(|column| column.primary_key)
                    .count();
                if primary_key_count == 0 || keys.len() != primary_key_count {
                    anyhow::bail!("Replace requires every primary-key column to be mapped");
                }
                let updates = columns
                    .iter()
                    .filter(|column| !keys.contains(column))
                    .map(|column| format!("{} = excluded.{}", quote(column), quote(column)))
                    .collect::<Vec<_>>();
                if updates.is_empty() {
                    suffix = " ON CONFLICT DO NOTHING".into();
                } else {
                    let target = keys
                        .iter()
                        .map(|column| quote(column))
                        .collect::<Vec<_>>()
                        .join(", ");
                    suffix = format!(
                        " ON CONFLICT ({target}) DO UPDATE SET {}",
                        updates.join(", ")
                    );
                }
            }
            (DatabaseKind::Clickhouse, ConflictStrategy::Ignore | ConflictStrategy::Replace) => {
                anyhow::bail!(
                    "ClickHouse import does not support generic ignore/replace conflict strategies"
                )
            }
            (DatabaseKind::Redis, ConflictStrategy::Ignore | ConflictStrategy::Replace) => {
                anyhow::bail!("Redis does not support SQL import conflict strategies")
            }
            (DatabaseKind::SqlServer, ConflictStrategy::Ignore | ConflictStrategy::Replace) => {
                unreachable!("SQL Server conflict strategies are generated above")
            }
            (DatabaseKind::Odbc, _) => anyhow::bail!("通用 ODBC 连接仅支持作为导入源"),
            (DatabaseKind::MongoDb, ConflictStrategy::Ignore | ConflictStrategy::Replace) => {
                anyhow::bail!("MongoDB does not support generic SQL import conflict strategies")
            }
        }
        statements.push(format!(
            "{prefix} INTO {target} ({column_sql}) VALUES ({values}){suffix}"
        ));
    }
    Ok(statements)
}

pub(crate) fn key_predicate(
    kind: &DatabaseKind,
    columns: &[String],
    original: &[DbValue],
    schema: &TableSchema,
) -> Result<String> {
    anyhow::ensure!(
        columns.len() == original.len(),
        "记录与表格列不一致，请刷新后重试"
    );
    let mut keys = Vec::new();
    for column in schema.columns.iter().filter(|c| c.primary_key) {
        let name = &column.name;
        let index = columns
            .iter()
            .position(|c| c == name)
            .ok_or_else(|| anyhow::anyhow!("记录缺少主键字段 {name}，请刷新表格"))?;
        let value = &original[index];
        // SQLite rowid tables may accept nulls in non-integer or composite
        // primary keys. IS NULL can then match several unrelated rows.
        anyhow::ensure!(
            !matches!(value, DbValue::Null),
            "主键字段 {name} 为空，无法唯一定位该行"
        );
        keys.push(format!(
            "{} = {}",
            quote_identifier(kind, name),
            sql_literal(value, kind)
        ));
    }
    anyhow::ensure!(
        !keys.is_empty(),
        "此表没有主键，无法唯一定位要修改或删除的行"
    );
    Ok(keys.join(" AND "))
}

/// Compare the values read in the same snapshot as the key. Keep the
/// ordinary key comparison first so the DB can still use the primary index.
/// A stale row then affects zero records and aborts the whole transaction.
fn row_predicate(
    kind: &DatabaseKind,
    names: &[String],
    original: &[DbValue],
    schema: &TableSchema,
) -> Result<String> {
    let mut predicate = key_predicate(kind, names, original, schema)?;
    for (name, value) in names.iter().zip(original) {
        let field = schema
            .columns
            .iter()
            .find(|c| &c.name == name)
            .with_context(|| format!("字段 {name} 已不存在，请刷新表格"))?;
        if field.primary_key && !matches!(value, DbValue::Text(_) | DbValue::Json(_)) {
            continue;
        }
        let col = quote_identifier(kind, name);
        let ty = field
            .data_type
            .split(['(', ' '])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut literal = sql_literal(value, kind);
        if let DbValue::Float(v) = value
            && !v.is_finite()
        {
            anyhow::ensure!(
                *kind == DatabaseKind::Postgres,
                "字段 {name} 含有无法精确核对的非有限数值"
            );
            literal = if v.is_nan() {
                "'NaN'"
            } else if v.is_sign_negative() {
                "'-Infinity'"
            } else {
                "'Infinity'"
            }
            .into();
        }
        let condition = match (kind, value) {
            (_, DbValue::Null) => format!("{col} IS NULL"),
            (DatabaseKind::Sqlite, DbValue::Text(_) | DbValue::Json(_)) => {
                format!("{col} COLLATE BINARY = {literal}")
            }
            (DatabaseKind::Postgres, DbValue::Json(_) | DbValue::Text(_))
                if matches!(
                    ty.as_str(),
                    "json" | "text" | "varchar" | "citext" | "character" | "name"
                ) =>
            {
                format!(r#"{col}::text COLLATE "C" = {literal}"#)
            }
            // MySQL's native JSON driver can reformat whitespace. Compare
            // parsed JSON. MariaDB exposes the same column as LONGTEXT.
            (DatabaseKind::Mysql, DbValue::Json(_)) if ty == "json" => {
                format!("{col} = CAST({literal} AS JSON)")
            }
            (DatabaseKind::Mysql, DbValue::Text(_) | DbValue::Json(_)) => {
                format!("CAST(CONVERT({col} USING utf8mb4) AS BINARY) = CAST({literal} AS BINARY)")
            }
            (DatabaseKind::SqlServer, DbValue::Text(_) | DbValue::Json(_))
                if matches!(
                    ty.as_str(),
                    "text" | "ntext" | "varchar" | "nvarchar" | "char" | "nchar" | "xml"
                ) =>
            {
                format!(
                    "CONVERT(VARBINARY(MAX),CONVERT(NVARCHAR(MAX),{col})) = \
                     CONVERT(VARBINARY(MAX),{literal})"
                )
            }
            (DatabaseKind::SqlServer, DbValue::Bytes(_)) if ty == "image" => {
                format!("CONVERT(VARBINARY(MAX),{col}) = {literal}")
            }
            _ => format!("{col} = {literal}"),
        };
        predicate.push_str(" AND ");
        predicate.push_str(&condition);
    }
    Ok(predicate)
}

pub fn build_update_row_statement(
    kind: &DatabaseKind,
    table: &str,
    columns: &[String],
    original: &[DbValue],
    updated: &[DbValue],
    schema: &TableSchema,
) -> Result<String> {
    anyhow::ensure!(columns.len() == updated.len(), "修改后的记录与表格列不一致");
    let predicates = row_predicate(kind, columns, original, schema)?;
    let mut assignments = Vec::new();
    for (name, (old, new)) in columns.iter().zip(original.iter().zip(updated)) {
        if old == new {
            continue;
        }
        let field = schema
            .columns
            .iter()
            .find(|field| field.name == *name)
            .ok_or_else(|| anyhow::anyhow!("字段 {name} 已不存在，请刷新表格"))?;
        anyhow::ensure!(
            !is_non_importable_column(kind, field),
            "字段 {name} 由数据库生成，不能直接修改"
        );
        anyhow::ensure!(
            field.nullable || !matches!(new, DbValue::Null),
            "字段 {name} 不能为空"
        );
        assignments.push(format!(
            "{} = {}",
            quote_identifier(kind, name),
            sql_literal(new, kind)
        ));
    }
    anyhow::ensure!(!assignments.is_empty(), "此行没有待提交的修改");
    Ok(format!(
        "UPDATE {} SET {} WHERE {predicates}",
        table_identifier(kind, table),
        assignments.join(", ")
    ))
}

pub fn build_delete_row_statement(
    kind: &DatabaseKind,
    table: &str,
    columns: &[String],
    original: &[DbValue],
    schema: &TableSchema,
) -> Result<String> {
    let predicates = row_predicate(kind, columns, original, schema)?;
    Ok(format!(
        "DELETE FROM {} WHERE {predicates}",
        table_identifier(kind, table)
    ))
}

pub(crate) fn validate_numeric_value(
    kind: &DatabaseKind,
    column: &crate::db::schema::TableColumn,
    value: &DbValue,
) -> Result<()> {
    if matches!(value, DbValue::Null | DbValue::Bytes(_) | DbValue::Json(_)) {
        return Ok(());
    }
    let data_type = column.data_type.to_ascii_lowercase();
    let base = data_type
        .split('(')
        .next()
        .unwrap_or(&data_type)
        .split_whitespace()
        .next()
        .unwrap_or_default();
    if *kind == DatabaseKind::Mysql
        && (data_type.contains("unsigned") || data_type.contains("zerofill"))
        && numeric_import_text(value).is_some_and(|text| text.trim().starts_with('-'))
    {
        anyhow::bail!("该字段是无符号类型，不能输入负数");
    }
    if let Some((bits, unsigned)) = integer_type(kind, base, &data_type) {
        let text = numeric_import_text(value).unwrap_or_default();
        let parsed = text
            .trim()
            .parse::<i128>()
            .ok()
            .filter(|_| is_integer_text(text.trim()));
        let range = integer_range(bits, unsigned);
        if !parsed.is_some_and(|number| range.0 <= number && number <= range.1) {
            anyhow::bail!("请输入 {} 至 {} 之间的整数", range.0, range.1);
        }
        return Ok(());
    }
    if matches!(base, "decimal" | "numeric") {
        let Some(text) = numeric_import_text(value) else {
            return Ok(());
        };
        let Some((integer_digits, _fraction_digits, effective_scale)) = decimal_shape(&text) else {
            anyhow::bail!("请输入有效的小数，不支持科学计数法");
        };
        if let Some((precision, scale)) = decimal_type_params(&data_type) {
            let integer_capacity = precision.saturating_sub(scale);
            if effective_scale > scale || integer_digits > integer_capacity {
                anyhow::bail!("输入值超出 DECIMAL({precision},{scale}) 的精度范围");
            }
        }
        if *kind == DatabaseKind::Sqlite && matches!(base, "numeric" | "decimal") {
            let significant_digits = integer_digits + effective_scale;
            if significant_digits > 15 {
                anyhow::bail!("此数值超出 SQLite NUMERIC 的精确范围，请使用 TEXT 字段");
            }
        }
    }
    Ok(())
}

fn validate_temporal_import_value(
    kind: &DatabaseKind,
    column: &crate::db::schema::TableColumn,
    value: &DbValue,
    row_number: usize,
) -> Result<()> {
    if matches!(value, DbValue::Null) {
        return Ok(());
    }
    let data_type = column.data_type.to_ascii_lowercase();
    let is_datetime = data_type.starts_with("timestamp")
        || data_type.contains("datetime")
        || data_type.starts_with("smalldatetime");
    let is_date = !is_datetime && data_type.starts_with("date");
    let is_time = !is_datetime && data_type.starts_with("time");
    if !is_date && !is_time && !is_datetime {
        return Ok(());
    }
    let raw = match value {
        DbValue::Text(value) | DbValue::DateTime(value) => value.trim(),
        _ => {
            anyhow::bail!(
                "Row {row_number}, column {} requires a date/time string",
                column.name
            )
        }
    };
    let has_timezone = data_type.contains("with time zone")
        || data_type.contains("datetimeoffset")
        || *kind == DatabaseKind::Mysql && data_type.starts_with("timestamp");
    let valid = if is_date {
        chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_ok()
    } else if is_time {
        if has_timezone {
            chrono::DateTime::parse_from_rfc3339(&format!("2000-01-01T{raw}")).is_ok()
        } else {
            ["%H:%M:%S%.f", "%H:%M"]
                .iter()
                .any(|format| chrono::NaiveTime::parse_from_str(raw, format).is_ok())
        }
    } else if has_timezone {
        chrono::DateTime::parse_from_rfc3339(raw).is_ok()
    } else {
        chrono::DateTime::parse_from_rfc3339(raw).is_err()
            && (chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_ok()
                || [
                    "%Y-%m-%d %H:%M:%S%.f",
                    "%Y-%m-%dT%H:%M:%S%.f",
                    "%Y-%m-%d %H:%M",
                    "%Y-%m-%dT%H:%M",
                ]
                .iter()
                .any(|format| chrono::NaiveDateTime::parse_from_str(raw, format).is_ok()))
    };
    if !valid {
        let expected = if is_date {
            "YYYY-MM-DD"
        } else if has_timezone {
            "RFC 3339 date/time with an explicit UTC offset"
        } else if is_time {
            "HH:MM[:SS[.fraction]] without a UTC offset"
        } else {
            "ISO date/time without a UTC offset"
        };
        anyhow::bail!(
            "Row {row_number}, column {} must use {expected}",
            column.name
        );
    }
    if *kind != DatabaseKind::Sqlite {
        let precision = temporal_fractional_precision(kind, &data_type);
        if fractional_second_scale(raw) > precision {
            anyhow::bail!(
                "Row {row_number}, column {} exceeds its {precision}-digit fractional-second \
                 precision",
                column.name
            );
        }
    }
    if *kind == DatabaseKind::SqlServer && data_type.starts_with("smalldatetime") {
        let datetime = [
            "%Y-%m-%d %H:%M:%S%.f",
            "%Y-%m-%dT%H:%M:%S%.f",
            "%Y-%m-%d %H:%M",
            "%Y-%m-%dT%H:%M",
        ]
        .iter()
        .find_map(|format| chrono::NaiveDateTime::parse_from_str(raw, format).ok());
        if datetime.is_some_and(|datetime| {
            chrono::Timelike::second(&datetime) != 0 || chrono::Timelike::nanosecond(&datetime) != 0
        }) {
            anyhow::bail!(
                "Row {row_number}, column {} smalldatetime values must have zero seconds",
                column.name
            );
        }
    }
    Ok(())
}

fn validate_json_import_value(
    kind: &DatabaseKind,
    column: &crate::db::schema::TableColumn,
    value: &DbValue,
    row_number: usize,
) -> Result<()> {
    if matches!(value, DbValue::Null) {
        return Ok(());
    }
    let data_type = column.data_type.to_ascii_lowercase();
    let is_json = match kind {
        DatabaseKind::Mysql => data_type.starts_with("json"),
        DatabaseKind::Postgres => matches!(data_type.as_str(), "json" | "jsonb"),
        _ => false,
    };
    if !is_json {
        return Ok(());
    }
    let valid = match value {
        DbValue::Text(value) | DbValue::DateTime(value) | DbValue::Json(value) => {
            serde_json::from_str::<serde_json::Value>(value).is_ok()
        }
        DbValue::Bool(_) | DbValue::Int(_) => true,
        DbValue::Float(value) => value.is_finite(),
        DbValue::Bytes(_) | DbValue::Null => false,
    };
    if !valid {
        anyhow::bail!(
            "Row {row_number}, column {} requires valid JSON text",
            column.name
        );
    }
    Ok(())
}

fn temporal_fractional_precision(kind: &DatabaseKind, data_type: &str) -> usize {
    if let Some((_, parameters)) = data_type.split_once('(')
        && let Some(precision) = parameters
            .split_once(')')
            .and_then(|(precision, _)| precision.parse::<usize>().ok())
    {
        return precision;
    }
    match kind {
        DatabaseKind::Mysql => 0,
        DatabaseKind::Postgres => 6,
        DatabaseKind::SqlServer if data_type.starts_with("smalldatetime") => 0,
        DatabaseKind::SqlServer
            if data_type.starts_with("datetime2")
                || data_type.starts_with("datetimeoffset")
                || data_type.starts_with("time") =>
        {
            7
        }
        DatabaseKind::SqlServer if data_type.starts_with("datetime") => 3,
        _ => usize::MAX,
    }
}

fn fractional_second_scale(value: &str) -> usize {
    let Some(dot) = value.find('.') else {
        return 0;
    };
    let digits = value[dot + 1..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .map(char::from)
        .collect::<String>();
    digits.trim_end_matches('0').len()
}

fn coerce_boolean_import_value(
    kind: &DatabaseKind,
    column: &crate::db::schema::TableColumn,
    value: &DbValue,
    row_number: usize,
) -> Result<DbValue> {
    if matches!(value, DbValue::Null) {
        return Ok(DbValue::Null);
    }
    let data_type = column.data_type.to_ascii_lowercase();
    let base = data_type
        .split('(')
        .next()
        .unwrap_or(&data_type)
        .split_whitespace()
        .next()
        .unwrap_or_default();
    let is_boolean = match kind {
        DatabaseKind::Postgres => matches!(base, "bool" | "boolean"),
        DatabaseKind::SqlServer => base == "bit",
        DatabaseKind::Mysql => {
            matches!(base, "bool" | "boolean")
                || base == "tinyint" && data_type.contains("tinyint(1)")
        }
        DatabaseKind::Sqlite => matches!(base, "bool" | "boolean"),
        _ => false,
    };
    if !is_boolean {
        return Ok(value.clone());
    }
    let parsed = match value {
        DbValue::Bool(value) => Some(*value),
        DbValue::Int(0) => Some(false),
        DbValue::Int(1) => Some(true),
        DbValue::Float(value) if *value == 0.0 => Some(false),
        DbValue::Float(value) if *value == 1.0 => Some(true),
        DbValue::Text(value) | DbValue::DateTime(value) => {
            match value.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => Some(true),
                "false" | "0" => Some(false),
                _ => None,
            }
        }
        _ => None,
    };
    parsed.map(DbValue::Bool).ok_or_else(|| {
        anyhow::anyhow!(
            "Row {row_number}, column {} requires true/false or 1/0",
            column.name
        )
    })
}

fn coerce_binary_import_value(
    kind: &DatabaseKind,
    column: &crate::db::schema::TableColumn,
    value: &DbValue,
    row_number: usize,
) -> Result<DbValue> {
    if matches!(value, DbValue::Null | DbValue::Bytes(_)) {
        return Ok(value.clone());
    }
    let data_type = column.data_type.to_ascii_lowercase();
    let base = data_type
        .split('(')
        .next()
        .unwrap_or(&data_type)
        .split_whitespace()
        .next()
        .unwrap_or_default();
    let is_binary = match kind {
        DatabaseKind::Mysql => matches!(
            base,
            "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob"
        ),
        DatabaseKind::Postgres => base == "bytea",
        DatabaseKind::SqlServer => matches!(base, "binary" | "varbinary" | "image"),
        DatabaseKind::Sqlite => base == "blob",
        _ => false,
    };
    if !is_binary {
        return Ok(value.clone());
    }
    let bytes = match value {
        DbValue::Text(value) | DbValue::DateTime(value) => {
            if value
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("hex:"))
            {
                let hex = &value[4..];
                if hex.len() % 2 != 0 {
                    anyhow::bail!(
                        "Row {row_number}, column {} has an odd-length hex value",
                        column.name
                    );
                }
                hex.as_bytes()
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| {
                        let pair = std::str::from_utf8(pair)?;
                        u8::from_str_radix(pair, 16).map_err(Into::into)
                    })
                    .collect::<Result<Vec<_>>>()?
            } else if value
                .get(..7)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("base64:"))
            {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD
                    .decode(&value[7..])
                    .map_err(|error| {
                        anyhow::anyhow!(
                            "Row {row_number}, column {} has invalid base64 data: {error}",
                            column.name
                        )
                    })?
            } else {
                anyhow::bail!(
                    "Row {row_number}, column {} requires hex: or base64: encoded data",
                    column.name
                );
            }
        }
        DbValue::Json(value) => {
            let values: Vec<serde_json::Value> = serde_json::from_str(value).map_err(|error| {
                anyhow::anyhow!(
                    "Row {row_number}, column {} has invalid JSON byte data: {error}",
                    column.name
                )
            })?;
            values
                .into_iter()
                .map(|byte| {
                    byte.as_u64()
                        .filter(|byte| *byte <= u8::MAX as u64)
                        .map(|byte| byte as u8)
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "Row {row_number}, column {} JSON byte arrays must contain only \
                                 integers from 0 to 255",
                                column.name
                            )
                        })
                })
                .collect::<Result<Vec<_>>>()?
        }
        _ => anyhow::bail!(
            "Row {row_number}, column {} requires hex: or base64: encoded data, or a JSON byte \
             array",
            column.name
        ),
    };
    Ok(DbValue::Bytes(bytes))
}

fn integer_type(kind: &DatabaseKind, base: &str, data_type: &str) -> Option<(u32, bool)> {
    let bits = match (kind, base) {
        (DatabaseKind::Mysql, "tinyint") | (DatabaseKind::SqlServer, "tinyint") => 8,
        (DatabaseKind::Mysql, "smallint")
        | (DatabaseKind::Postgres, "smallint" | "int2")
        | (DatabaseKind::SqlServer, "smallint") => 16,
        (DatabaseKind::Mysql, "mediumint") => 24,
        (DatabaseKind::Mysql, "int" | "integer")
        | (DatabaseKind::Postgres, "int" | "integer" | "int4")
        | (DatabaseKind::SqlServer, "int") => 32,
        (DatabaseKind::Mysql, "bigint" | "serial")
        | (DatabaseKind::Postgres, "bigint" | "int8" | "serial")
        | (DatabaseKind::SqlServer, "bigint")
        | (
            DatabaseKind::Sqlite,
            "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint",
        ) => 64,
        _ => return None,
    };
    let unsigned = match kind {
        DatabaseKind::Mysql => data_type.contains("unsigned") || data_type.contains("zerofill"),
        DatabaseKind::SqlServer => base == "tinyint",
        _ => false,
    };
    Some((bits, unsigned))
}

fn integer_range(bits: u32, unsigned: bool) -> (i128, i128) {
    if unsigned {
        (0, (1_i128 << bits) - 1)
    } else {
        let magnitude = 1_i128 << (bits - 1);
        (-magnitude, magnitude - 1)
    }
}

fn numeric_import_text(value: &DbValue) -> Option<String> {
    match value {
        DbValue::Int(value) => Some(value.to_string()),
        DbValue::Float(value) if value.is_finite() => Some(value.to_string()),
        DbValue::Bool(value) => Some(if *value { "1" } else { "0" }.to_string()),
        DbValue::Text(value) | DbValue::DateTime(value) => Some(value.trim().to_string()),
        DbValue::Null | DbValue::Bytes(_) | DbValue::Json(_) => None,
        DbValue::Float(_) => None,
    }
}

fn decimal_type_params(data_type: &str) -> Option<(usize, usize)> {
    let parameters = data_type.split_once('(')?.1.strip_suffix(')')?;
    let mut parameters = parameters.split(',').map(str::trim);
    let precision = parameters.next()?.parse().ok()?;
    let scale = parameters.next().unwrap_or("0").parse().ok()?;
    Some((precision, scale))
}

fn decimal_shape(value: &str) -> Option<(usize, usize, usize)> {
    let unsigned = value
        .strip_prefix('-')
        .or_else(|| value.strip_prefix('+'))
        .unwrap_or(value);
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if integer.is_empty()
        || !integer.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((
        integer.trim_start_matches('0').len(),
        fraction.len(),
        fraction.trim_end_matches('0').len(),
    ))
}

pub fn build_default_insert_statement(kind: &DatabaseKind, table: &str) -> String {
    let target = table_identifier(kind, table);
    match kind {
        DatabaseKind::Mysql => format!("INSERT INTO {target} () VALUES ()"),
        _ => format!("INSERT INTO {target} DEFAULT VALUES"),
    }
}

pub(crate) fn sql_literal(value: &DbValue, kind: &DatabaseKind) -> String {
    match value {
        DbValue::Null => "NULL".into(),
        DbValue::Bool(value) => match kind {
            DatabaseKind::Mysql | DatabaseKind::SqlServer => if *value { "1" } else { "0" }.into(),
            _ => value.to_string(),
        },
        DbValue::Int(value) => value.to_string(),
        DbValue::Float(value) if value.is_finite() => value.to_string(),
        DbValue::Float(_) => "NULL".into(),
        DbValue::Bytes(bytes) => {
            let hex = crate::db::value::hex_bytes(bytes);
            match kind {
                DatabaseKind::Postgres => format!("decode('{hex}', 'hex')"),
                DatabaseKind::SqlServer => format!("0x{hex}"),
                _ => format!("X'{hex}'"),
            }
        }
        DbValue::Text(value) | DbValue::Json(value) | DbValue::DateTime(value) => {
            if *kind == DatabaseKind::Mysql {
                let hex = crate::db::value::hex_bytes(value.as_bytes());
                format!("CONVERT(X'{hex}' USING utf8mb4)")
            } else if *kind == DatabaseKind::Sqlite && value.contains('\0') {
                let hex = crate::db::value::hex_bytes(value.as_bytes());
                format!("CAST(X'{hex}' AS TEXT)")
            } else if *kind == DatabaseKind::SqlServer {
                format!("N'{}'", value.replace('\'', "''"))
            } else if *kind == DatabaseKind::Postgres && value.contains('\\') {
                format!("E'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
            } else {
                format!("'{}'", value.replace('\'', "''"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::db::schema::{TableColumn, TableSchema};

    fn schema(columns: Vec<TableColumn>) -> TableSchema {
        TableSchema {
            name: "items".into(),
            columns,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            ddl: String::new(),
        }
    }

    fn column(name: &str, data_type: &str, primary_key: bool, extra: &str) -> TableColumn {
        TableColumn {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            default_value: None,
            primary_key,
            extra: extra.into(),
            comment: None,
        }
    }

    #[test]
    fn staged_changes_require_the_complete_original_key_and_writable_columns() {
        let table = schema(vec![
            column("tenant", "TEXT", true, ""),
            column("id", "INTEGER", true, ""),
            column("value", "TEXT", false, ""),
            column("size", "INTEGER", false, "GENERATED STORED"),
        ]);
        let columns = table
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>();
        let kind = DatabaseKind::Sqlite;
        let row = vec![
            DbValue::Text("T'a".into()),
            DbValue::Int(17),
            DbValue::Null,
            DbValue::Int(0),
        ];
        let mut changed = row.clone();
        changed[1] = DbValue::Int(18);
        let update = |values: &[DbValue]| {
            build_update_row_statement(&kind, "items", &columns, &row, values, &table)
        };
        let delete = |values: &[DbValue]| {
            build_delete_row_statement(&kind, "items", &columns, values, &table)
        };
        assert_eq!(
            update(&changed).unwrap(),
            r#"UPDATE main."items" SET "id" = 18 WHERE "tenant" = 'T''a' AND "id" = 17 AND "tenant" COLLATE BINARY = 'T''a' AND "value" IS NULL AND "size" = 0"#
        );
        assert_eq!(
            delete(&row).unwrap(),
            r#"DELETE FROM main."items" WHERE "tenant" = 'T''a' AND "id" = 17 AND "tenant" COLLATE BINARY = 'T''a' AND "value" IS NULL AND "size" = 0"#
        );
        changed[3] = DbValue::Int(100);
        assert!(update(&changed).is_err());
        changed[0] = DbValue::Null;
        assert!(delete(&changed).is_err());
        assert!(
            build_update_row_statement(&kind, "items", &columns, &changed, &row, &table).is_err()
        );
        assert!(
            build_delete_row_statement(&kind, "items", &columns[1..], &row[1..], &table).is_err()
        );
    }

    #[tokio::test]
    async fn grid_transactions_roll_back_previous_edits_when_the_match_is_not_unique() -> Result<()>
    {
        use crate::db::{DatabaseDriver, sqlite::SqliteDriver};
        let driver = SqliteDriver::open(":memory:")?;
        driver
            .execute_sql(
                "CREATE TABLE items (id TEXT PRIMARY KEY, label TEXT);
            INSERT INTO items VALUES (NULL,'one'),(NULL,'two'),('k','old')",
            )
            .await?;
        for ambiguous in [
            "DELETE FROM items WHERE id IS NULL",
            "UPDATE items SET label='bad' WHERE id='missing'",
        ] {
            let result = driver
                .execute_transaction(&[
                    "UPDATE items SET label='new' WHERE id='k'".into(),
                    ambiguous.into(),
                ])
                .await;
            assert!(result.is_err());
            assert_eq!(driver.count_rows("items", None).await?, 3);
            assert_eq!(driver.count_rows("items", Some("label='old'")).await?, 1);
        }
        // Explicit SQL scripts may still intentionally modify multiple records.
        driver.execute_sql("UPDATE items SET label='ok'").await?;
        assert_eq!(driver.count_rows("items", Some("label='ok'")).await?, 3);
        Ok(())
    }

    #[test]
    fn reads_csv_with_bom_quoted_fields_and_gbk_encoding() {
        let mut file = tempfile::Builder::new()
            .suffix(".csv")
            .tempfile()
            .expect("temporary CSV");
        file.write_all(b"\xef\xbb\xbfname,note\r\n\"Ada, Lovelace\",\"line 1\nline 2\"\r\n")
            .expect("write UTF-8 CSV");
        let (data, encoding) = read_file(file.path(), None).expect("read UTF-8 CSV");
        assert_eq!(encoding, TextEncoding::Utf8);
        assert_eq!(data.columns, ["name", "note"]);
        assert_eq!(data.rows.len(), 1);
        assert_eq!(data.rows[0][0], DbValue::Text("Ada, Lovelace".into()));
        assert_eq!(data.rows[0][1], DbValue::Text("line 1\nline 2".into()));

        let mut gbk = tempfile::Builder::new()
            .suffix(".csv")
            .tempfile()
            .expect("temporary GBK CSV");
        let (encoded, _, had_errors) = encoding_rs::GBK.encode("名称,备注\n数据库,可用\n");
        assert!(!had_errors);
        gbk.write_all(&encoded).expect("write GBK CSV");
        let (data, encoding) = read_file(gbk.path(), None).expect("read GBK CSV");
        assert_eq!(encoding, TextEncoding::Gbk);
        assert!(read_file(gbk.path(), Some(TextEncoding::Utf8)).is_err());
        assert_eq!(data.columns, ["名称", "备注"]);
        assert_eq!(data.rows[0][0], DbValue::Text("数据库".into()));
    }

    #[test]
    fn reads_json_union_of_fields_and_preserves_large_numbers() {
        let mut file = tempfile::Builder::new()
            .suffix(".json")
            .tempfile()
            .expect("temporary JSON");
        file.write_all(
            br#"[{"id":9223372036854775808,"active":true,"payload":{"tag":"x"}},{"id":2.5,"payload":null,"extra":[1,2]}]"#,
        )
        .expect("write JSON");
        let (data, _) = read_file(file.path(), Some(TextEncoding::Utf8)).expect("read JSON");
        assert_eq!(data.columns.len(), 4);
        let id = data
            .columns
            .iter()
            .position(|column| column == "id")
            .unwrap();
        let active = data
            .columns
            .iter()
            .position(|column| column == "active")
            .unwrap();
        assert_eq!(
            data.rows[0][id],
            DbValue::Text("9223372036854775808".into())
        );
        assert_eq!(data.rows[0][active], DbValue::Bool(true));
        assert_eq!(data.rows[1][active], DbValue::Null);
    }

    #[test]
    fn infers_zero_padded_codes_as_text_and_rejects_ambiguous_headers() {
        let data = read_csv("code,qty\n00017,3\n01231,20").unwrap();
        let ddl = infer_table(&DatabaseKind::Sqlite, &data)
            .unwrap()
            .sql("items");
        assert!(ddl.contains(r#""code" TEXT"#) && ddl.contains(r#""qty" INTEGER"#));
        for invalid in ["id,ID\n1,2", "id,  \n1,2"] {
            assert!(infer_table(&DatabaseKind::Sqlite, &read_csv(invalid).unwrap()).is_err());
        }
    }

    #[test]
    fn infers_decimal_types_without_rounding_large_integers() {
        let data = ImportData {
            columns: vec!["amount".into()],
            rows: vec![vec![DbValue::Text("9223372036854775808".into())]],
        };
        assert!(
            infer_table(&DatabaseKind::Mysql, &data)
                .unwrap()
                .sql("items")
                .contains("DECIMAL(19,0)")
        );
        assert!(
            infer_table(&DatabaseKind::Postgres, &data)
                .unwrap()
                .sql("items")
                .contains("NUMERIC")
        );
        assert!(
            infer_table(&DatabaseKind::Sqlite, &data)
                .unwrap()
                .sql("items")
                .contains("TEXT")
        );
    }

    #[test]
    fn generated_columns_are_not_default_mapped_and_sqlserver_text_is_unicode() {
        let target = schema(vec![
            column("id", "int", true, "identity"),
            column("name", "nvarchar", false, ""),
            column("computed", "int", false, "computed"),
        ]);
        let source = ["id".into(), "name".into(), "computed".into()];
        assert_eq!(
            default_mapping(&DatabaseKind::SqlServer, &source, &target),
            [None, Some("name".into()), None]
        );
        let sql = build_insert_statements(
            &DatabaseKind::SqlServer,
            "dbo.items",
            &["name".into()],
            &[vec![DbValue::Text("O'Brien".into())]],
            &target,
            ConflictStrategy::Abort,
        )
        .unwrap();
        assert_eq!(
            sql,
            ["INSERT INTO [dbo].[items] ([name]) VALUES (N'O''Brien')"]
        );
    }

    #[test]
    fn import_failures_name_the_record_without_internal_context() {
        for (raw, index, readable) in [
            (
                "IMPORT_ROW_INDEX=2: UNIQUE constraint failed: t.id: Error code 2067: A \
                 constraint failed",
                Some(2),
                "第 3 行 · 唯一键冲突 · t.id",
            ),
            (
                "IMPORT_VALIDATION_FAILED: 第 2 行 · 字段 price: 无效数值",
                Some(1),
                "第 2 行 · 字段 price: 无效数值",
            ),
            (
                "IMPORT_PREFLIGHT_FAILED: transactional table required",
                None,
                "transactional table required",
            ),
            (
                "IMPORT_ROW_INDEX=0: Duplicate entry '1' for key 'PRIMARY'",
                Some(0),
                "第 1 行 · 唯一键冲突 · Duplicate entry '1' for key 'PRIMARY'",
            ),
            ("IMPORT_ROW_INDEX=8: invalid", None, "invalid"),
            (
                "23505: duplicate key value violates unique constraint \"orders_pkey\"",
                None,
                "唯一键冲突 · 23505: duplicate key value violates unique constraint \
                 \"orders_pkey\"",
            ),
        ] {
            assert_eq!(error_row_index(raw, 3), index);
            assert_eq!(import_error_detail(raw, index), readable);
        }
        assert_eq!(error_row_index("2: constraint", 3), None);
    }

    #[test]
    fn mappings_reject_duplicate_targets_and_error_log_uses_data_record_numbers() {
        let source = ImportData {
            columns: vec!["first".into(), "second".into()],
            rows: vec![vec![DbValue::Text("a".into()), DbValue::Text("b".into())]],
        };
        assert!(apply_mapping(&source, &[Some("value".into()), Some("value".into())]).is_err());
        assert_eq!(
            error_row_index("IMPORT_ROW_INDEX=0: invalid value", 1),
            Some(0)
        );
        assert_eq!(error_row_index("Error in row 2", 3), Some(1));
        assert_eq!(error_row_index("第 2 行 · 字段 price", 3), Some(1));
        let csv = String::from_utf8(error_log_csv(&source, "invalid", Some(0)).unwrap()).unwrap();
        assert!(csv.contains("row_number,first,second,error"));
        assert!(csv.contains("1,a,b,invalid"));
    }

    #[tokio::test]
    async fn sqlite_replace_import_updates_existing_and_inserts_new_rows_atomically() {
        use crate::db::{DatabaseDriver, PageQueryRequest, sqlite::SqliteDriver};
        let driver = SqliteDriver::open(":memory:").expect("open in-memory SQLite database");
        driver
            .execute_sql(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, value TEXT NOT NULL); INSERT INTO \
                 items VALUES (1, 'old')",
            )
            .await
            .expect("seed SQLite import target");
        let target_schema = schema(vec![
            column("id", "INTEGER", true, ""),
            column("value", "TEXT", false, ""),
        ]);
        let source = ImportData {
            columns: vec!["id".into(), "value".into()],
            rows: vec![
                vec![DbValue::Int(1), DbValue::Text("updated".into())],
                vec![DbValue::Int(2), DbValue::Text("inserted".into())],
            ],
        };
        let mapping = default_mapping(&DatabaseKind::Sqlite, &source.columns, &target_schema);
        let mapped = apply_mapping(&source, &mapping).expect("map source columns");
        let statements = build_insert_statements(
            &DatabaseKind::Sqlite,
            "items",
            &mapped.columns,
            &mapped.rows,
            &target_schema,
            ConflictStrategy::Replace,
        )
        .expect("generate replacement imports");
        driver
            .execute_transaction(&statements)
            .await
            .expect("commit imported rows as one transaction");

        let page = driver
            .query_page(PageQueryRequest {
                table: "items".into(),
                schema: None,
                limit: 10,
                offset: 0,
                order_by: vec![("id".into(), false)],
                where_clause: None,
            })
            .await
            .expect("read imported rows");
        assert_eq!(page.rows.len(), 2);
        assert_eq!(page.rows[0][1], DbValue::Text("updated".into()));
        assert_eq!(page.rows[1][1], DbValue::Text("inserted".into()));
    }
}
#[cfg(test)]
mod format_tests;

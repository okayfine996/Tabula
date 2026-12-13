use crate::{
    config::connection::DatabaseKind,
    db::{schema::TableSchema, value::DbValue},
};
use anyhow::{Context, Result};
use std::{fs, path::Path};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Gbk,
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

pub fn infer_create_table_sql(
    kind: &DatabaseKind,
    table: &str,
    data: &ImportData,
) -> Result<String> {
    if data.columns.is_empty() {
        anyhow::bail!("Imported file has no columns");
    }
    let quote = |identifier: &str| match kind {
        DatabaseKind::Mysql => format!("`{}`", identifier.replace('`', "``")),
        DatabaseKind::SqlServer => identifier
            .split('.')
            .map(|part| format!("[{}]", part.replace(']', "]]")))
            .collect::<Vec<_>>()
            .join("."),
        _ => format!("\"{}\"", identifier.replace('"', "\"\"")),
    };
    let fields = data
        .columns
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let sample = data.rows.iter().take(100).filter_map(|row| row.get(index));
            let mut seen = false;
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
                let Some(text) = inferable_text(value) else {
                    continue;
                };
                seen = true;
                let lower = text.to_ascii_lowercase();
                all_bool &= matches!(lower.as_str(), "true" | "false");
                let integer = is_integer_text(&text);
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
            let ty = if !seen {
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
        .join(", ");
    Ok(format!(
        "CREATE TABLE {} ({fields}){}",
        quote(table),
        if *kind == DatabaseKind::Mysql {
            " ENGINE=InnoDB"
        } else {
            ""
        }
    ))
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

pub fn read_file(path: &Path, encoding: TextEncoding) -> Result<ImportData> {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "csv" => read_csv(path, encoding),
        "json" => read_json(path, encoding),
        extension => anyhow::bail!("Unsupported import extension: .{extension}"),
    }
}

fn read_csv(path: &Path, encoding: TextEncoding) -> Result<ImportData> {
    let bytes = fs::read(path)?;
    let content = match encoding {
        TextEncoding::Utf8 => String::from_utf8(bytes)?,
        TextEncoding::Gbk => {
            let (content, _, had_errors) = encoding_rs::GBK.decode(&bytes);
            if had_errors {
                anyhow::bail!("CSV contains invalid GBK byte sequences");
            }
            content.into_owned()
        }
    };
    let content = content.strip_prefix('\u{feff}').unwrap_or(&content);
    let mut reader = csv::ReaderBuilder::new().from_reader(content.as_bytes());
    let columns = reader
        .headers()?
        .iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    if columns.is_empty() {
        anyhow::bail!("CSV must have a header row");
    }
    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record?;
        if record.len() != columns.len() {
            anyhow::bail!(
                "CSV row {} has {} values; expected {}",
                rows.len() + 2,
                record.len(),
                columns.len()
            );
        }
        rows.push(
            record
                .iter()
                .map(|value| DbValue::Text(value.to_string()))
                .collect(),
        );
    }
    if rows.is_empty() {
        anyhow::bail!("CSV contains a header but no data rows");
    }
    Ok(ImportData { columns, rows })
}

fn read_json(path: &Path, encoding: TextEncoding) -> Result<ImportData> {
    let bytes = fs::read(path)?;
    let content = match encoding {
        TextEncoding::Utf8 => String::from_utf8(bytes)?,
        TextEncoding::Gbk => {
            let (content, _, had_errors) = encoding_rs::GBK.decode(&bytes);
            if had_errors {
                anyhow::bail!("JSON contains invalid GBK byte sequences");
            }
            content.into_owned()
        }
    };
    let content = content.strip_prefix('\u{feff}').unwrap_or(&content);
    let value: serde_json::Value = serde_json::from_str(content)?;
    let records = value
        .as_array()
        .context("JSON import must be an array of objects")?;
    let mut columns = Vec::new();
    for record in records {
        let object = record
            .as_object()
            .context("Each imported JSON record must be an object")?;
        for column in object.keys() {
            if !columns.contains(column) {
                columns.push(column.clone());
            }
        }
    }
    if columns.is_empty() {
        anyhow::bail!("JSON array contains no object fields");
    }
    let rows = records
        .iter()
        .map(|record| {
            let object = record.as_object().expect("record shape checked above");
            columns
                .iter()
                .map(|column| object.get(column).map_or(DbValue::Null, json_to_db_value))
                .collect()
        })
        .collect();
    Ok(ImportData { columns, rows })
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

pub fn error_row_index(detail: &str, row_count: usize) -> Option<usize> {
    let index = detail
        .split("IMPORT_ROW_INDEX=")
        .find_map(|context| context.split(':').next()?.trim().parse::<usize>().ok());
    if let Some(index) = index.filter(|index| *index < row_count) {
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
    }
    let quote = |identifier: &str| match kind {
        DatabaseKind::Mysql => format!("`{}`", identifier.replace('`', "``")),
        DatabaseKind::SqlServer => identifier
            .split('.')
            .map(|part| format!("[{}]", part.replace(']', "]]")))
            .collect::<Vec<_>>()
            .join("."),
        _ => format!("\"{}\"", identifier.replace('"', "\"\"")),
    };
    let target = quote(table);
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
        let converted_row = columns
            .iter()
            .zip(row)
            .map(|(column, value)| {
                let target_column = schema
                    .columns
                    .iter()
                    .find(|target| target.name == *column)
                    .expect("mapped columns were validated above");
                let value =
                    coerce_boolean_import_value(kind, target_column, value, row_number + 1)?;
                coerce_binary_import_value(kind, target_column, &value, row_number + 1)
            })
            .collect::<Result<Vec<_>>>()?;
        for (column, value) in columns.iter().zip(&converted_row) {
            let target_column = schema
                .columns
                .iter()
                .find(|target| target.name == *column)
                .expect("mapped columns were validated above");
            if matches!(value, DbValue::Float(value) if !value.is_finite()) {
                anyhow::bail!(
                    "Row {}, column {} contains a non-finite number",
                    row_number + 1,
                    column
                );
            }
            validate_numeric_import_value(kind, target_column, value, row_number + 1)?;
            validate_temporal_import_value(kind, target_column, value, row_number + 1)?;
            validate_json_import_value(kind, target_column, value, row_number + 1)?;
        }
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
                "MERGE {target} WITH (HOLDLOCK) AS target USING (VALUES ({values})) AS source ({column_sql}) ON {predicate}{matched} WHEN NOT MATCHED THEN INSERT ({column_sql}) VALUES ({source_values});"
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

pub fn build_update_row_statement(
    kind: &DatabaseKind,
    table: &str,
    columns: &[String],
    original: &[DbValue],
    updated: &[DbValue],
    schema: &TableSchema,
) -> Result<String> {
    if columns.len() != original.len() || columns.len() != updated.len() {
        anyhow::bail!("Row values do not match the table columns");
    }
    let primary_keys = schema
        .columns
        .iter()
        .filter(|column| column.primary_key)
        .collect::<Vec<_>>();
    if primary_keys.is_empty() {
        anyhow::bail!("Inline editing requires a primary key on the table");
    }
    let quote = |identifier: &str| quote_identifier(kind, identifier);
    let assignments = columns
        .iter()
        .zip(original.iter().zip(updated))
        .filter(|(_, (old, new))| old != new)
        .map(|(column, (_, value))| format!("{} = {}", quote(column), sql_literal(value, kind)))
        .collect::<Vec<_>>();
    if assignments.is_empty() {
        anyhow::bail!("The row has no staged changes");
    }
    let predicates = primary_keys
        .iter()
        .map(|key| {
            let index = columns
                .iter()
                .position(|column| column == &key.name)
                .ok_or_else(|| {
                    anyhow::anyhow!("Primary key column {} is missing from the grid", key.name)
                })?;
            Ok(if matches!(&original[index], DbValue::Null) {
                format!("{} IS NULL", quote(&key.name))
            } else {
                format!(
                    "{} = {}",
                    quote(&key.name),
                    sql_literal(&original[index], kind)
                )
            })
        })
        .collect::<Result<Vec<_>>>()?
        .join(" AND ");
    Ok(format!(
        "UPDATE {} SET {} WHERE {predicates}",
        quote(table),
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
    if columns.len() != original.len() {
        anyhow::bail!("Row values do not match the table columns");
    }
    let primary_keys = schema
        .columns
        .iter()
        .filter(|column| column.primary_key)
        .collect::<Vec<_>>();
    if primary_keys.is_empty() {
        anyhow::bail!("Deleting rows requires a primary key on the table");
    }
    let quote = |identifier: &str| quote_identifier(kind, identifier);
    let predicates = primary_keys
        .iter()
        .map(|key| {
            let index = columns
                .iter()
                .position(|column| column == &key.name)
                .ok_or_else(|| {
                    anyhow::anyhow!("Primary key column {} is missing from the grid", key.name)
                })?;
            Ok(if matches!(&original[index], DbValue::Null) {
                format!("{} IS NULL", quote(&key.name))
            } else {
                format!(
                    "{} = {}",
                    quote(&key.name),
                    sql_literal(&original[index], kind)
                )
            })
        })
        .collect::<Result<Vec<_>>>()?
        .join(" AND ");
    Ok(format!("DELETE FROM {} WHERE {predicates}", quote(table)))
}

fn quote_identifier(kind: &DatabaseKind, identifier: &str) -> String {
    match kind {
        DatabaseKind::Mysql => format!("`{}`", identifier.replace('`', "``")),
        DatabaseKind::SqlServer => identifier
            .split('.')
            .map(|part| format!("[{}]", part.replace(']', "]]")))
            .collect::<Vec<_>>()
            .join("."),
        _ => format!("\"{}\"", identifier.replace('"', "\"\"")),
    }
}

fn validate_numeric_import_value(
    kind: &DatabaseKind,
    column: &crate::db::schema::TableColumn,
    value: &DbValue,
    row_number: usize,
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
        anyhow::bail!(
            "Row {row_number}, column {} does not accept negative values for an unsigned type",
            column.name
        );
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
            anyhow::bail!(
                "Row {row_number}, column {} requires an integer in the range {}..={}",
                column.name,
                range.0,
                range.1
            );
        }
        return Ok(());
    }
    if matches!(base, "decimal" | "numeric") {
        let Some(text) = numeric_import_text(value) else {
            return Ok(());
        };
        let Some((integer_digits, _fraction_digits, effective_scale)) = decimal_shape(&text) else {
            anyhow::bail!(
                "Row {row_number}, column {} requires a plain decimal value",
                column.name
            );
        };
        if let Some((precision, scale)) = decimal_type_params(&data_type) {
            let integer_capacity = precision.saturating_sub(scale);
            if effective_scale > scale || integer_digits > integer_capacity {
                anyhow::bail!(
                    "Row {row_number}, column {} exceeds DECIMAL({precision},{scale}) precision",
                    column.name
                );
            }
        }
        if *kind == DatabaseKind::Sqlite && matches!(base, "numeric" | "decimal") {
            let significant_digits = integer_digits + effective_scale;
            if significant_digits > 15 {
                anyhow::bail!(
                    "Row {row_number}, column {} exceeds SQLite NUMERIC's exact decimal precision; use a TEXT column",
                    column.name
                );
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
                "Row {row_number}, column {} exceeds its {precision}-digit fractional-second precision",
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
                    .chunks_exact(2)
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
                                "Row {row_number}, column {} JSON byte arrays must contain only integers from 0 to 255",
                                column.name
                            )
                        })
                })
                .collect::<Result<Vec<_>>>()?
        }
        _ => anyhow::bail!(
            "Row {row_number}, column {} requires hex: or base64: encoded data, or a JSON byte array",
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
    let target = quote_identifier(kind, table);
    match kind {
        DatabaseKind::Mysql => format!("INSERT INTO {target} () VALUES ()"),
        _ => format!("INSERT INTO {target} DEFAULT VALUES"),
    }
}

fn sql_literal(value: &DbValue, kind: &DatabaseKind) -> String {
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
            let hex = bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            match kind {
                DatabaseKind::Postgres => format!("decode('{hex}', 'hex')"),
                DatabaseKind::SqlServer => format!("0x{hex}"),
                _ => format!("X'{hex}'"),
            }
        }
        DbValue::Text(value) | DbValue::Json(value) | DbValue::DateTime(value) => {
            if *kind == DatabaseKind::Mysql {
                let hex = value
                    .as_bytes()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>();
                format!("CONVERT(X'{hex}' USING utf8mb4)")
            } else if *kind == DatabaseKind::SqlServer {
                format!("N'{}'", value.replace('\'', "''"))
            } else {
                format!("'{}'", value.replace('\'', "''"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::{TableColumn, TableSchema};
    use std::io::Write;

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
    fn reads_csv_with_bom_quoted_fields_and_gbk_encoding() {
        let mut file = tempfile::Builder::new()
            .suffix(".csv")
            .tempfile()
            .expect("temporary CSV");
        file.write_all(b"\xef\xbb\xbfname,note\r\n\"Ada, Lovelace\",\"line 1\nline 2\"\r\n")
            .expect("write UTF-8 CSV");
        let data = read_file(file.path(), TextEncoding::Utf8).expect("read UTF-8 CSV");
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
        let data = read_file(gbk.path(), TextEncoding::Gbk).expect("read GBK CSV");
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
        let data = read_file(file.path(), TextEncoding::Utf8).expect("read JSON");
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
    fn infers_decimal_types_without_rounding_large_integers() {
        let data = ImportData {
            columns: vec!["amount".into()],
            rows: vec![vec![DbValue::Text("9223372036854775808".into())]],
        };
        assert!(
            infer_create_table_sql(&DatabaseKind::Mysql, "items", &data)
                .unwrap()
                .contains("DECIMAL(19,0)")
        );
        assert!(
            infer_create_table_sql(&DatabaseKind::Postgres, "items", &data)
                .unwrap()
                .contains("NUMERIC")
        );
        assert!(
            infer_create_table_sql(&DatabaseKind::Sqlite, "items", &data)
                .unwrap()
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
                "CREATE TABLE items (id INTEGER PRIMARY KEY, value TEXT NOT NULL); INSERT INTO items VALUES (1, 'old')",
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

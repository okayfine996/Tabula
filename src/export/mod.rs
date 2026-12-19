use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::Result;
use rust_xlsxwriter::{Format, Workbook};

use crate::{
    config::connection::DatabaseKind,
    db::{
        DatabaseDriver, PageQueryRequest, QueryResultSet,
        schema::{ForeignKeySchema, TableSchema},
        value::DbValue,
    },
};

/// Place the temporary file next to its destination so publication is
/// atomic, including when the user selects a different volume.
fn export_scratch(path: &std::path::Path) -> Result<tempfile::NamedTempFile> {
    let folder = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing export folder"))?;
    Ok(tempfile::Builder::new()
        .prefix(".tabula-")
        .suffix(".partial")
        .tempfile_in(folder)?)
}

fn export_checkpoint(
    cancel: Option<&tokio_util::sync::CancellationToken>,
    progress: Option<&AtomicU64>,
) -> Result<()> {
    if cancel.is_some_and(tokio_util::sync::CancellationToken::is_cancelled) {
        anyhow::bail!("Export cancelled");
    }
    if let Some(progress) = progress {
        progress.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

pub async fn query_page_cancellable(
    driver: &dyn DatabaseDriver,
    request: PageQueryRequest,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<QueryResultSet> {
    let result = tokio::select! {
        result = driver.query_page(request) => result,
        _ = cancel.cancelled() => {
            driver
                .cancel_running_query()
                .await
                .map_err(|error| anyhow::anyhow!("Export cancelled; database cancellation failed: {error}"))?;
            anyhow::bail!("Export cancelled");
        }
    };
    if cancel.is_cancelled() {
        anyhow::bail!("Export cancelled");
    }
    result
}
pub fn to_csv(result: &QueryResultSet) -> Result<Vec<u8>> {
    let mut w = csv::Writer::from_writer(vec![]);
    w.write_record(result.columns.iter().map(|c| c.name.as_str()))?;
    for row in result.rows.iter() {
        w.write_record(row.iter().map(DbValue::display))?
    }
    Ok(w.into_inner()?)
}
pub fn to_json(result: &QueryResultSet) -> Result<String> {
    let mut used_columns = BTreeSet::new();
    let json_columns = result
        .columns
        .iter()
        .map(|column| {
            let base = column.name.clone();
            let mut name = base.clone();
            let mut suffix = 2usize;
            while !used_columns.insert(name.clone()) {
                name = format!("{base}_{suffix}");
                suffix += 1;
            }
            name
        })
        .collect::<Vec<_>>();
    let rows: Vec<serde_json::Value> = result
        .rows
        .iter()
        .map(|row| -> Result<serde_json::Value> {
            let mut o = serde_json::Map::new();
            for (index, value) in row.iter().enumerate() {
                let Some(column) = json_columns.get(index) else {
                    break;
                };
                let json_value = match value {
                    DbValue::Null => serde_json::Value::Null,
                    DbValue::Bool(value) => (*value).into(),
                    DbValue::Int(value) => (*value).into(),
                    DbValue::Float(value) => serde_json::Number::from_f64(*value)
                        .map(serde_json::Value::Number)
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "JSON export cannot represent a non-finite value in column \
                                 {column}"
                            )
                        })?,
                    DbValue::Json(raw) => serde_json::from_str(raw)
                        .unwrap_or_else(|_| serde_json::Value::String(raw.clone())),
                    _ => value.display().into(),
                };
                o.insert(column.clone(), json_value);
            }
            Ok(o.into())
        })
        .collect::<Result<_>>()?;
    Ok(serde_json::to_string_pretty(&rows)?)
}
pub fn to_sql_insert(result: &QueryResultSet, kind: &DatabaseKind) -> Result<String> {
    to_sql_insert_into(result, kind, "exported_data")
}
pub fn to_sql_insert_into(
    result: &QueryResultSet,
    kind: &DatabaseKind,
    table: &str,
) -> Result<String> {
    to_sql_insert_into_schema(result, kind, None, table)
}

fn to_sql_insert_into_schema(
    result: &QueryResultSet,
    kind: &DatabaseKind,
    schema: Option<&str>,
    table: &str,
) -> Result<String> {
    to_sql_insert_into_schema_with_identity_override(result, kind, schema, table, false)
}

fn to_sql_insert_into_schema_with_identity_override(
    result: &QueryResultSet,
    kind: &DatabaseKind,
    schema: Option<&str>,
    table: &str,
    override_identity: bool,
) -> Result<String> {
    if matches!(kind, DatabaseKind::MongoDb | DatabaseKind::Redis) {
        anyhow::bail!("MongoDB and Redis results cannot be exported as SQL INSERT statements");
    }
    if result.columns.is_empty() {
        anyhow::bail!("SQL INSERT export requires a result set with columns");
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
    let columns = result
        .columns
        .iter()
        .map(|column| quote(&column.name))
        .collect::<Vec<_>>()
        .join(", ");
    let table_identifier = schema.map_or_else(
        || quote(table),
        |schema| format!("{}.{}", quote(schema), quote(table)),
    );
    let mut sql = String::new();
    for row in result.rows.iter() {
        let values = row
            .iter()
            .map(|value| -> Result<String> {
                Ok(match value {
                    DbValue::Null => "NULL".to_string(),
                    DbValue::Bool(value) => match kind {
                        DatabaseKind::Mysql | DatabaseKind::SqlServer => {
                            if *value { "1" } else { "0" }.to_string()
                        }
                        _ => value.to_string(),
                    },
                    DbValue::Int(value) => value.to_string(),
                    DbValue::Float(value) if value.is_finite() => value.to_string(),
                    DbValue::Float(_) => anyhow::bail!(
                        "SQL INSERT export cannot represent a non-finite floating-point value for \
                         {kind:?}"
                    ),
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
                        } else {
                            format!("'{}'", value.replace('\'', "''"))
                        }
                    }
                })
            })
            .collect::<Result<Vec<_>>>()?
            .join(", ");
        sql.push_str(&format!(
            "INSERT INTO {} ({columns}){} VALUES ({values});\n",
            table_identifier,
            if *kind == DatabaseKind::Postgres && override_identity {
                " OVERRIDING SYSTEM VALUE"
            } else {
                ""
            }
        ));
    }
    Ok(sql)
}

pub fn to_sql_insert_for_schema(
    result: &QueryResultSet,
    kind: &DatabaseKind,
    namespace: Option<&str>,
    table: &str,
    schema: &TableSchema,
) -> Result<String> {
    let insert_columns = result
        .columns
        .iter()
        .enumerate()
        .filter_map(|(index, column)| {
            let generated = schema
                .columns
                .iter()
                .find(|metadata| metadata.name == column.name)
                .is_some_and(|metadata| generated_for_insert(kind, metadata));
            (!generated).then_some(index)
        })
        .collect::<Vec<_>>();
    let has_rows = !result.rows.is_empty();
    if !has_rows {
        return Ok(String::new());
    }
    let identity_column_selected = schema.columns.iter().any(|metadata| {
        metadata.extra.to_ascii_uppercase().starts_with("IDENTITY(")
            && result
                .columns
                .iter()
                .any(|column| column.name == metadata.name)
    });
    let sqlserver_identity_insert = *kind == DatabaseKind::SqlServer && identity_column_selected;
    let postgres_override_identity = *kind == DatabaseKind::Postgres
        && schema.columns.iter().any(|metadata| {
            metadata
                .extra
                .to_ascii_uppercase()
                .contains("GENERATED ALWAYS AS IDENTITY")
                && result
                    .columns
                    .iter()
                    .any(|column| column.name == metadata.name)
        });
    let mut output = String::new();
    if sqlserver_identity_insert {
        let identifier = table
            .split('.')
            .map(|part| format!("[{}]", part.replace(']', "]]")))
            .collect::<Vec<_>>()
            .join(".");
        output.push_str(&format!("SET IDENTITY_INSERT {identifier} ON;\n"));
    }
    if insert_columns.is_empty() {
        for _ in result.rows.iter() {
            output.push_str(&default_insert_statement(kind, namespace, table)?);
        }
    } else {
        let filtered = QueryResultSet {
            columns: insert_columns
                .iter()
                .filter_map(|index| result.columns.get(*index).cloned())
                .collect(),
            rows: Arc::new(
                result
                    .rows
                    .iter()
                    .map(|row| {
                        insert_columns
                            .iter()
                            .filter_map(|index| row.get(*index).cloned())
                            .collect()
                    })
                    .collect(),
            ),
            affected_rows: 0,
        };
        output.push_str(&to_sql_insert_into_schema_with_identity_override(
            &filtered,
            kind,
            namespace,
            table,
            postgres_override_identity,
        )?);
    }
    if sqlserver_identity_insert {
        let identifier = table
            .split('.')
            .map(|part| format!("[{}]", part.replace(']', "]]")))
            .collect::<Vec<_>>()
            .join(".");
        output.push_str(&format!("SET IDENTITY_INSERT {identifier} OFF;\n"));
    }
    Ok(output)
}

mod binary;
mod formats;
pub use formats::StreamFormat;

pub struct ExportStream {
    binary: Option<binary::Binary>,
    #[expect(
        clippy::disallowed_types,
        reason = "The streaming encoders require a synchronous Write handle from \
                  NamedTempFile::into_parts"
    )]
    file: Option<fs::File>,
    path: PathBuf,
    temporary_path: tempfile::TempPath,
    format: StreamFormat,
    kind: DatabaseKind,
    table: String,
    columns: Option<Vec<String>>,
    wrote_rows: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqlDumpMode {
    StructureOnly,
    DataOnly,
    StructureAndData,
}

/// Prefer deterministic page ordering when a table has a primary key.
pub fn table_export_order(schema: &TableSchema) -> Vec<(String, bool)> {
    schema
        .columns
        .iter()
        .filter(|column| column.primary_key)
        .map(|column| (column.name.clone(), false))
        .collect()
}

#[derive(Clone)]
struct DumpTable {
    namespace: String,
    name: String,
}

fn database_table_order(
    tables: &[DumpTable],
    table_foreign_keys: &[Vec<ForeignKeySchema>],
    kind: &DatabaseKind,
) -> Vec<usize> {
    let mut children = vec![Vec::new(); tables.len()];
    let mut indegree = vec![0_usize; tables.len()];
    for (child, foreign_keys) in table_foreign_keys.iter().enumerate() {
        for foreign_key in foreign_keys {
            let Some(parent) = foreign_key_target_index(tables, foreign_key, kind) else {
                continue;
            };
            if parent != child && !children[parent].contains(&child) {
                children[parent].push(child);
                indegree[child] += 1;
            }
        }
    }

    let mut ready = (0..tables.len())
        .filter(|index| indegree[*index] == 0)
        .collect::<std::collections::BTreeSet<_>>();
    let mut order = Vec::with_capacity(tables.len());
    while let Some(parent) = ready.pop_first() {
        order.push(parent);
        for child in &children[parent] {
            indegree[*child] -= 1;
            if indegree[*child] == 0 {
                ready.insert(*child);
            }
        }
    }
    // Cyclic foreign keys cannot be topologically ordered; retain source order for that remainder.
    let mut included = vec![false; tables.len()];
    for index in &order {
        included[*index] = true;
    }
    order.extend((0..tables.len()).filter(|index| !included[*index]));
    order
}

fn foreign_key_target_index(
    tables: &[DumpTable],
    foreign_key: &ForeignKeySchema,
    kind: &DatabaseKind,
) -> Option<usize> {
    tables.iter().position(|table| match kind {
        DatabaseKind::Postgres => foreign_key
            .referenced_schema
            .as_deref()
            .is_none_or(|schema| {
                table.namespace == schema && table.name == foreign_key.referenced_table
            }),
        DatabaseKind::Mysql => foreign_key
            .referenced_schema
            .as_deref()
            .is_none_or(|schema| {
                table.namespace == schema && table.name == foreign_key.referenced_table
            }),
        DatabaseKind::SqlServer => table.name == foreign_key.referenced_table,
        _ => table.name == foreign_key.referenced_table,
    })
}

fn generated_for_insert(kind: &DatabaseKind, column: &crate::db::schema::TableColumn) -> bool {
    let extra = column.extra.to_ascii_uppercase();
    match kind {
        DatabaseKind::Sqlite => {
            extra == "HIDDEN"
                || extra.starts_with("GENERATED VIRTUAL")
                || extra.starts_with("GENERATED STORED")
        }
        DatabaseKind::Postgres => {
            !extra.contains("AS IDENTITY") && extra.starts_with("GENERATED ALWAYS")
        }
        DatabaseKind::Mysql => extra.contains("GENERATED") && !extra.contains("DEFAULT_GENERATED"),
        DatabaseKind::SqlServer => {
            extra.starts_with("COMPUTED AS")
                || matches!(
                    column.data_type.to_ascii_lowercase().as_str(),
                    "timestamp" | "rowversion"
                )
        }
        DatabaseKind::Clickhouse => extra.contains("MATERIALIZED") || extra == "ALIAS",
        DatabaseKind::Odbc | DatabaseKind::Redis | DatabaseKind::MongoDb => false,
    }
}

fn default_insert_statement(
    kind: &DatabaseKind,
    schema: Option<&str>,
    table: &str,
) -> Result<String> {
    let quote = |identifier: &str| match kind {
        DatabaseKind::Mysql => format!("`{}`", identifier.replace('`', "``")),
        DatabaseKind::SqlServer => format!("[{}]", identifier.replace(']', "]]")),
        _ => format!("\"{}\"", identifier.replace('"', "\"\"")),
    };
    let table_identifier = if *kind == DatabaseKind::SqlServer {
        table.split('.').map(quote).collect::<Vec<_>>().join(".")
    } else if let Some(schema) = schema {
        format!("{}.{}", quote(schema), quote(table))
    } else {
        quote(table)
    };
    match kind {
        DatabaseKind::Mysql => Ok(format!("INSERT INTO {table_identifier} () VALUES ();\n")),
        DatabaseKind::Sqlite | DatabaseKind::Postgres | DatabaseKind::SqlServer => {
            Ok(format!("INSERT INTO {table_identifier} DEFAULT VALUES;\n"))
        }
        _ => anyhow::bail!(
            "SQL dump cannot insert rows into a table with only generated columns for this data \
             source"
        ),
    }
}

pub struct SqlDumpStream {
    #[expect(
        clippy::disallowed_types,
        reason = "The streaming encoders require a synchronous Write handle from \
                  NamedTempFile::into_parts"
    )]
    file: Option<fs::File>,
    path: PathBuf,
    temporary_path: tempfile::TempPath,
    kind: DatabaseKind,
    table: String,
    schema: Option<String>,
}

pub struct ExcelStream {
    workbook: Workbook,
    path: PathBuf,
    temporary_path: tempfile::TempPath,
    sheet_name: String,
    next_row: u32,
    columns: Option<Vec<String>>,
}

impl ExcelStream {
    pub fn create(sheet_name: &str, path: PathBuf) -> Result<Self> {
        let temporary_path = export_scratch(&path)?.into_temp_path();
        let mut workbook = Workbook::new();
        let worksheet = workbook.add_worksheet_with_constant_memory()?;
        let mut safe_name = sheet_name
            .chars()
            .filter(|character| !matches!(character, '[' | ']' | ':' | '*' | '?' | '/' | '\\'))
            .take(31)
            .collect::<String>();
        if safe_name.trim().is_empty() {
            safe_name = "Data".into();
        }
        worksheet.set_name(safe_name.clone())?;
        Ok(Self {
            workbook,
            path,
            temporary_path,
            sheet_name: safe_name,
            next_row: 0,
            columns: None,
        })
    }

    pub fn write_page_cancellable(
        &mut self,
        result: &QueryResultSet,
        cancel: Option<&tokio_util::sync::CancellationToken>,
        progress: Option<&AtomicU64>,
    ) -> Result<()> {
        export_checkpoint(cancel, None)?;
        if result.columns.len() > 16_384 {
            anyhow::bail!("Excel worksheet limit of 16,384 columns exceeded");
        }
        let columns = result
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        if self
            .columns
            .as_ref()
            .is_some_and(|previous| previous != &columns)
        {
            anyhow::bail!("Column metadata changed while exporting to Excel");
        }
        if self.columns.is_none() {
            self.columns = Some(columns);
            let worksheet = self.workbook.worksheet_from_name(&self.sheet_name)?;
            for (column, name) in result.columns.iter().enumerate() {
                worksheet.write_string(0, column as u16, &name.name)?;
            }
            self.next_row = 1;
        }
        let worksheet = self.workbook.worksheet_from_name(&self.sheet_name)?;
        for row in result.rows.iter() {
            export_checkpoint(cancel, None)?;
            if self.next_row >= 1_048_576 {
                anyhow::bail!("Excel worksheet limit of 1,048,576 rows exceeded");
            }
            for (column, value) in row.iter().enumerate() {
                write_excel_value(worksheet, self.next_row, column as u16, value)?;
            }
            self.next_row += 1;
            export_checkpoint(cancel, progress)?;
        }
        export_checkpoint(cancel, None)?;
        Ok(())
    }

    pub fn finish(mut self) -> Result<PathBuf> {
        if self.columns.is_none() {
            anyhow::bail!("The query returned no columns");
        }
        self.workbook.save(&self.temporary_path)?;
        self.temporary_path.persist(&self.path)?;
        Ok(self.path)
    }
}

fn write_excel_value(
    worksheet: &mut rust_xlsxwriter::Worksheet,
    row: u32,
    column: u16,
    value: &DbValue,
) -> Result<()> {
    match value {
        DbValue::Null => {
            worksheet.write_blank(row, column, &Format::new())?;
        }
        DbValue::Bool(value) => {
            worksheet.write_boolean(row, column, *value)?;
        }
        DbValue::Int(value) if value.unsigned_abs() <= 999_999_999_999_999 => {
            worksheet.write_number(row, column, *value as f64)?;
        }
        DbValue::Float(value) if value.is_finite() => {
            worksheet.write_number(row, column, *value)?;
        }
        DbValue::Bytes(bytes) => {
            let hex = crate::db::value::hex_bytes(bytes);
            worksheet.write_string(row, column, hex)?;
        }
        value => {
            worksheet.write_string(row, column, value.display())?;
        }
    }
    Ok(())
}

fn write_sql_statement(file: &mut impl Write, statement: &str) -> Result<()> {
    let statement = statement.trim_end();
    anyhow::ensure!(
        !statement.is_empty(),
        "Cannot export an empty SQL definition"
    );
    file.write_all(statement.as_bytes())?;
    if !statement.ends_with(';') {
        file.write_all(b";")?;
    }
    file.write_all(b"\n\n")?;
    Ok(())
}

impl SqlDumpStream {
    pub fn create(
        kind: DatabaseKind,
        table: &str,
        mode: SqlDumpMode,
        table_schema: Option<&str>,
        schema: Option<&crate::db::schema::TableSchema>,
        path: PathBuf,
    ) -> Result<Self> {
        let (mut file, temporary_path) = export_scratch(&path)?.into_parts();
        if let Some(schema) = schema.filter(|_| {
            matches!(
                mode,
                SqlDumpMode::StructureOnly | SqlDumpMode::StructureAndData
            )
        }) {
            write_sql_statement(&mut file, &schema.ddl)?;
        }
        Ok(Self {
            file: Some(file),
            path,
            temporary_path,
            kind,
            table: table.to_string(),
            schema: table_schema.map(str::to_owned),
        })
    }

    pub fn write_page_with_schema_cancellable(
        &mut self,
        result: &QueryResultSet,
        table_schema: &TableSchema,
        cancel: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<()> {
        let table = self.table.clone();
        let schema = self.schema.clone();
        self.write_table_page_with_schema_cancellable(
            &table,
            schema.as_deref(),
            result,
            table_schema,
            cancel,
        )
    }

    pub fn write_statement(&mut self, statement: &str) -> Result<()> {
        write_sql_statement(self.file_mut()?, statement)
    }

    pub fn set_identity_insert(&mut self, table: &str, enabled: bool) -> Result<()> {
        if self.kind != DatabaseKind::SqlServer {
            return Ok(());
        }
        let identifier = table
            .split('.')
            .map(|part| format!("[{}]", part.replace(']', "]]")))
            .collect::<Vec<_>>()
            .join(".");
        self.write_statement(&format!(
            "SET IDENTITY_INSERT {identifier} {};",
            if enabled { "ON" } else { "OFF" }
        ))
    }

    pub fn write_table_page_with_schema_cancellable(
        &mut self,
        table: &str,
        schema: Option<&str>,
        result: &QueryResultSet,
        table_schema: &TableSchema,
        cancel: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<()> {
        let insert_columns = result
            .columns
            .iter()
            .enumerate()
            .filter_map(|(index, column)| {
                let generated = table_schema
                    .columns
                    .iter()
                    .find(|metadata| metadata.name == column.name)
                    .is_some_and(|metadata| generated_for_insert(&self.kind, metadata));
                (!generated).then_some(index)
            })
            .collect::<Vec<_>>();
        let override_identity = self.kind == DatabaseKind::Postgres
            && table_schema.columns.iter().any(|column| {
                column
                    .extra
                    .to_ascii_uppercase()
                    .contains("GENERATED ALWAYS AS IDENTITY")
            });
        for row in result.rows.iter() {
            export_checkpoint(cancel, None)?;
            if insert_columns.is_empty() {
                self.write_statement(&default_insert_statement(&self.kind, schema, table)?)?;
                continue;
            }
            let row_result = QueryResultSet {
                columns: insert_columns
                    .iter()
                    .filter_map(|index| result.columns.get(*index).cloned())
                    .collect(),
                rows: Arc::new(vec![
                    insert_columns
                        .iter()
                        .filter_map(|index| row.get(*index).cloned())
                        .collect(),
                ]),
                affected_rows: 0,
            };
            let sql = to_sql_insert_into_schema_with_identity_override(
                &row_result,
                &self.kind,
                schema,
                table,
                override_identity,
            )?;
            self.file_mut()?.write_all(sql.as_bytes())?;
            export_checkpoint(cancel, None)?;
        }
        export_checkpoint(cancel, None)
    }

    pub fn finish(mut self) -> Result<PathBuf> {
        self.file_mut()?.flush()?;
        drop(self.file.take());
        self.temporary_path.persist(&self.path)?;
        Ok(self.path)
    }

    #[expect(
        clippy::disallowed_types,
        reason = "The codecs share the synchronous output handle until the final flush"
    )]
    fn file_mut(&mut self) -> Result<&mut fs::File> {
        self.file
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("SQL dump is already finalized"))
    }
}

pub async fn dump_database_sql(
    driver: &dyn DatabaseDriver,
    kind: DatabaseKind,
    database: &str,
    mode: SqlDumpMode,
    destination: PathBuf,
    cancel: tokio_util::sync::CancellationToken,
    progress: Arc<AtomicU64>,
) -> Result<(PathBuf, usize, u64)> {
    let postgres = kind == DatabaseKind::Postgres;
    let namespaces = if postgres {
        driver.list_schemas().await?
    } else {
        vec![database.to_owned()]
    };
    let include_structure = matches!(
        mode,
        SqlDumpMode::StructureOnly | SqlDumpMode::StructureAndData
    );
    let mut tables = Vec::new();
    let mut views = Vec::new();
    for namespace in &namespaces {
        if cancel.is_cancelled() {
            anyhow::bail!("Database export cancelled");
        }
        tables.extend(
            driver
                .list_tables(namespace)
                .await?
                .into_iter()
                .map(|name| DumpTable {
                    namespace: namespace.clone(),
                    name,
                }),
        );
        if include_structure {
            views.extend(
                driver
                    .list_views(namespace)
                    .await?
                    .into_iter()
                    .map(|name| (namespace.clone(), name)),
            );
        }
    }
    let mut stream = SqlDumpStream::create(kind.clone(), "", mode, None, None, destination)?;
    let mut table_orders = Vec::with_capacity(tables.len());
    let mut table_foreign_keys = Vec::with_capacity(tables.len());
    let mut after_data = Vec::new();
    let mut table_has_identity = Vec::with_capacity(tables.len());
    let mut table_schemas = Vec::with_capacity(tables.len());
    for table in &tables {
        if cancel.is_cancelled() {
            anyhow::bail!("Database export cancelled");
        }
        let schema = if include_structure {
            let (schema, finish) = driver
                .describe_for_dump(
                    &table.namespace,
                    &table.name,
                    matches!(mode, SqlDumpMode::StructureAndData),
                )
                .await?;
            after_data.extend(finish);
            schema
        } else {
            driver.describe_table(&table.namespace, &table.name).await?
        };
        table_orders.push(table_export_order(&schema));
        table_foreign_keys.push(schema.foreign_keys.clone());
        table_has_identity.push(
            kind == DatabaseKind::SqlServer
                && schema
                    .columns
                    .iter()
                    .any(|column| column.extra.starts_with("IDENTITY(")),
        );
        table_schemas.push(schema);
    }
    let dependency_order = database_table_order(&tables, &table_foreign_keys, &kind);
    if include_structure {
        if postgres {
            for namespace in namespaces {
                stream.write_statement(&format!(
                    "CREATE SCHEMA IF NOT EXISTS \"{}\";",
                    namespace.replace('"', "\"\"")
                ))?;
            }
        }
        for index in &dependency_order {
            if cancel.is_cancelled() {
                anyhow::bail!("Database export cancelled");
            }
            stream.write_statement(&table_schemas[*index].ddl)?;
        }
    }
    for (namespace, view) in &views {
        if cancel.is_cancelled() {
            anyhow::bail!("Database export cancelled");
        }
        stream.write_statement(&driver.describe_view(namespace, view).await?)?;
    }

    let mut exported_rows = 0_u64;
    for index in dependency_order {
        let table = &tables[index];
        let order_by = &table_orders[index];
        if cancel.is_cancelled() {
            anyhow::bail!("Database export cancelled");
        }
        if matches!(mode, SqlDumpMode::StructureOnly) {
            continue;
        }
        if table_has_identity[index] {
            stream.set_identity_insert(&table.name, true)?;
        }
        let mut offset = 0_u64;
        let page_size = 1000_u32;
        loop {
            if cancel.is_cancelled() {
                anyhow::bail!("Database export cancelled");
            }
            let page = query_page_cancellable(
                driver,
                PageQueryRequest {
                    table: table.name.clone(),
                    schema: (postgres).then(|| table.namespace.clone()),
                    limit: page_size,
                    offset,
                    order_by: order_by.clone(),
                    where_clause: None,
                },
                &cancel,
            )
            .await?;
            let rows = page.rows.len();
            stream.write_table_page_with_schema_cancellable(
                &table.name,
                postgres.then_some(table.namespace.as_str()),
                &page,
                &table_schemas[index],
                Some(&cancel),
            )?;
            exported_rows += rows as u64;
            progress.store(exported_rows, Ordering::Relaxed);
            if rows < page_size as usize {
                break;
            }
            offset = offset.saturating_add(rows as u64);
        }
        if table_has_identity[index] {
            stream.set_identity_insert(&table.name, false)?;
        }
    }
    // Triggers belong after the data. Replaying them during restore could
    // duplicate derived rows or reject a valid historical row.
    let mut trigger_count = 0;
    if kind == DatabaseKind::Sqlite && include_structure {
        let sets = driver
            .execute_object_sql(
                "SELECT sql FROM main.sqlite_master WHERE type='trigger' AND sql IS NOT NULL \
                 ORDER BY rowid",
            )
            .await?;
        for set in sets {
            for row in set.rows.iter() {
                export_checkpoint(Some(&cancel), None)?;
                if let Some(DbValue::Text(sql)) = row.first() {
                    stream.write_statement(sql)?;
                    trigger_count += 1;
                }
            }
        }
    }
    for statement in after_data {
        export_checkpoint(Some(&cancel), None)?;
        stream.write_statement(&statement)?;
    }
    if cancel.is_cancelled() {
        anyhow::bail!("Database export cancelled");
    }
    Ok((
        stream.finish()?,
        tables
            .len()
            .saturating_add(views.len())
            .saturating_add(trigger_count),
        exported_rows,
    ))
}

impl ExportStream {
    pub fn create(
        format: StreamFormat,
        kind: DatabaseKind,
        table: &str,
        path: PathBuf,
    ) -> Result<Self> {
        let (file, temporary_path) = export_scratch(&path)?.into_parts();
        Ok(Self {
            file: Some(file),
            path,
            temporary_path,
            binary: None,
            format,
            kind,
            table: table.to_string(),
            columns: None,
            wrote_rows: false,
        })
    }

    pub fn write_page_cancellable(
        &mut self,
        result: &QueryResultSet,
        cancel: Option<&tokio_util::sync::CancellationToken>,
        progress: Option<&AtomicU64>,
    ) -> Result<()> {
        export_checkpoint(cancel, None)?;
        if result.columns.is_empty() {
            anyhow::bail!("Cannot export a result without columns");
        }
        let columns = result
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        anyhow::ensure!(
            result.rows.iter().all(|row| row.len() == columns.len()),
            "行宽与列数不一致"
        );
        if let Some(previous) = &self.columns {
            if previous != &columns {
                anyhow::bail!("Column metadata changed while exporting");
            }
        } else {
            self.format.validate(&columns)?;
            if matches!(self.format, StreamFormat::Dbf | StreamFormat::Parquet) {
                let file = self
                    .file
                    .take()
                    .ok_or_else(|| anyhow::anyhow!("输出文件已关闭"))?;
                self.binary = Some(binary::Binary::new(self.format, file, result)?);
            } else {
                let title = self.table.clone();
                self.format.header(self.file_mut()?, &title, &columns)?;
            }
            self.columns = Some(columns);
        }

        match self.format {
            StreamFormat::Dbf | StreamFormat::Parquet => {
                self.binary
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("输出文件已关闭"))?
                    .page(result, cancel, progress)?;
            }
            StreamFormat::Xml | StreamFormat::Html | StreamFormat::Markdown => {
                self.format
                    .report(self.file_mut()?, result, cancel, progress)?;
            }
            StreamFormat::Csv | StreamFormat::Tsv | StreamFormat::Text => {
                let write_header = !self.wrote_rows;
                let mut writer = csv::WriterBuilder::new()
                    .delimiter(if self.format == StreamFormat::Csv {
                        b','
                    } else {
                        b'\t'
                    })
                    .has_headers(false)
                    .from_writer(self.file_mut()?);
                if write_header {
                    writer
                        .write_record(result.columns.iter().map(|column| column.name.as_str()))?;
                }
                for row in result.rows.iter() {
                    writer.write_record(row.iter().map(DbValue::display))?;
                    export_checkpoint(cancel, progress)?;
                }
                writer.flush()?;
                drop(writer);
                self.wrote_rows = true;
            }
            StreamFormat::Json => {
                for row in result.rows.iter() {
                    if self.wrote_rows {
                        self.file_mut()?.write_all(b",")?;
                    }
                    let mut object = serde_json::Map::new();
                    for (column, value) in result.columns.iter().zip(row) {
                        object.insert(column.name.clone(), db_value_json(value));
                    }
                    serde_json::to_writer(self.file_mut()?, &object)?;
                    self.wrote_rows = true;
                    export_checkpoint(cancel, progress)?;
                }
            }
            StreamFormat::Ndjson => {
                for row in result.rows.iter() {
                    let mut object = serde_json::Map::new();
                    for (column, value) in result.columns.iter().zip(row) {
                        object.insert(column.name.clone(), db_value_json(value));
                    }
                    serde_json::to_writer(self.file_mut()?, &object)?;
                    self.file_mut()?.write_all(b"\n")?;
                    self.wrote_rows = true;
                    export_checkpoint(cancel, progress)?;
                }
            }
            StreamFormat::Sql => {
                for row in result.rows.iter() {
                    let row_result = QueryResultSet {
                        columns: result.columns.clone(),
                        rows: Arc::new(vec![row.clone()]),
                        affected_rows: 0,
                    };
                    let sql = to_sql_insert_into(&row_result, &self.kind, &self.table)?;
                    self.file_mut()?.write_all(sql.as_bytes())?;
                    export_checkpoint(cancel, progress)?;
                }
                self.wrote_rows |= !result.rows.is_empty();
            }
        }
        export_checkpoint(cancel, None)?;
        Ok(())
    }

    pub fn finish(mut self) -> Result<PathBuf> {
        if self.columns.is_none() {
            anyhow::bail!("The table returned no columns");
        }
        if let Some(writer) = self.binary.take() {
            writer.finish()?;
        } else {
            let footer = self.format.footer();
            self.file_mut()?.write_all(footer)?;
            self.file_mut()?.flush()?;
            drop(self.file.take());
        }
        self.temporary_path.persist(&self.path)?;
        Ok(self.path)
    }

    #[expect(
        clippy::disallowed_types,
        reason = "The codecs share the synchronous output handle until the final flush"
    )]
    fn file_mut(&mut self) -> Result<&mut fs::File> {
        self.file
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Export stream is already finalized"))
    }
}

fn db_value_json(value: &DbValue) -> serde_json::Value {
    match value {
        DbValue::Null => serde_json::Value::Null,
        DbValue::Bool(value) => (*value).into(),
        DbValue::Int(value) => (*value).into(),
        DbValue::Float(value) => serde_json::json!(value),
        DbValue::Json(raw) => {
            serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.clone()))
        }
        _ => value.display().into(),
    }
}
#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        ExcelStream, ExportStream, SqlDumpMode, SqlDumpStream, StreamFormat, to_csv, to_json,
        to_sql_insert_into,
    };
    use crate::{
        config::connection::DatabaseKind,
        db::{Column, QueryResultSet, value::DbValue},
    };

    #[tokio::test]
    async fn export_publishes_only_complete_files_and_keeps_the_selected_path() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("订单.csv");
        tokio::fs::write(&target, b"existing").await.unwrap();
        for format in StreamFormat::ALL {
            let mut cancelled =
                ExportStream::create(format, DatabaseKind::Sqlite, "orders", target.clone())
                    .unwrap();
            let cancel = tokio_util::sync::CancellationToken::new();
            cancel.cancel();
            assert!(
                cancelled
                    .write_page_cancellable(&sample_result(), Some(&cancel), None)
                    .is_err()
            );
            drop(cancelled);
            assert_eq!(tokio::fs::read(&target).await.unwrap(), b"existing");
            assert_eq!(
                crate::local_file::test_file_count(dir.path())
                    .await
                    .unwrap(),
                1
            );
        }
        let mut stream = ExportStream::create(
            StreamFormat::Csv,
            DatabaseKind::Sqlite,
            "orders",
            target.clone(),
        )
        .unwrap();
        stream
            .write_page_cancellable(&sample_result(), None, None)
            .unwrap();
        assert_eq!(stream.finish().unwrap(), target);
        assert_eq!(
            tokio::fs::read(&target).await.unwrap(),
            to_csv(&sample_result()).unwrap()
        );
        let mut sheet = ExcelStream::create("orders", target.with_extension("xlsx")).unwrap();
        sheet
            .write_page_cancellable(&sample_result(), None, None)
            .unwrap();
        assert!(
            tokio::fs::read(sheet.finish().unwrap())
                .await
                .unwrap()
                .starts_with(b"PK")
        );
        let mut sql = SqlDumpStream::create(
            DatabaseKind::Sqlite,
            "orders",
            SqlDumpMode::DataOnly,
            None,
            None,
            target.with_extension("sql"),
        )
        .unwrap();
        sql.write_statement("SELECT 1;").unwrap();
        assert!(
            tokio::fs::read_to_string(sql.finish().unwrap())
                .await
                .unwrap()
                .contains("SELECT 1;")
        );
        assert_eq!(
            crate::local_file::test_file_count(dir.path())
                .await
                .unwrap(),
            3
        );
    }

    fn sample_result() -> QueryResultSet {
        QueryResultSet {
            columns: vec![
                Column {
                    name: "name".into(),
                },
                Column {
                    name: "active".into(),
                },
            ],
            rows: Arc::new(vec![
                vec![DbValue::Text("Ada, O'Neil".into()), DbValue::Bool(true)],
                vec![DbValue::Text(String::new()), DbValue::Null],
            ]),
            affected_rows: 0,
        }
    }

    #[test]
    fn csv_json_and_sql_exports_preserve_nulls_and_escape_values() {
        let result = sample_result();

        let csv = String::from_utf8(to_csv(&result).expect("CSV export")).unwrap();
        assert!(csv.contains("\"Ada, O'Neil\",true"));
        assert!(csv.contains(",NULL"));
        assert!(csv.lines().any(|line| line == ",NULL"));

        let json: serde_json::Value =
            serde_json::from_str(&to_json(&result).expect("JSON export")).unwrap();
        assert_eq!(json[0]["name"], "Ada, O'Neil");
        assert_eq!(json[0]["active"], true);
        assert_eq!(json[1]["name"], "");
        assert!(json[1]["active"].is_null());

        let sql = to_sql_insert_into(&result, &DatabaseKind::Sqlite, "people").expect("SQL export");
        assert!(sql.contains("INSERT INTO \"people\" (\"name\", \"active\")"));
        assert!(sql.contains("'Ada, O''Neil', true"));
        assert!(sql.contains("'', NULL"));
    }
}

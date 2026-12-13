use crate::config::connection::DatabaseKind;
use crate::db::schema::{ForeignKeySchema, TableSchema};
use crate::db::{DatabaseDriver, PageQueryRequest, QueryResultSet, value::DbValue};
use anyhow::Result;
use rust_xlsxwriter::{Format, Workbook};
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

static EXPORT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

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
                                "JSON export cannot represent a non-finite value in column {column}"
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
                        "SQL INSERT export cannot represent a non-finite floating-point value for {kind:?}"
                    ),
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

#[derive(Clone, Copy)]
pub enum StreamFormat {
    Csv,
    Json,
    Ndjson,
    Sql,
}

pub struct ExportStream {
    file: Option<fs::File>,
    path: PathBuf,
    temporary_path: PathBuf,
    format: StreamFormat,
    kind: DatabaseKind,
    table: String,
    columns: Option<Vec<String>>,
    wrote_rows: bool,
    finished: bool,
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
        DatabaseKind::Redis | DatabaseKind::MongoDb => false,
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
            "SQL dump cannot insert rows into a table with only generated columns for this data source"
        ),
    }
}

pub struct SqlDumpStream {
    file: Option<fs::File>,
    path: PathBuf,
    temporary_path: PathBuf,
    kind: DatabaseKind,
    table: String,
    schema: Option<String>,
    finished: bool,
}

pub struct ExcelStream {
    workbook: Workbook,
    path: PathBuf,
    temporary_path: PathBuf,
    sheet_name: String,
    next_row: u32,
    columns: Option<Vec<String>>,
    finished: bool,
}

impl ExcelStream {
    pub fn create(sheet_name: &str) -> Result<Self> {
        let (path, temporary_path) = export_paths("xlsx")?;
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
            finished: false,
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
        fs::rename(&self.temporary_path, &self.path)?;
        self.finished = true;
        Ok(self.path.clone())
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
        DbValue::Int(value) if value.unsigned_abs() <= 9_007_199_254_740_991 => {
            worksheet.write_number(row, column, *value as f64)?;
        }
        DbValue::Float(value) if value.is_finite() => {
            worksheet.write_number(row, column, *value)?;
        }
        DbValue::Bytes(bytes) => {
            let hex = bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            worksheet.write_string(row, column, hex)?;
        }
        value => {
            worksheet.write_string(row, column, value.display())?;
        }
    }
    Ok(())
}

impl SqlDumpStream {
    pub fn create(
        kind: DatabaseKind,
        table: &str,
        mode: SqlDumpMode,
        table_schema: Option<&str>,
        schema: Option<&crate::db::schema::TableSchema>,
    ) -> Result<Self> {
        let (path, temporary_path) = export_paths("sql")?;
        let mut file = fs::File::create(&temporary_path)?;
        let header_result = (|| -> Result<()> {
            if let Some(schema) = schema.filter(|_| {
                matches!(
                    mode,
                    SqlDumpMode::StructureOnly | SqlDumpMode::StructureAndData
                )
            }) {
                file.write_all(schema.ddl.as_bytes())?;
                if !schema.ddl.ends_with('\n') {
                    file.write_all(b"\n")?;
                }
                file.write_all(b"\n")?;
            }
            Ok(())
        })();
        if let Err(error) = header_result {
            drop(file);
            let _ = fs::remove_file(&temporary_path);
            return Err(error);
        }
        Ok(Self {
            file: Some(file),
            path,
            temporary_path,
            kind,
            table: table.to_string(),
            schema: table_schema.map(str::to_owned),
            finished: false,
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
        self.file_mut()?.write_all(statement.as_bytes())?;
        if !statement.ends_with('\n') {
            self.file_mut()?.write_all(b"\n")?;
        }
        self.file_mut()?.write_all(b"\n")?;
        Ok(())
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
        fs::rename(&self.temporary_path, &self.path)?;
        self.finished = true;
        Ok(self.path.clone())
    }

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
    for namespace in namespaces {
        if cancel.is_cancelled() {
            anyhow::bail!("Database export cancelled");
        }
        tables.extend(
            driver
                .list_tables(&namespace)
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
                    .list_views(&namespace)
                    .await?
                    .into_iter()
                    .map(|name| (namespace.clone(), name)),
            );
        }
    }
    let mut stream = SqlDumpStream::create(kind.clone(), "", mode, None, None)?;
    let mut table_orders = Vec::with_capacity(tables.len());
    let mut table_foreign_keys = Vec::with_capacity(tables.len());
    let mut table_ddls = Vec::with_capacity(tables.len());
    let mut table_has_identity = Vec::with_capacity(tables.len());
    let mut table_schemas = Vec::with_capacity(tables.len());
    for table in &tables {
        if cancel.is_cancelled() {
            anyhow::bail!("Database export cancelled");
        }
        let schema = driver.describe_table(&table.namespace, &table.name).await?;
        table_orders.push(table_export_order(&schema));
        table_foreign_keys.push(schema.foreign_keys.clone());
        table_has_identity.push(
            kind == DatabaseKind::SqlServer
                && schema
                    .columns
                    .iter()
                    .any(|column| column.extra.starts_with("IDENTITY(")),
        );
        table_ddls.push(include_structure.then(|| schema.ddl.clone()));
        table_schemas.push(schema);
    }
    let dependency_order = database_table_order(&tables, &table_foreign_keys, &kind);
    if include_structure {
        for index in &dependency_order {
            if cancel.is_cancelled() {
                anyhow::bail!("Database export cancelled");
            }
            stream.write_statement(table_ddls[*index].as_deref().unwrap_or_default())?;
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
    if cancel.is_cancelled() {
        anyhow::bail!("Database export cancelled");
    }
    Ok((
        stream.finish()?,
        tables.len().saturating_add(views.len()),
        exported_rows,
    ))
}

impl ExportStream {
    pub fn create(format: StreamFormat, kind: DatabaseKind, table: &str) -> Result<Self> {
        let extension = match format {
            StreamFormat::Csv => "csv",
            StreamFormat::Json => "json",
            StreamFormat::Ndjson => "ndjson",
            StreamFormat::Sql => "sql",
        };
        let (path, temporary_path) = export_paths(extension)?;
        let file = fs::File::create(&temporary_path)?;
        Ok(Self {
            file: Some(file),
            path,
            temporary_path,
            format,
            kind,
            table: table.to_string(),
            columns: None,
            wrote_rows: false,
            finished: false,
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
        if let Some(previous) = &self.columns {
            if previous != &columns {
                anyhow::bail!("Column metadata changed while exporting");
            }
        } else {
            self.columns = Some(columns);
            if matches!(self.format, StreamFormat::Json) {
                self.file_mut()?.write_all(b"[")?;
            }
        }

        match self.format {
            StreamFormat::Csv => {
                let write_header = !self.wrote_rows;
                let mut writer = csv::WriterBuilder::new()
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
        if matches!(self.format, StreamFormat::Json) {
            self.file_mut()?.write_all(b"]")?;
        }
        self.file_mut()?.flush()?;
        drop(self.file.take());
        fs::rename(&self.temporary_path, &self.path)?;
        self.finished = true;
        Ok(self.path.clone())
    }

    fn file_mut(&mut self) -> Result<&mut fs::File> {
        self.file
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Export stream is already finalized"))
    }
}

impl Drop for ExportStream {
    fn drop(&mut self) {
        if !self.finished {
            drop(self.file.take());
            let _ = fs::remove_file(&self.temporary_path);
        }
    }
}

impl Drop for SqlDumpStream {
    fn drop(&mut self) {
        if !self.finished {
            drop(self.file.take());
            let _ = fs::remove_file(&self.temporary_path);
        }
    }
}

impl Drop for ExcelStream {
    fn drop(&mut self) {
        if !self.finished {
            let _ = fs::remove_file(&self.temporary_path);
        }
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
pub fn export_dir() -> Result<PathBuf> {
    let p = directories::ProjectDirs::from("dev", "Tabula", "Tabula")
        .ok_or_else(|| anyhow::anyhow!("no application data directory"))?
        .data_dir()
        .join("exports");
    fs::create_dir_all(&p)?;
    Ok(p)
}
fn export_paths(extension: &str) -> Result<(PathBuf, PathBuf)> {
    let directory = export_dir()?;
    let stem = format!("tabula-{}", chrono_stamp());
    Ok((
        directory.join(format!("{stem}.{extension}")),
        directory.join(format!("{stem}.{extension}.partial")),
    ))
}
fn chrono_stamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = EXPORT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}-{sequence:x}")
}

#[cfg(test)]
mod tests {
    use super::{to_csv, to_json, to_sql_insert_into};
    use crate::config::connection::DatabaseKind;
    use crate::db::{Column, QueryResultSet, value::DbValue};
    use std::sync::Arc;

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

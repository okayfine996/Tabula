//! Table metadata from the `ALL_*` views, for Oracle Database 12c and later.
use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result, ensure};

use super::{Backend, OracleDriver, count, ora_lit};
use crate::{
    config::connection::DatabaseKind,
    db::{
        PageQueryRequest, QueryResultSet, quote_identifier,
        schema::{ForeignKeySchema, IndexSchema, TableColumn, TableSchema},
        value::DbValue,
    },
    i18n::{tf, tr},
};

/// The type as it is written in DDL. `DATA_TYPE` alone has no length or precision.
const TYPE_SQL: &str =
    "CASE WHEN c.DATA_TYPE_OWNER IS NOT NULL AND c.DATA_TYPE_OWNER NOT IN ('SYS', 'PUBLIC') THEN \
     '\"' || c.DATA_TYPE_OWNER || '\".\"' || c.DATA_TYPE || '\"' WHEN c.DATA_TYPE IN ('VARCHAR2', \
     'CHAR') THEN c.DATA_TYPE || '(' || c.CHAR_LENGTH || DECODE(c.CHAR_USED, 'C', ' CHAR') || ')' \
     WHEN c.DATA_TYPE IN ('NVARCHAR2', 'NCHAR') THEN c.DATA_TYPE || '(' || c.CHAR_LENGTH || ')' \
     WHEN c.DATA_TYPE IN ('RAW', 'UROWID') THEN c.DATA_TYPE || '(' || c.DATA_LENGTH || ')' WHEN \
     c.DATA_TYPE = 'FLOAT' THEN 'FLOAT(' || c.DATA_PRECISION || ')' WHEN c.DATA_TYPE = 'NUMBER' \
     AND c.DATA_PRECISION IS NOT NULL THEN 'NUMBER(' || c.DATA_PRECISION || CASE WHEN \
     c.DATA_SCALE <> 0 THEN ',' || c.DATA_SCALE END || ')' WHEN c.DATA_TYPE = 'NUMBER' AND \
     c.DATA_SCALE = 0 THEN 'NUMBER(38)' WHEN c.DATA_TYPE = 'NUMBER' AND c.DATA_SCALE IS NOT NULL \
     THEN 'NUMBER(*,' || c.DATA_SCALE || ')' ELSE c.DATA_TYPE END";

fn text(row: &[DbValue], index: usize) -> String {
    match row.get(index) {
        None | Some(DbValue::Null) => String::new(),
        Some(value) => value.display(),
    }
}

fn optional(row: &[DbValue], index: usize) -> Option<String> {
    Some(text(row, index).trim().to_owned()).filter(|value| !value.is_empty())
}

fn columns(set: &QueryResultSet, primary: &QueryResultSet) -> Vec<TableColumn> {
    let is_primary = |name: &str| primary.rows.iter().any(|row| text(row, 0) == name);
    set.rows
        .iter()
        .map(|row| {
            let name = text(row, 0);
            let default = optional(row, 3);
            let identity = optional(row, 6);
            let is_virtual = text(row, 5) == "YES";
            let extra = match (&identity, &default) {
                (Some(kind), _) => format!("GENERATED {kind} AS IDENTITY"),
                (None, Some(expression)) if is_virtual => {
                    format!("GENERATED ALWAYS AS ({expression}) VIRTUAL")
                }
                _ => String::new(),
            };
            TableColumn {
                primary_key: is_primary(&name),
                name,
                data_type: text(row, 1),
                nullable: text(row, 2) != "N",
                // The default of an identity column is its hidden sequence.
                default_value: default.filter(|_| extra.is_empty()),
                extra,
                comment: optional(row, 4),
            }
        })
        .collect()
}

fn indexes(set: &QueryResultSet) -> Vec<IndexSchema> {
    let mut indexes = BTreeMap::<String, IndexSchema>::new();
    for row in set.rows.iter() {
        let expression = optional(row, 4);
        let index = indexes.entry(text(row, 0)).or_insert_with(|| IndexSchema {
            name: text(row, 0),
            columns: Vec::new(),
            unique: text(row, 1) == "UNIQUE",
            index_type: text(row, 2),
            simple: text(row, 2) == "NORMAL",
            // Oracle has no such indexes.
            partial: false,
        });
        index
            .columns
            .push(expression.unwrap_or_else(|| text(row, 3)));
    }
    indexes.into_values().collect()
}

impl OracleDriver {
    pub(super) async fn describe(
        &self,
        schema: &str,
        table: &str,
        dump: bool,
    ) -> Result<TableSchema> {
        ensure!(!table.is_empty(), tr("请选择表名"));
        let owner = ora_lit(self.owner(schema));
        let name = ora_lit(table);
        // DATA_DEFAULT and COLUMN_EXPRESSION are LONG, so they cannot be used in expressions.
        let column_set = self
            .run_one(&format!(
                "SELECT c.COLUMN_NAME, {TYPE_SQL}, c.NULLABLE, c.DATA_DEFAULT, m.COMMENTS, \
                 c.VIRTUAL_COLUMN, i.GENERATION_TYPE FROM ALL_TAB_COLS c LEFT JOIN \
                 ALL_COL_COMMENTS m ON m.OWNER = c.OWNER AND m.TABLE_NAME = c.TABLE_NAME AND \
                 m.COLUMN_NAME = c.COLUMN_NAME LEFT JOIN ALL_TAB_IDENTITY_COLS i ON i.OWNER = \
                 c.OWNER AND i.TABLE_NAME = c.TABLE_NAME AND i.COLUMN_NAME = c.COLUMN_NAME WHERE \
                 c.OWNER = {owner} AND c.TABLE_NAME = {name} AND c.HIDDEN_COLUMN = 'NO' ORDER BY \
                 c.COLUMN_ID"
            ))
            .await?;
        ensure!(
            !column_set.rows.is_empty(),
            tf!(
                "没有找到 Oracle 表「{table}」，或当前账号无权查看",
                "Oracle table \"{table}\" was not found, or your account cannot see it"
            )
        );
        let primary = self
            .run_one(&format!(
                "SELECT k.COLUMN_NAME FROM ALL_CONSTRAINTS c JOIN ALL_CONS_COLUMNS k ON k.OWNER = \
                 c.OWNER AND k.CONSTRAINT_NAME = c.CONSTRAINT_NAME WHERE c.OWNER = {owner} AND \
                 c.TABLE_NAME = {name} AND c.CONSTRAINT_TYPE = 'P' ORDER BY k.POSITION"
            ))
            .await?;
        let index_set = self
            .run_one(&format!(
                "SELECT i.INDEX_NAME, i.UNIQUENESS, i.INDEX_TYPE, k.COLUMN_NAME, \
                 e.COLUMN_EXPRESSION FROM ALL_INDEXES i JOIN ALL_IND_COLUMNS k ON k.INDEX_OWNER = \
                 i.OWNER AND k.INDEX_NAME = i.INDEX_NAME LEFT JOIN ALL_IND_EXPRESSIONS e ON \
                 e.INDEX_OWNER = k.INDEX_OWNER AND e.INDEX_NAME = k.INDEX_NAME AND \
                 e.COLUMN_POSITION = k.COLUMN_POSITION WHERE i.TABLE_OWNER = {owner} AND \
                 i.TABLE_NAME = {name} ORDER BY i.INDEX_NAME, k.COLUMN_POSITION"
            ))
            .await?;
        let key_set = self
            .run_one(&format!(
                "SELECT c.CONSTRAINT_NAME, k.COLUMN_NAME, r.OWNER, r.TABLE_NAME, p.COLUMN_NAME, \
                 c.DELETE_RULE FROM ALL_CONSTRAINTS c JOIN ALL_CONS_COLUMNS k ON k.OWNER = \
                 c.OWNER AND k.CONSTRAINT_NAME = c.CONSTRAINT_NAME JOIN ALL_CONSTRAINTS r ON \
                 r.OWNER = c.R_OWNER AND r.CONSTRAINT_NAME = c.R_CONSTRAINT_NAME JOIN \
                 ALL_CONS_COLUMNS p ON p.OWNER = r.OWNER AND p.CONSTRAINT_NAME = \
                 r.CONSTRAINT_NAME AND p.POSITION = k.POSITION WHERE c.CONSTRAINT_TYPE = 'R' AND \
                 c.OWNER = {owner} AND c.TABLE_NAME = {name} ORDER BY c.CONSTRAINT_NAME, \
                 k.POSITION"
            ))
            .await?;
        let foreign_keys = key_set
            .rows
            .iter()
            .map(|row| ForeignKeySchema {
                name: text(row, 0),
                column: text(row, 1),
                // Only a key into another schema needs a qualified name.
                referenced_schema: optional(row, 2).filter(|name| name != self.owner(schema)),
                referenced_table: text(row, 3),
                referenced_column: text(row, 4),
                on_update: "NO ACTION".into(),
                on_delete: text(row, 5),
            })
            .collect();
        let ddl = match self.table_ddl(&owner, &name, dump).await {
            Ok(ddl) => ddl,
            // Reading another schema's DDL needs SELECT_CATALOG_ROLE. A dump cannot go on without
            // it.
            Err(error) if !dump => {
                tracing::debug!(%error, "Oracle table DDL is not available");
                String::new()
            }
            Err(error) => return Err(error.context(tr("无法读取 Oracle 表定义"))),
        };
        Ok(TableSchema {
            name: table.to_owned(),
            columns: columns(&column_set, &primary),
            indexes: indexes(&index_set),
            foreign_keys,
            ddl,
        })
    }

    /// Sets how `DBMS_METADATA` writes DDL. Other backends have no session that keeps the setting.
    async fn transform(&self, dump: bool, qualified: bool) -> Result<()> {
        if !matches!(self.backend, Backend::Native { .. }) {
            return Ok(());
        }
        let options = [
            ("SQLTERMINATOR", true),
            ("SEGMENT_ATTRIBUTES", !dump),
            ("STORAGE", false),
            ("REF_CONSTRAINTS", !dump),
            ("EMIT_SCHEMA", qualified),
        ]
        .map(|(option, value)| {
            format!(
                "DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, '{option}', \
                 {value}); "
            )
        })
        .concat();
        self.run_one(&format!("BEGIN {options}END;")).await?;
        Ok(())
    }

    /// Reads DDL with statement terminators. A dump leaves out foreign keys and storage details, so
    /// tables can be created in any order and on another server.
    async fn table_ddl(&self, owner: &str, name: &str, dump: bool) -> Result<String> {
        self.transform(dump, !dump).await?;
        let mut parts = Vec::new();
        parts.push(
            self.run_one(&format!(
                "SELECT DBMS_METADATA.GET_DDL('TABLE', {name}, {owner}) FROM DUAL"
            ))
            .await?,
        );
        for (kind, catalog) in [(
            "INDEX",
            // Constraint indexes and LOB indexes are created with the table.
            format!(
                "ALL_INDEXES o WHERE o.TABLE_OWNER = {owner} AND o.TABLE_NAME = {name} AND \
                 o.INDEX_TYPE <> 'LOB' AND o.GENERATED = 'N' AND NOT EXISTS (SELECT 1 FROM \
                 ALL_CONSTRAINTS c WHERE c.INDEX_NAME = o.INDEX_NAME AND c.OWNER = {owner} AND \
                 c.TABLE_NAME = {name})"
            ),
        )] {
            parts.push(
                self.run_one(&format!(
                    "SELECT DBMS_METADATA.GET_DDL('{kind}', o.INDEX_NAME, o.OWNER) FROM {catalog} \
                     ORDER BY o.INDEX_NAME"
                ))
                .await?,
            );
        }
        let comments = self
            .run_one(&format!(
                "SELECT COUNT(*) FROM (SELECT COMMENTS FROM ALL_COL_COMMENTS WHERE OWNER = \
                 {owner} AND TABLE_NAME = {name} AND COMMENTS IS NOT NULL UNION ALL SELECT \
                 COMMENTS FROM ALL_TAB_COMMENTS WHERE OWNER = {owner} AND TABLE_NAME = {name} AND \
                 COMMENTS IS NOT NULL)"
            ))
            .await?;
        if comments
            .rows
            .first()
            .and_then(|row| row.first())
            .and_then(count)
            .is_some_and(|comments| comments > 0)
        {
            parts.push(
                self.run_one(&format!(
                    "SELECT DBMS_METADATA.GET_DEPENDENT_DDL('COMMENT', {name}, {owner}) FROM DUAL"
                ))
                .await?,
            );
        }
        Ok(parts
            .iter()
            .flat_map(|set| set.rows.iter())
            .map(|row| text(row, 0).trim().to_owned())
            .filter(|ddl| !ddl.is_empty())
            .collect::<Vec<_>>()
            .join("\n"))
    }

    pub(super) async fn view_ddl(&self, owner: &str, view: &str) -> Result<String> {
        let first = |set: QueryResultSet| set.rows.first().map(|row| text(row, 0));
        self.transform(false, owner != self.schema).await?;
        let ddl = self
            .run_one(&format!(
                "SELECT DBMS_METADATA.GET_DDL('VIEW', {}, {}) FROM DUAL",
                ora_lit(view),
                ora_lit(owner)
            ))
            .await;
        match ddl {
            Ok(set) => first(set).map(|ddl| ddl.trim().to_owned()),
            // The query is visible even without the privilege to read DDL.
            Err(error) => {
                tracing::debug!(%error, "Oracle view DDL is not available");
                let query = self
                    .run_one(&format!(
                        "SELECT TEXT FROM ALL_VIEWS WHERE OWNER = {} AND VIEW_NAME = {}",
                        ora_lit(owner),
                        ora_lit(view)
                    ))
                    .await?;
                let name = quote_identifier(&DatabaseKind::Oracle, view);
                first(query).map(|query| {
                    let query = query.trim().trim_end_matches(';');
                    format!("CREATE OR REPLACE VIEW {name} AS\n{query}")
                })
            }
        }
        .filter(|ddl| !ddl.is_empty())
        .with_context(|| {
            tf!(
                "未找到 Oracle 视图「{view}」的定义",
                "No definition found for Oracle view \"{view}\""
            )
        })
    }

    /// Foreign keys as separate statements, to run after every table exists and has its rows.
    pub(super) async fn foreign_key_ddl(&self, owner: &str, table: &str) -> Result<Vec<String>> {
        let set = self
            .run_one(&format!(
                "SELECT DBMS_METADATA.GET_DDL('REF_CONSTRAINT', CONSTRAINT_NAME, OWNER) FROM \
                 ALL_CONSTRAINTS WHERE OWNER = {} AND TABLE_NAME = {} AND CONSTRAINT_TYPE = 'R' \
                 ORDER BY CONSTRAINT_NAME",
                ora_lit(owner),
                ora_lit(table)
            ))
            .await
            .context(tr("无法读取 Oracle 外键定义"))?;
        Ok(set
            .rows
            .iter()
            .map(|row| text(row, 0).trim().trim_end_matches(';').to_owned())
            .collect())
    }

    /// The visible columns of a table or view with their types.
    async fn column_types(&self, request: &PageQueryRequest) -> Result<Vec<(String, String)>> {
        let set = self
            .run_one(&format!(
                "SELECT COLUMN_NAME, DATA_TYPE FROM ALL_TAB_COLS WHERE OWNER = {} AND TABLE_NAME \
                 = {} AND HIDDEN_COLUMN = 'NO' ORDER BY COLUMN_ID",
                ora_lit(self.owner(request.schema.as_deref().unwrap_or_default())),
                ora_lit(&request.table)
            ))
            .await?;
        ensure!(
            !set.rows.is_empty(),
            tf!(
                "没有找到表「{}」",
                "Table \"{}\" was not found",
                request.table
            )
        );
        Ok(set
            .rows
            .iter()
            .map(|row| (text(row, 0), text(row, 1)))
            .collect())
    }

    /// Reads a page through a column list that turns XML into text, for tables the driver cannot
    /// read with `*`.
    pub(super) async fn readable_page(
        &self,
        request: &PageQueryRequest,
        sql: &str,
    ) -> Result<QueryResultSet> {
        let list = self
            .column_types(request)
            .await?
            .iter()
            .map(|(name, data_type)| readable_column(name, data_type))
            .collect::<Vec<_>>();
        // `*` appears first in the generated statement, before any filter.
        self.run_one(&sql.replacen('*', &list.join(", "), 1)).await
    }

    /// The driver reports an empty LOB as NULL. Reads the page again with a marker for each LOB
    /// column that has a NULL, so that both come from the same snapshot.
    pub(super) async fn restore_empty_lobs(
        &self,
        request: &PageQueryRequest,
        sql: &str,
        page: QueryResultSet,
    ) -> Result<QueryResultSet> {
        let missing = |index: usize| {
            page.rows
                .iter()
                .any(|row| matches!(row.get(index), Some(DbValue::Null)))
        };
        if !(0..page.columns.len()).any(missing) {
            return Ok(page);
        }
        let columns = self.column_types(request).await?;
        let lobs = columns
            .iter()
            .enumerate()
            .filter(|(index, (_, data_type))| {
                matches!(data_type.as_str(), "BLOB" | "CLOB" | "NCLOB") && missing(*index)
            })
            .map(|(index, (name, data_type))| (index, name, data_type == "BLOB"))
            .collect::<Vec<_>>();
        if lobs.is_empty() || columns.len() != page.columns.len() {
            return Ok(page);
        }
        let mut list = columns
            .iter()
            .map(|(name, data_type)| readable_column(name, data_type))
            .collect::<Vec<_>>();
        list.extend(lobs.iter().map(|(_, name, _)| {
            let name = quote_identifier(&DatabaseKind::Oracle, name);
            format!("CASE WHEN {name} IS NULL THEN 0 ELSE 1 END")
        }));
        let mut page = self
            .run_one(&sql.replacen('*', &list.join(", "), 1))
            .await?;
        let width = columns.len();
        page.columns.truncate(width);
        for row in Arc::make_mut(&mut page.rows) {
            let marks = row.split_off(width.min(row.len()));
            for ((index, _, binary), mark) in lobs.iter().zip(marks) {
                if let Some(cell) = row.get_mut(*index)
                    && matches!(cell, DbValue::Null)
                    && mark.display() == "1"
                {
                    *cell = if *binary {
                        DbValue::Bytes(Vec::new())
                    } else {
                        DbValue::Text(String::new())
                    };
                }
            }
        }
        Ok(page)
    }
}

fn readable_column(name: &str, data_type: &str) -> String {
    let name = quote_identifier(&DatabaseKind::Oracle, name);
    if data_type == "XMLTYPE" {
        format!("XMLSERIALIZE(CONTENT {name} AS CLOB) AS {name}")
    } else {
        name
    }
}

//! Table metadata from the `sys` catalog views, and the DDL that recreates a table.
use std::collections::BTreeMap;

use anyhow::{Result, ensure};

use super::{SqlServerDriver, flag, literal, optional, quote, split_name, text};
use crate::{
    db::{
        QueryResultSet,
        schema::{ForeignKeySchema, IndexSchema, TableColumn, TableSchema},
    },
    i18n::tf,
};

/// The type as it is written in DDL. A user-defined type needs its schema.
pub(crate) const TYPE_SQL: &str =
    "CASE WHEN ty.is_user_defined = 1 THEN QUOTENAME(SCHEMA_NAME(ty.schema_id)) + N'.' + \
     QUOTENAME(ty.name) WHEN ty.name IN ('varchar', 'char', 'varbinary', 'binary') THEN ty.name + \
     '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length AS varchar(10)) END + \
     ')' WHEN ty.name IN ('nvarchar', 'nchar') THEN ty.name + '(' + CASE WHEN c.max_length = -1 \
     THEN 'max' ELSE CAST(c.max_length / 2 AS varchar(10)) END + ')' WHEN ty.name IN ('decimal', \
     'numeric') THEN ty.name + '(' + CAST(c.precision AS varchar(10)) + ',' + CAST(c.scale AS \
     varchar(10)) + ')' WHEN ty.name IN ('time', 'datetime2', 'datetimeoffset') THEN ty.name + \
     '(' + CAST(c.scale AS varchar(10)) + ')' WHEN ty.name = 'timestamp' THEN 'rowversion' ELSE \
     ty.name END";

struct ColumnInfo {
    column: TableColumn,
    /// The name of the default constraint, unless the server generated it.
    default_name: Option<String>,
    /// Set only if it differs from the database.
    collation: Option<String>,
    sparse: bool,
    rowguid: bool,
}

struct KeyPart {
    column: String,
    included: bool,
    descending: bool,
}

struct IndexInfo {
    name: String,
    kind: String,
    unique: bool,
    primary: bool,
    constraint: bool,
    /// The server chose the name, so a copy of the table should get its own.
    generated: bool,
    disabled: bool,
    filter: Option<String>,
    parts: Vec<KeyPart>,
}

struct CheckInfo {
    name: Option<String>,
    definition: String,
    trusted: bool,
}

/// Everything that the catalog knows about one table.
pub(super) struct TableInfo {
    schema: String,
    name: String,
    comment: Option<String>,
    columns: Vec<ColumnInfo>,
    indexes: Vec<IndexInfo>,
    foreign_keys: Vec<ForeignKeySchema>,
    checks: Vec<CheckInfo>,
}

impl SqlServerDriver {
    pub(super) async fn table(&self, database: &str, table: &str) -> Result<TableInfo> {
        let (schema, name) = split_name(table);
        let target = format!(
            "SCHEMA_NAME(t.schema_id) = {} AND t.name = {}",
            literal(schema),
            literal(name)
        );
        let columns = self.rows(database, &column_sql(&target)).await?;
        ensure!(
            !columns.rows.is_empty(),
            tf!(
                "没有找到 SQL Server 表「{table}」，或当前账号无权查看",
                "SQL Server table \"{table}\" was not found, or your account cannot see it"
            )
        );
        let indexes = self.rows(database, &index_sql(&target)).await?;
        let keys = self.rows(database, &foreign_key_sql(&target)).await?;
        let checks = self
            .rows(
                database,
                &format!(
                    "SELECT CASE WHEN k.is_system_named = 0 THEN k.name END, k.definition, \
                     k.is_not_trusted FROM sys.check_constraints k JOIN sys.tables t ON \
                     t.object_id = k.parent_object_id WHERE {target} ORDER BY k.name"
                ),
            )
            .await?;
        let comment = self
            .rows(
                database,
                &format!(
                    "SELECT CAST(p.value AS nvarchar(max)) FROM sys.extended_properties p JOIN \
                     sys.tables t ON t.object_id = p.major_id WHERE p.class = 1 AND p.minor_id = \
                     0 AND p.name = N'MS_Description' AND {target}"
                ),
            )
            .await?;
        Ok(TableInfo {
            schema: schema.to_owned(),
            name: name.to_owned(),
            comment: comment.rows.first().and_then(|row| optional(row, 0)),
            columns: read_columns(&columns),
            indexes: read_indexes(&indexes),
            foreign_keys: read_foreign_keys(&keys),
            checks: checks
                .rows
                .iter()
                .map(|row| CheckInfo {
                    name: optional(row, 0),
                    definition: text(row, 1),
                    trusted: !flag(row, 2),
                })
                .collect(),
        })
    }
}

fn column_sql(target: &str) -> String {
    format!(
        "SELECT c.name, {TYPE_SQL}, c.is_nullable, d.definition, c.is_identity, \
         CONVERT(nvarchar(100), i.seed_value), CONVERT(nvarchar(100), i.increment_value), \
         m.definition, m.is_persisted, CAST(CASE WHEN pk.column_id IS NULL THEN 0 ELSE 1 END AS \
         bit), CAST(p.value AS nvarchar(max)), CASE WHEN d.is_system_named = 0 THEN d.name END, \
         CASE WHEN ty.is_user_defined = 0 AND c.collation_name <> CONVERT(nvarchar(128), \
         DATABASEPROPERTYEX(DB_NAME(), 'Collation')) COLLATE DATABASE_DEFAULT THEN \
         c.collation_name END, c.is_sparse, c.is_rowguidcol FROM sys.columns c JOIN sys.tables t \
         ON t.object_id = c.object_id JOIN sys.types ty ON ty.user_type_id = c.user_type_id LEFT \
         JOIN sys.default_constraints d ON d.object_id = c.default_object_id LEFT JOIN \
         sys.identity_columns i ON i.object_id = c.object_id AND i.column_id = c.column_id LEFT \
         JOIN sys.computed_columns m ON m.object_id = c.object_id AND m.column_id = c.column_id \
         LEFT JOIN sys.extended_properties p ON p.class = 1 AND p.major_id = c.object_id AND \
         p.minor_id = c.column_id AND p.name = N'MS_Description' LEFT JOIN (SELECT ic.object_id, \
         ic.column_id FROM sys.indexes x JOIN sys.index_columns ic ON ic.object_id = x.object_id \
         AND ic.index_id = x.index_id WHERE x.is_primary_key = 1 AND ic.is_included_column = 0) \
         pk ON pk.object_id = c.object_id AND pk.column_id = c.column_id WHERE {target} ORDER BY \
         c.column_id"
    )
}

fn index_sql(target: &str) -> String {
    format!(
        "SELECT x.name, x.type_desc, x.is_unique, x.is_primary_key, x.is_unique_constraint, \
         CAST(COALESCE(k.is_system_named, 0) AS bit), x.is_disabled, x.filter_definition, c.name, \
         ic.is_included_column, ic.is_descending_key FROM sys.indexes x JOIN sys.tables t ON \
         t.object_id = x.object_id JOIN sys.index_columns ic ON ic.object_id = x.object_id AND \
         ic.index_id = x.index_id JOIN sys.columns c ON c.object_id = ic.object_id AND \
         c.column_id = ic.column_id LEFT JOIN sys.key_constraints k ON k.parent_object_id = \
         x.object_id AND k.unique_index_id = x.index_id WHERE {target} AND x.is_hypothetical = 0 \
         AND (ic.key_ordinal > 0 OR ic.is_included_column = 1 OR x.type NOT IN (1, 2)) ORDER BY \
         x.name, ic.is_included_column, ic.key_ordinal, ic.index_column_id"
    )
}

fn foreign_key_sql(target: &str) -> String {
    format!(
        "SELECT f.name, pc.name, SCHEMA_NAME(r.schema_id) + N'.' + r.name, rc.name, \
         f.update_referential_action_desc, f.delete_referential_action_desc FROM sys.foreign_keys \
         f JOIN sys.tables t ON t.object_id = f.parent_object_id JOIN sys.foreign_key_columns fc \
         ON fc.constraint_object_id = f.object_id JOIN sys.columns pc ON pc.object_id = \
         fc.parent_object_id AND pc.column_id = fc.parent_column_id JOIN sys.tables r ON \
         r.object_id = f.referenced_object_id JOIN sys.columns rc ON rc.object_id = \
         fc.referenced_object_id AND rc.column_id = fc.referenced_column_id WHERE {target} ORDER \
         BY f.name, fc.constraint_column_id"
    )
}

fn read_columns(set: &QueryResultSet) -> Vec<ColumnInfo> {
    set.rows
        .iter()
        .map(|row| {
            let extra = if flag(row, 4) {
                format!(
                    "IDENTITY({},{})",
                    optional(row, 5).unwrap_or_else(|| "1".into()),
                    optional(row, 6).unwrap_or_else(|| "1".into())
                )
            } else if let Some(definition) = optional(row, 7) {
                let persisted = if flag(row, 8) { " PERSISTED" } else { "" };
                format!("COMPUTED AS {definition}{persisted}")
            } else {
                String::new()
            };
            ColumnInfo {
                column: TableColumn {
                    name: text(row, 0),
                    data_type: text(row, 1),
                    nullable: flag(row, 2),
                    default_value: optional(row, 3),
                    primary_key: flag(row, 9),
                    extra,
                    comment: optional(row, 10),
                },
                default_name: optional(row, 11),
                collation: optional(row, 12),
                sparse: flag(row, 13),
                rowguid: flag(row, 14),
            }
        })
        .collect()
}

fn read_indexes(set: &QueryResultSet) -> Vec<IndexInfo> {
    let mut indexes = BTreeMap::<String, IndexInfo>::new();
    for row in set.rows.iter() {
        indexes
            .entry(text(row, 0))
            .or_insert_with(|| IndexInfo {
                name: text(row, 0),
                kind: text(row, 1),
                unique: flag(row, 2),
                primary: flag(row, 3),
                constraint: flag(row, 3) || flag(row, 4),
                generated: flag(row, 5),
                disabled: flag(row, 6),
                filter: optional(row, 7),
                parts: Vec::new(),
            })
            .parts
            .push(KeyPart {
                column: text(row, 8),
                included: flag(row, 9),
                descending: flag(row, 10),
            });
    }
    indexes.into_values().collect()
}

fn read_foreign_keys(set: &QueryResultSet) -> Vec<ForeignKeySchema> {
    set.rows
        .iter()
        .map(|row| ForeignKeySchema {
            name: text(row, 0),
            column: text(row, 1),
            referenced_table: text(row, 2),
            referenced_schema: None,
            referenced_column: text(row, 3),
            on_update: text(row, 4),
            on_delete: text(row, 5),
        })
        .collect()
}

impl ColumnInfo {
    fn ddl(&self) -> String {
        let column = &self.column;
        let name = quote(&column.name);
        if let Some(computed) = column.extra.strip_prefix("COMPUTED AS ") {
            return format!("{name} AS {computed}");
        }
        let mut ddl = format!("{name} {}", column.data_type);
        if let Some(collation) = &self.collation {
            ddl.push_str(&format!(" COLLATE {collation}"));
        }
        if self.sparse {
            ddl.push_str(" SPARSE");
        }
        if !column.extra.is_empty() {
            ddl.push_str(&format!(" {}", column.extra));
        }
        if self.rowguid {
            ddl.push_str(" ROWGUIDCOL");
        }
        ddl.push_str(if column.nullable {
            " NULL"
        } else {
            " NOT NULL"
        });
        if let Some(value) = &column.default_value {
            if let Some(name) = &self.default_name {
                ddl.push_str(&format!(" CONSTRAINT {}", quote(name)));
            }
            ddl.push_str(&format!(" DEFAULT {value}"));
        }
        ddl
    }
}

impl IndexInfo {
    fn is_rowstore(&self) -> bool {
        matches!(self.kind.as_str(), "CLUSTERED" | "NONCLUSTERED")
    }

    /// Plain ascending keys, so that the name, the columns and uniqueness describe it fully.
    fn is_simple(&self) -> bool {
        self.kind == "NONCLUSTERED"
            && !self.constraint
            && !self.disabled
            && self.filter.is_none()
            && self
                .parts
                .iter()
                .all(|part| !part.included && !part.descending)
    }

    fn keys(&self) -> String {
        self.parts
            .iter()
            .filter(|part| !part.included)
            .map(|part| {
                let order = if part.descending { "DESC" } else { "ASC" };
                format!("{} {order}", quote(&part.column))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn constraint_ddl(&self) -> String {
        let name = if self.generated {
            String::new()
        } else {
            format!("CONSTRAINT {} ", quote(&self.name))
        };
        let rule = if self.primary {
            "PRIMARY KEY"
        } else {
            "UNIQUE"
        };
        format!("{name}{rule} {} ({})", self.kind, self.keys())
    }

    fn ddl(&self, table: &str) -> String {
        let name = quote(&self.name);
        let columns = |included: bool| {
            self.parts
                .iter()
                .filter(|part| part.included == included)
                .map(|part| quote(&part.column))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let filter = self
            .filter
            .as_ref()
            .map(|filter| format!(" WHERE {filter}"))
            .unwrap_or_default();
        match self.kind.as_str() {
            "CLUSTERED" | "NONCLUSTERED" => {
                let unique = if self.unique { "UNIQUE " } else { "" };
                let included = columns(true);
                let included = if included.is_empty() {
                    included
                } else {
                    format!(" INCLUDE ({included})")
                };
                format!(
                    "CREATE {unique}{} INDEX {name} ON {table} ({}){included}{filter};",
                    self.kind,
                    self.keys()
                )
            }
            "CLUSTERED COLUMNSTORE" => {
                format!("CREATE CLUSTERED COLUMNSTORE INDEX {name} ON {table};")
            }
            "NONCLUSTERED COLUMNSTORE" => format!(
                "CREATE NONCLUSTERED COLUMNSTORE INDEX {name} ON {table} ({}){filter};",
                columns(true)
            ),
            kind => format!(
                "-- {}",
                tf!(
                    "未包含索引 {name}（{kind}），请手动创建",
                    "Index {name} ({kind}) is not included. Create it manually"
                )
                .replace(['\r', '\n'], " ")
            ),
        }
    }
}

impl TableInfo {
    fn target(&self) -> String {
        format!("{}.{}", quote(&self.schema), quote(&self.name))
    }

    fn comment_ddl(&self, comment: &str, column: Option<&str>) -> String {
        let column = column
            .map(|name| format!(", @level2type = N'COLUMN', @level2name = {}", literal(name)))
            .unwrap_or_default();
        format!(
            "EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = {}, @level0type \
             = N'SCHEMA', @level0name = {}, @level1type = N'TABLE', @level1name = {}{column};",
            literal(comment),
            literal(&self.schema),
            literal(&self.name)
        )
    }

    fn foreign_key_ddl(&self) -> Vec<String> {
        let mut keys = BTreeMap::<&str, Vec<&ForeignKeySchema>>::new();
        for part in &self.foreign_keys {
            keys.entry(&part.name).or_default().push(part);
        }
        keys.into_iter()
            .filter_map(|(name, parts)| {
                let first = parts.first()?;
                let (schema, table) = split_name(&first.referenced_table);
                let list = |column: fn(&ForeignKeySchema) -> &str| {
                    parts
                        .iter()
                        .map(|part| quote(column(part)))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                Some(format!(
                    "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({}) ON UPDATE {} ON DELETE \
                     {}",
                    quote(name),
                    list(|part| &part.column),
                    quote(schema),
                    quote(table),
                    list(|part| &part.referenced_column),
                    first.on_update.replace('_', " "),
                    first.on_delete.replace('_', " ")
                ))
            })
            .collect()
    }

    fn check_ddl(check: &CheckInfo) -> String {
        let name = check
            .name
            .as_ref()
            .map(|name| format!("CONSTRAINT {} ", quote(name)))
            .unwrap_or_default();
        format!("{name}CHECK {}", check.definition)
    }

    fn ddl(&self, foreign_keys: bool) -> String {
        let target = self.target();
        let mut parts = self.columns.iter().map(ColumnInfo::ddl).collect::<Vec<_>>();
        parts.extend(
            self.indexes
                .iter()
                .filter(|index| index.constraint)
                .map(IndexInfo::constraint_ddl),
        );
        // Existing rows can violate an untrusted constraint, so a dump adds it after the data.
        parts.extend(
            self.checks
                .iter()
                .filter(|check| foreign_keys || check.trusted)
                .map(Self::check_ddl),
        );
        if foreign_keys {
            parts.extend(self.foreign_key_ddl());
        }
        let mut statements = vec![format!(
            "CREATE TABLE {target} (\n    {}\n);",
            parts.join(",\n    ")
        )];
        statements.extend(
            self.indexes
                .iter()
                .filter(|index| !index.constraint)
                .map(|index| index.ddl(&target)),
        );
        statements.extend(
            self.comment
                .iter()
                .map(|comment| self.comment_ddl(comment, None)),
        );
        statements.extend(self.columns.iter().filter_map(|info| {
            let comment = info.column.comment.as_deref()?;
            Some(self.comment_ddl(comment, Some(&info.column.name)))
        }));
        statements.join("\n")
    }

    fn describe(&self, ddl: String) -> TableSchema {
        TableSchema {
            name: format!("{}.{}", self.schema, self.name),
            columns: self
                .columns
                .iter()
                .map(|info| info.column.clone())
                .collect(),
            indexes: self
                .indexes
                .iter()
                .filter(|index| !index.primary)
                .map(|index| IndexSchema {
                    name: index.name.clone(),
                    columns: index
                        .parts
                        .iter()
                        .filter(|part| !part.included || !index.is_rowstore())
                        .map(|part| part.column.clone())
                        .collect(),
                    unique: index.unique,
                    index_type: index.kind.clone(),
                    simple: index.is_simple(),
                    partial: index.filter.is_some(),
                })
                .collect(),
            foreign_keys: self.foreign_keys.clone(),
            ddl,
        }
    }

    pub(super) fn schema(&self) -> TableSchema {
        self.describe(self.ddl(true))
    }

    /// Leaves out what depends on other tables or on the data, and returns it separately.
    pub(super) fn for_dump(&self) -> (TableSchema, Vec<String>) {
        let target = self.target();
        let untrusted = self
            .checks
            .iter()
            .filter(|check| !check.trusted)
            .map(|check| {
                format!(
                    "ALTER TABLE {target} WITH NOCHECK ADD {};",
                    Self::check_ddl(check)
                )
            });
        let after = self
            .foreign_key_ddl()
            .into_iter()
            .map(|key| format!("ALTER TABLE {target} ADD {key};"))
            .chain(untrusted)
            .collect();
        (self.describe(self.ddl(false)), after)
    }
}

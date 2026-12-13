use crate::{
    config::connection::DatabaseKind,
    db::schema::{TableColumn, TableSchema},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct SchemaDiff {
    pub source_schema: String,
    pub target_schema: String,
    pub table: String,
    pub changes: Vec<String>,
    pub sync_sql: String,
}

pub fn compare_table_schemas(
    kind: &DatabaseKind,
    source_schema: &str,
    target_schema: &str,
    source: &TableSchema,
    target: Option<&TableSchema>,
) -> SchemaDiff {
    let mut changes = Vec::new();
    let mut statements = Vec::new();
    let table_sql = qualified_table(kind, target_schema, &source.name);

    let Some(target) = target else {
        changes.push(format!("Table {} is missing", source.name));
        if let Some(ddl) = create_table_for_schema(kind, source, source_schema, target_schema) {
            statements.push(ddl);
        } else {
            changes.push("Could not safely rewrite the source CREATE TABLE statement".into());
        }
        return finish(
            source_schema,
            target_schema,
            &source.name,
            changes,
            statements,
        );
    };

    let source_columns = source
        .columns
        .iter()
        .map(|column| (column.name.as_str(), column))
        .collect::<BTreeMap<_, _>>();
    let target_columns = target
        .columns
        .iter()
        .map(|column| (column.name.as_str(), column))
        .collect::<BTreeMap<_, _>>();

    for column in &source.columns {
        match target_columns.get(column.name.as_str()) {
            None => {
                changes.push(format!("Column {} is missing", column.name));
                statements.push(format!(
                    "ALTER TABLE {table_sql} ADD COLUMN {};",
                    column_definition(kind, column, false)
                ));
                if column.primary_key {
                    changes.push(format!(
                        "Column {} is part of the source primary key; key changes need manual review",
                        column.name
                    ));
                }
            }
            Some(target_column) => compare_column(
                kind,
                &table_sql,
                column,
                target_column,
                &mut changes,
                &mut statements,
            ),
        }
    }
    for column in &target.columns {
        if !source_columns.contains_key(column.name.as_str()) {
            changes.push(format!(
                "Target-only column {} is retained; no data-destructive DROP was generated",
                column.name
            ));
        }
    }

    let source_indexes = source
        .indexes
        .iter()
        .map(|index| (index.name.as_str(), index))
        .collect::<BTreeMap<_, _>>();
    let target_indexes = target
        .indexes
        .iter()
        .map(|index| (index.name.as_str(), index))
        .collect::<BTreeMap<_, _>>();
    for index in &source.indexes {
        match target_indexes.get(index.name.as_str()) {
            None => {
                changes.push(format!("Index {} is missing", index.name));
                let normalized_method = index.index_type.to_ascii_lowercase();
                let Some(method) = index_method(kind, &normalized_method) else {
                    changes.push(format!(
                        "Index {} uses unsupported {} semantics and needs a manual CREATE statement",
                        index.name, index.index_type
                    ));
                    continue;
                };
                statements.push(create_index_sql(kind, &table_sql, index, method));
            }
            Some(target_index)
                if index.columns != target_index.columns
                    || index.unique != target_index.unique
                    || !index
                        .index_type
                        .eq_ignore_ascii_case(&target_index.index_type) =>
            {
                changes.push(format!(
                    "Index {} differs (source: {} {}; target: {} {})",
                    index.name,
                    if index.unique { "UNIQUE" } else { "INDEX" },
                    index.columns.join(", "),
                    if target_index.unique {
                        "UNIQUE"
                    } else {
                        "INDEX"
                    },
                    target_index.columns.join(", ")
                ));
                let method = index_method(kind, &index.index_type.to_ascii_lowercase());
                if let Some(method) = method {
                    let index_name = quote_identifier(kind, &index.name);
                    let drop = match kind {
                        DatabaseKind::Mysql => {
                            format!("DROP INDEX {index_name} ON {table_sql};")
                        }
                        _ => format!(
                            "DROP INDEX {}.{};",
                            quote_identifier(kind, target_schema),
                            index_name
                        ),
                    };
                    statements.push(drop);
                    statements.push(create_index_sql(kind, &table_sql, index, method));
                } else {
                    changes.push(format!(
                        "Index {} uses unsupported {} semantics; review its replacement manually",
                        index.name, index.index_type
                    ));
                }
            }
            Some(_) => {}
        }
    }
    for index in &target.indexes {
        if !source_indexes.contains_key(index.name.as_str()) {
            changes.push(format!(
                "Target-only index {} is retained; no DROP was generated",
                index.name
            ));
        }
    }

    let source_foreign_keys = source
        .foreign_keys
        .iter()
        .map(|key| (key.name.as_str(), key))
        .collect::<BTreeMap<_, _>>();
    let target_foreign_keys = target
        .foreign_keys
        .iter()
        .map(|key| (key.name.as_str(), key))
        .collect::<BTreeMap<_, _>>();
    for key in &source.foreign_keys {
        match target_foreign_keys.get(key.name.as_str()) {
            None => {
                changes.push(format!(
                    "Foreign key {} is missing ({} → {}.{}); generated an ADD CONSTRAINT statement",
                    key.name, key.column, key.referenced_table, key.referenced_column
                ));
                if let (Some(on_update), Some(on_delete)) = (
                    referential_action(&key.on_update),
                    referential_action(&key.on_delete),
                ) {
                    let referenced_schema = key
                        .referenced_schema
                        .as_deref()
                        .map(|schema| {
                            if schema == source_schema {
                                target_schema
                            } else {
                                schema
                            }
                        })
                        .unwrap_or(target_schema);
                    let referenced_table =
                        qualified_table(kind, referenced_schema, &key.referenced_table);
                    statements.push(format!(
                        "ALTER TABLE {table_sql} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {referenced_table} ({}) ON UPDATE {on_update} ON DELETE {on_delete};",
                        quote_identifier(kind, &key.name),
                        quote_identifier(kind, &key.column),
                        quote_identifier(kind, &key.referenced_column),
                    ));
                } else {
                    changes.push(format!(
                        "Foreign key {} has an unsupported referential action; review it manually",
                        key.name
                    ));
                }
            }
            Some(target_key)
                if key.column != target_key.column
                    || key.referenced_table != target_key.referenced_table
                    || key.referenced_schema != target_key.referenced_schema
                    || key.referenced_column != target_key.referenced_column
                    || key.on_update != target_key.on_update
                    || key.on_delete != target_key.on_delete =>
            {
                changes.push(format!("Foreign key {} differs", key.name));
            }
            Some(_) => {}
        }
    }
    for key in &target.foreign_keys {
        if !source_foreign_keys.contains_key(key.name.as_str()) {
            changes.push(format!(
                "Target-only foreign key {} is retained; no DROP was generated",
                key.name
            ));
        }
    }

    let source_primary = source
        .columns
        .iter()
        .filter(|column| column.primary_key)
        .map(|column| column.name.as_str())
        .collect::<BTreeSet<_>>();
    let target_primary = target
        .columns
        .iter()
        .filter(|column| column.primary_key)
        .map(|column| column.name.as_str())
        .collect::<BTreeSet<_>>();
    if source_primary != target_primary {
        changes.push("Primary key differs; constraint changes need manual review".into());
    }

    if changes.is_empty() {
        changes.push("Schemas match".into());
    }
    finish(
        source_schema,
        target_schema,
        &source.name,
        changes,
        statements,
    )
}

fn compare_column(
    kind: &DatabaseKind,
    table_sql: &str,
    source: &TableColumn,
    target: &TableColumn,
    changes: &mut Vec<String>,
    statements: &mut Vec<String>,
) {
    let column_sql = quote_identifier(kind, &source.name);
    let type_changed = !source.data_type.eq_ignore_ascii_case(&target.data_type);
    let nullability_changed = source.nullable != target.nullable;
    let default_changed = source.default_value != target.default_value;
    let attributes_changed = source.extra != target.extra || source.comment != target.comment;
    if type_changed {
        changes.push(format!(
            "Column {} type differs ({} → {})",
            source.name, target.data_type, source.data_type
        ));
    }
    if nullability_changed {
        changes.push(format!(
            "Column {} nullability differs (source: {}, target: {})",
            source.name,
            if source.nullable {
                "nullable"
            } else {
                "not null"
            },
            if target.nullable {
                "nullable"
            } else {
                "not null"
            }
        ));
    }
    if default_changed {
        changes.push(format!(
            "Column {} default differs (source: {}; target: {})",
            source.name,
            source.default_value.as_deref().unwrap_or("none"),
            target.default_value.as_deref().unwrap_or("none")
        ));
    }
    if *kind == DatabaseKind::Mysql
        && (type_changed || nullability_changed || default_changed || attributes_changed)
    {
        statements.push(format!(
            "ALTER TABLE {table_sql} MODIFY COLUMN {};",
            column_definition(kind, source, false)
        ));
    } else if *kind == DatabaseKind::Postgres {
        if type_changed {
            statements.push(format!(
                "ALTER TABLE {table_sql} ALTER COLUMN {column_sql} TYPE {};",
                source.data_type
            ));
        }
        if nullability_changed {
            statements.push(format!(
                "ALTER TABLE {table_sql} ALTER COLUMN {column_sql} {};",
                if source.nullable {
                    "DROP NOT NULL"
                } else {
                    "SET NOT NULL"
                }
            ));
        }
        if default_changed {
            statements.push(match &source.default_value {
                Some(default) => format!(
                    "ALTER TABLE {table_sql} ALTER COLUMN {column_sql} SET DEFAULT {default};"
                ),
                None => format!("ALTER TABLE {table_sql} ALTER COLUMN {column_sql} DROP DEFAULT;"),
            });
        }
    }
    if source.primary_key != target.primary_key {
        changes.push(format!(
            "Column {} primary-key membership differs; constraint changes need manual review",
            source.name
        ));
    }
    if source.extra != target.extra {
        changes.push(format!("Column {} extra attributes differ", source.name));
    }
    if source.comment != target.comment {
        changes.push(format!("Column {} comment differs", source.name));
    }
}

fn column_definition(
    kind: &DatabaseKind,
    column: &TableColumn,
    include_primary_key: bool,
) -> String {
    let mut definition = format!(
        "{} {}{}{}{}",
        quote_identifier(kind, &column.name),
        column.data_type,
        if column.nullable { "" } else { " NOT NULL" },
        column
            .default_value
            .as_deref()
            .map(|value| format!(" DEFAULT {value}"))
            .unwrap_or_default(),
        if include_primary_key && column.primary_key {
            " PRIMARY KEY"
        } else {
            ""
        }
    );
    if *kind == DatabaseKind::Mysql {
        if !column.extra.is_empty() && !column.extra.eq_ignore_ascii_case("DEFAULT_GENERATED") {
            definition.push(' ');
            definition.push_str(&column.extra);
        }
        let comment = column.comment.as_deref().unwrap_or("").replace('\'', "''");
        definition.push_str(&format!(" COMMENT '{comment}'"));
    }
    definition
}

fn create_table_for_schema(
    kind: &DatabaseKind,
    source: &TableSchema,
    source_schema: &str,
    target_schema: &str,
) -> Option<String> {
    let source_table_sql = qualified_table(kind, source_schema, &source.name);
    let table_sql = qualified_table(kind, target_schema, &source.name);
    let mut ddl = source.ddl.replace(&source_table_sql, &table_sql);
    for key in &source.foreign_keys {
        if key.referenced_schema.as_deref() == Some(source_schema) {
            let from = format!(
                "REFERENCES {}",
                qualified_table(kind, source_schema, &key.referenced_table)
            );
            let to = format!(
                "REFERENCES {}",
                qualified_table(kind, target_schema, &key.referenced_table)
            );
            ddl = ddl.replace(&from, &to);
        }
    }
    let create = ddl.find("CREATE TABLE ")?;
    let open = ddl[create..].find('(')? + create;
    Some(format!(
        "{}-- Source schema: {source_schema}; sync target: {target_schema}\nCREATE TABLE IF NOT EXISTS {} {}",
        &ddl[..create],
        table_sql,
        &ddl[open..]
    ))
}

fn qualified_table(kind: &DatabaseKind, schema: &str, table: &str) -> String {
    format!(
        "{}.{}",
        quote_identifier(kind, schema),
        quote_identifier(kind, table)
    )
}

fn quote_identifier(kind: &DatabaseKind, identifier: &str) -> String {
    match kind {
        DatabaseKind::Mysql => format!("`{}`", identifier.replace('`', "``")),
        _ => format!("\"{}\"", identifier.replace('"', "\"\"")),
    }
}

fn referential_action(action: &str) -> Option<&'static str> {
    match action.trim().to_ascii_uppercase().as_str() {
        "NO ACTION" => Some("NO ACTION"),
        "RESTRICT" => Some("RESTRICT"),
        "CASCADE" => Some("CASCADE"),
        "SET NULL" => Some("SET NULL"),
        "SET DEFAULT" => Some("SET DEFAULT"),
        _ => None,
    }
}

fn index_method(kind: &DatabaseKind, method: &str) -> Option<&'static str> {
    match kind {
        DatabaseKind::Mysql => match method {
            "btree" => Some(""),
            "hash" => Some(" USING HASH"),
            _ => None,
        },
        DatabaseKind::Postgres => match method {
            "btree" => Some(""),
            "hash" => Some(" USING hash"),
            "gin" => Some(" USING gin"),
            "gist" => Some(" USING gist"),
            "brin" => Some(" USING brin"),
            "spgist" => Some(" USING spgist"),
            _ => None,
        },
        DatabaseKind::Sqlite
        | DatabaseKind::Clickhouse
        | DatabaseKind::Redis
        | DatabaseKind::SqlServer
        | DatabaseKind::MongoDb => None,
    }
}

fn create_index_sql(
    kind: &DatabaseKind,
    table_sql: &str,
    index: &crate::db::schema::IndexSchema,
    method_clause: &str,
) -> String {
    let unique = if index.unique { "UNIQUE " } else { "" };
    let columns = index
        .columns
        .iter()
        .map(|column| quote_identifier(kind, column))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "CREATE {unique}INDEX {}{method_clause} ON {table_sql} ({columns});",
        quote_identifier(kind, &index.name),
    )
}

fn finish(
    source_schema: &str,
    target_schema: &str,
    table: &str,
    changes: Vec<String>,
    statements: Vec<String>,
) -> SchemaDiff {
    SchemaDiff {
        source_schema: source_schema.to_owned(),
        target_schema: target_schema.to_owned(),
        table: table.to_owned(),
        changes,
        sync_sql: statements.join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::{ForeignKeySchema, IndexSchema};

    fn column(name: &str, data_type: &str, primary_key: bool) -> TableColumn {
        TableColumn {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            default_value: None,
            primary_key,
            extra: String::new(),
            comment: None,
        }
    }

    fn table(name: &str) -> TableSchema {
        TableSchema {
            name: name.into(),
            columns: vec![column("id", "INTEGER", true)],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            ddl: format!("CREATE TABLE `{name}` (`id` INTEGER PRIMARY KEY);"),
        }
    }

    #[test]
    fn postgres_diff_generates_safe_column_and_index_changes() {
        let source = TableSchema {
            columns: vec![
                column("id", "BIGINT", true),
                column("display\"name", "TEXT", false),
            ],
            indexes: vec![IndexSchema {
                name: "idx_users_display".into(),
                columns: vec!["display\"name".into()],
                unique: true,
                index_type: "btree".into(),
            }],
            ..table("users")
        };
        let target = table("users");
        let diff = compare_table_schemas(
            &DatabaseKind::Postgres,
            "public",
            "archive",
            &source,
            Some(&target),
        );

        assert!(
            diff.sync_sql
                .contains("ALTER TABLE \"archive\".\"users\" ALTER COLUMN \"id\" TYPE BIGINT;")
        );
        assert!(
            diff.sync_sql
                .contains("ALTER TABLE \"archive\".\"users\" ADD COLUMN \"display\"\"name\" TEXT;")
        );
        assert!(diff.sync_sql.contains("CREATE UNIQUE INDEX \"idx_users_display\" ON \"archive\".\"users\" (\"display\"\"name\");"));
        assert!(!diff.sync_sql.contains("DROP COLUMN"));
    }

    #[test]
    fn missing_foreign_key_remaps_source_schema_to_target_schema() {
        let mut source = table("orders");
        source.foreign_keys.push(ForeignKeySchema {
            name: "fk_orders_user".into(),
            column: "user_id".into(),
            referenced_table: "users".into(),
            referenced_schema: Some("public".into()),
            referenced_column: "id".into(),
            on_update: "CASCADE".into(),
            on_delete: "NO ACTION".into(),
        });
        let diff = compare_table_schemas(
            &DatabaseKind::Postgres,
            "public",
            "archive",
            &source,
            Some(&table("orders")),
        );

        assert!(diff.sync_sql.contains("REFERENCES \"archive\".\"users\""));
        assert!(
            diff.sync_sql
                .contains("ON UPDATE CASCADE ON DELETE NO ACTION")
        );
    }

    #[test]
    fn target_only_columns_and_indexes_are_retained() {
        let source = table("users");
        let mut target = table("users");
        target.columns.push(column("local_note", "TEXT", false));
        target.indexes.push(IndexSchema {
            name: "idx_local".into(),
            columns: vec!["local_note".into()],
            unique: false,
            index_type: "btree".into(),
        });

        let diff = compare_table_schemas(
            &DatabaseKind::Postgres,
            "public",
            "archive",
            &source,
            Some(&target),
        );
        assert!(
            diff.changes
                .iter()
                .any(|change| change.contains("Target-only column local_note is retained"))
        );
        assert!(
            diff.changes
                .iter()
                .any(|change| change.contains("Target-only index idx_local is retained"))
        );
        assert!(diff.sync_sql.is_empty());
    }
}

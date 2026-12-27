//! Tables of SQLite. Most changes copy the table, because `ALTER TABLE` can do little.
use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};

use super::dialect::RULES as SQL;
use crate::{
    db::{
        ddl::{
            ColumnChange,
            FieldAction::{Rename, SetDefault, Type},
            TableDraft, drop_column_sql, foreign_key_sql,
        },
        schema::{ForeignKeySchema, TableSchema},
    },
    engine::{
        ColumnTarget, DesignRules, DropIndex, ForeignKeyActions, ForeignKeyRules, TableDesign,
        Wanted,
    },
    i18n::tr,
};

pub(super) struct Design;

static RULES: DesignRules = DesignRules {
    changes: &[Rename, Type, SetDefault],
    identity: None,
    default_first: false,
    inline_comments: false,
    new_table_options: &[],
    table_options: &[],
    time_defaults: &[],
    add_column: "ADD COLUMN",
    drop_foreign_key: "DROP CONSTRAINT",
    drop_check: "DROP CONSTRAINT",
    drop_index: DropIndex::ByName,
    index_schema: Some("main"),
    has_keys: true,
    adds_keys: false,
    foreign_key_actions: ForeignKeyActions::All,
    foreign_key_rules: ForeignKeyRules::STANDARD,
    alters_columns: false,
    reuses_ddl: true,
    index_methods: &[],
    missing_defaults: &[],
    key_type: "INTEGER",
    indexes_foreign_keys: false,
    clear_table: "DELETE FROM",
    text_type: "TEXT",
    types: &[
        "INTEGER",
        "TEXT",
        "REAL",
        "BLOB",
        "NUMERIC",
        "DATE",
        "DATETIME",
        "DECIMAL(10,2)",
        "BOOLEAN",
    ],
};

impl TableDesign for Design {
    fn rules(&self) -> &'static DesignRules {
        &RULES
    }

    fn change(&self, target: &ColumnTarget<'_>, change: &ColumnChange) -> Result<String> {
        let table = target.table;
        let field = SQL.quote(&target.column.name);
        Ok(match change {
            ColumnChange::Rename { new_name, .. } => {
                format!(
                    "ALTER TABLE {table} RENAME COLUMN {field} TO {};",
                    SQL.quote(new_name)
                )
            }
            // The statement only validates the change. `rebuild` writes the script that runs.
            ColumnChange::Type { data_type, .. } => {
                format!("-- rebuild: alter column {field} TYPE {data_type};")
            }
            ColumnChange::Nullable { nullable, .. } => format!(
                "-- rebuild: alter column {field} {};",
                if *nullable { "NULL" } else { "NOT NULL" }
            ),
            ColumnChange::Default {
                value: Some(value), ..
            } => format!("-- rebuild: alter column {field} SET DEFAULT {value};"),
            ColumnChange::Default { value: None, .. } => {
                format!("-- rebuild: alter column {field} DROP DEFAULT;")
            }
            ColumnChange::Comment { .. } => bail!(tr("该数据库不支持此字段操作")),
        })
    }

    fn drop_column(&self, target: &ColumnTarget<'_>) -> Vec<String> {
        vec![drop_column_sql(&SQL, target)]
    }

    fn rebuild(
        &self,
        draft: &TableDraft,
        table: &str,
        schema: &TableSchema,
    ) -> Option<Result<String>> {
        requires_rebuild(draft).then(|| rebuild(draft, table, schema))
    }

    fn model_identity(&self, data_type: &str, primary: bool) -> Option<&'static str> {
        (primary && data_type.eq_ignore_ascii_case("INTEGER")).then_some("")
    }

    fn conform(
        &self,
        _target: &ColumnTarget<'_>,
        _wanted: &mut Wanted<'_>,
    ) -> Result<Option<String>> {
        Ok(None)
    }
}

fn requires_rebuild(draft: &TableDraft) -> bool {
    draft
        .changes
        .iter()
        .any(|c| !matches!(c, ColumnChange::Rename { .. }))
        || !draft.foreign_keys.is_empty()
        || !draft.drop_foreign_keys.is_empty()
        || !draft.checks.is_empty()
        || !draft.drop_checks.is_empty()
        || draft
            .columns
            .iter()
            .any(|(_, def)| def.contains("PRIMARY KEY") || def.contains("UNIQUE"))
}

fn rebuild(draft: &TableDraft, table: &str, schema: &TableSchema) -> Result<String> {
    ensure!(schema.name == table, tr("表结构与所选表不符，请刷新后重试"));
    let q = |n: &str| SQL.quote(n);
    let temp_name = format!("__tabula_rebuild_{table}");
    let target = format!("main.{}", q(table));
    let temp = format!("main.{}", q(&temp_name));

    let mut col_defs = Vec::new();
    let mut insert_cols = Vec::new();
    let mut select_cols = Vec::new();
    let mut pk_cols = Vec::new();

    for col in &schema.columns {
        if draft.drop_columns.contains(&col.name) {
            continue;
        }
        let mut final_name = col.name.clone();
        let mut data_type = col.data_type.clone();
        let mut nullable = col.nullable;
        let mut default_value = col.default_value.clone();
        for change in &draft.changes {
            match change {
                ColumnChange::Rename { old_name, new_name } if old_name == &col.name => {
                    final_name = new_name.clone();
                }
                ColumnChange::Type { name, data_type: t } if name == &col.name => {
                    data_type = t.clone();
                }
                ColumnChange::Nullable { name, nullable: n } if name == &col.name => {
                    nullable = *n;
                }
                ColumnChange::Default { name, value } if name == &col.name => {
                    default_value = value.clone();
                }
                _ => {}
            }
        }
        let mut def = format!("{} {data_type}", q(&final_name));
        if !nullable {
            def.push_str(" NOT NULL");
        }
        if let Some(d) = default_value.filter(|s| !s.is_empty()) {
            def.push_str(" DEFAULT ");
            def.push_str(&d);
        }
        if col.primary_key {
            pk_cols.push(final_name.clone());
        }
        col_defs.push(format!("  {def}"));
        insert_cols.push(q(&final_name));
        select_cols.push(q(&col.name));
    }

    for (name, def) in &draft.columns {
        col_defs.push(format!("  {} {def}", q(name)));
    }
    if pk_cols.len() == 1 {
        if let Some(first) = col_defs
            .iter_mut()
            .find(|line| line.trim_start().starts_with(&q(&pk_cols[0])))
        {
            first.push_str(" PRIMARY KEY");
        }
    } else if pk_cols.len() > 1 {
        let pk_list = pk_cols.iter().map(|c| q(c)).collect::<Vec<_>>().join(", ");
        col_defs.push(format!("  PRIMARY KEY ({pk_list})"));
    }

    // Preserve existing non-dropped foreign keys grouped by constraint name.
    let mut grouped_fks: BTreeMap<String, Vec<&ForeignKeySchema>> = BTreeMap::new();
    for fk in &schema.foreign_keys {
        if !draft.drop_foreign_keys.contains(&fk.name) {
            grouped_fks.entry(fk.name.clone()).or_default().push(fk);
        }
    }
    for (fk_name, parts) in grouped_fks {
        let src_cols: Vec<String> = parts.iter().map(|p| q(&p.column)).collect();
        let dst_cols: Vec<String> = parts.iter().map(|p| q(&p.referenced_column)).collect();
        let first = parts[0];
        col_defs.push(format!(
            "  CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON UPDATE {} ON DELETE {}",
            q(&fk_name),
            src_cols.join(", "),
            q(&first.referenced_table),
            dst_cols.join(", "),
            first.on_update,
            first.on_delete
        ));
    }
    for fk in &draft.foreign_keys {
        col_defs.push(format!("  {}", foreign_key_sql(&SQL, &RULES, fk)));
    }
    for check in &draft.checks {
        col_defs.push(format!(
            "  CONSTRAINT {} CHECK ({})",
            q(&check.name),
            check.expression
        ));
    }

    let mut stmts = vec![
        "PRAGMA foreign_keys = OFF;".to_owned(),
        format!("CREATE TABLE {temp} (\n{}\n);", col_defs.join(",\n")),
        format!(
            "INSERT INTO {temp} ({}) SELECT {} FROM {target};",
            insert_cols.join(", "),
            select_cols.join(", ")
        ),
        format!("DROP TABLE {target};"),
        format!("ALTER TABLE {temp} RENAME TO {};", q(table)),
    ];

    for idx in &schema.indexes {
        if draft.drop_indexes.contains(&idx.name)
            || idx.name.starts_with("sqlite_autoindex_")
            || !idx.simple
        {
            continue;
        }
        let mapped_cols: Vec<String> = idx
            .columns
            .iter()
            .filter_map(|c| {
                if draft.drop_columns.contains(c) {
                    return None;
                }
                let renamed = draft
                    .changes
                    .iter()
                    .find_map(|ch| match ch {
                        ColumnChange::Rename { old_name, new_name } if old_name == c => {
                            Some(new_name.as_str())
                        }
                        _ => None,
                    })
                    .unwrap_or(c.as_str());
                Some(q(renamed))
            })
            .collect();
        if !mapped_cols.is_empty() {
            let prefix = if idx.unique { "UNIQUE " } else { "" };
            stmts.push(format!(
                "CREATE {prefix}INDEX main.{} ON {} ({});",
                q(&idx.name),
                q(table),
                mapped_cols.join(", ")
            ));
        }
    }
    for (name, columns, unique) in &draft.indexes {
        let prefix = if *unique { "UNIQUE " } else { "" };
        let cols = columns.iter().map(|c| q(c)).collect::<Vec<_>>().join(", ");
        stmts.push(format!(
            "CREATE {prefix}INDEX main.{} ON {} ({cols});",
            q(name),
            q(table)
        ));
    }
    stmts.push("PRAGMA foreign_keys = ON;".to_owned());
    Ok(stmts.join("\n"))
}

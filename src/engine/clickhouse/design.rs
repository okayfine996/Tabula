//! Tables of ClickHouse.
use anyhow::{Result, bail};

use super::dialect::RULES as SQL;
use crate::{
    db::ddl::{
        ColumnChange,
        FieldAction::{Comment, Rename},
        TableOptions, drop_column_sql,
    },
    engine::{
        ColumnTarget, DesignRules, DropIndex, ForeignKeyActions, ForeignKeyRules, TableDesign,
        Wanted,
    },
    i18n::tr,
};

pub(super) struct Design;

static RULES: DesignRules = DesignRules {
    changes: &[Rename, Comment],
    identity: None,
    default_first: false,
    inline_comments: true,
    time_defaults: &[],
    add_column: "ADD COLUMN",
    drop_foreign_key: "DROP CONSTRAINT",
    drop_check: "DROP CONSTRAINT",
    drop_index: DropIndex::ByName,
    index_schema: None,
    has_keys: false,
    adds_keys: true,
    foreign_key_actions: ForeignKeyActions::All,
    foreign_key_rules: ForeignKeyRules::STANDARD,
    alters_columns: true,
    reuses_ddl: false,
    index_methods: &[],
    missing_defaults: &[],
    key_type: "Int64",
    indexes_foreign_keys: false,
    clear_table: "TRUNCATE TABLE",
    text_type: "String",
    types: &[
        "Int32",
        "UInt64",
        "Float64",
        "String",
        "Date",
        "DateTime",
        "Decimal(10,2)",
        "Bool",
        "UUID",
    ],
};

impl TableDesign for Design {
    fn rules(&self) -> &'static DesignRules {
        &RULES
    }

    fn change(&self, target: &ColumnTarget<'_>, change: &ColumnChange) -> Result<String> {
        let table = target.table;
        let field = SQL.quote(&target.column.name);
        let clause = match change {
            ColumnChange::Rename { new_name, .. } => {
                format!("RENAME COLUMN {field} TO {}", SQL.quote(new_name))
            }
            ColumnChange::Comment { text, .. } => {
                format!("COMMENT COLUMN {field} {}", SQL.string(text))
            }
            ColumnChange::Type { .. }
            | ColumnChange::Nullable { .. }
            | ColumnChange::Default { .. } => bail!(tr("该数据库不支持此字段操作")),
        };
        Ok(format!("ALTER TABLE {table} {clause};"))
    }

    fn required_type<'a>(&self, data_type: &'a str) -> &'a str {
        data_type
            .trim()
            .strip_prefix("Nullable(")
            .and_then(|inner| inner.strip_suffix(')'))
            .unwrap_or(data_type)
    }

    fn drop_column(&self, target: &ColumnTarget<'_>) -> Vec<String> {
        vec![drop_column_sql(&SQL, target)]
    }

    fn table_clause(&self, options: &TableOptions) -> String {
        let engine = options
            .engine
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("MergeTree");
        format!(" ENGINE = {engine} ORDER BY tuple()")
    }

    fn conform(
        &self,
        _target: &ColumnTarget<'_>,
        _wanted: &mut Wanted<'_>,
    ) -> Result<Option<String>> {
        Ok(None)
    }
}

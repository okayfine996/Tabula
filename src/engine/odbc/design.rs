//! Tables of an unknown data source. Only standard statements are written.
use anyhow::{Result, bail};

use super::dialect::RULES as SQL;
use crate::{
    db::ddl::{ColumnChange, drop_column_sql},
    engine::{
        ColumnTarget, DesignRules, DropIndex, ForeignKeyActions, ForeignKeyRules, TableDesign,
        Wanted,
    },
    i18n::tf,
};

pub(super) struct Design;

static RULES: DesignRules = DesignRules {
    changes: &[],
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
    index_schema: None,
    has_keys: true,
    adds_keys: true,
    foreign_key_actions: ForeignKeyActions::All,
    foreign_key_rules: ForeignKeyRules::STANDARD,
    alters_columns: true,
    reuses_ddl: false,
    index_methods: &[],
    missing_defaults: &[],
    key_type: "INTEGER",
    indexes_foreign_keys: false,
    clear_table: "TRUNCATE TABLE",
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

    fn change(&self, _target: &ColumnTarget<'_>, change: &ColumnChange) -> Result<String> {
        bail!(tf!(
            "该数据源不支持修改字段 {}",
            "This data source cannot change column {}",
            change.original_name()
        ))
    }

    fn drop_column(&self, target: &ColumnTarget<'_>) -> Vec<String> {
        vec![drop_column_sql(&SQL, target)]
    }

    fn conform(
        &self,
        _target: &ColumnTarget<'_>,
        _wanted: &mut Wanted<'_>,
    ) -> Result<Option<String>> {
        Ok(None)
    }
}

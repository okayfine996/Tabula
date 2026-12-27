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
        TableOption, Wanted,
    },
    i18n::tr,
};

pub(super) struct Design;

static RULES: DesignRules = DesignRules {
    changes: &[Rename, Comment],
    identity: None,
    default_first: false,
    inline_comments: true,
    new_table_options: &[TableOption::Engine("MergeTree ORDER BY id")],
    table_options: &[],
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
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("MergeTree");
        let words = engine
            .to_ascii_uppercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        // Only this family sorts its rows, and it refuses a table without a sorting key.
        let unsorted = words.contains("MERGETREE")
            && !words.contains("ORDER BY")
            && !words.contains("PRIMARY KEY");
        let key = if unsorted { " ORDER BY tuple()" } else { "" };
        format!(" ENGINE = {engine}{key}")
    }

    fn options_note(&self) -> Option<&'static str> {
        Some(tr("留空时使用没有排序键的 \
                 MergeTree，数据多了查询会变慢，建好后也不易更改。\
                 排序键可以写在引擎后面，例如 MergeTree ORDER BY id。"))
    }

    fn copies_keys(&self) -> bool {
        true
    }

    /// `AS SELECT` would leave out the engine and the sorting key, and the server refuses that.
    fn duplicate(&self, source: &str, target: &str, with_data: bool) -> String {
        let create = format!("CREATE TABLE {target} AS {source};");
        if with_data {
            format!("{create}\nINSERT INTO {target} SELECT * FROM {source};")
        } else {
            create
        }
    }

    fn conform(
        &self,
        _target: &ColumnTarget<'_>,
        _wanted: &mut Wanted<'_>,
    ) -> Result<Option<String>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_add_a_sorting_key_only_where_one_is_missing() {
        for (engine, expected) in [
            (None, " ENGINE = MergeTree ORDER BY tuple()"),
            (Some("  "), " ENGINE = MergeTree ORDER BY tuple()"),
            (
                Some("SummingMergeTree"),
                " ENGINE = SummingMergeTree ORDER BY tuple()",
            ),
            (
                Some("MergeTree order  by id"),
                " ENGINE = MergeTree order  by id",
            ),
            (
                Some("ReplacingMergeTree PRIMARY KEY id"),
                " ENGINE = ReplacingMergeTree PRIMARY KEY id",
            ),
            (Some("Memory"), " ENGINE = Memory"),
        ] {
            let options = TableOptions {
                engine: engine.map(str::to_owned),
                ..TableOptions::default()
            };
            assert_eq!(Design.table_clause(&options), expected);
        }
    }

    #[test]
    fn test_should_keep_the_engine_in_a_copy() {
        assert_eq!(Design.duplicate("a", "b", false), "CREATE TABLE b AS a;");
        assert_eq!(
            Design.duplicate("a", "b", true),
            "CREATE TABLE b AS a;\nINSERT INTO b SELECT * FROM a;"
        );
    }
}

//! Rows of SQLite. A declared type does not limit a value, except that numbers can lose digits.
use super::dialect::RULES as SQL;
use crate::{
    db::{
        schema::{TableColumn, TableSchema},
        value::DbValue,
    },
    engine::{
        ColumnTypes, Conflicts, DataRules, IdentityInsert, ReadRules, TableData, data::literal,
    },
};

pub(super) struct Data;

static RULES: DataRules = DataRules {
    types: ColumnTypes {
        unknown: "TEXT",
        text: "TEXT",
        key_text: "TEXT",
        sized_text: None,
        integer: "INTEGER",
        any_integer: "INTEGER",
        number: None,
        exact: |_, _| None,
        double: "REAL",
        flag: "INTEGER",
        boolean: "BOOLEAN",
        binary: "BLOB",
        json: "TEXT",
        datetime: "DATETIME",
        zoned_datetime: None,
    },
    reads: ReadRules {
        booleans: &["bool", "boolean"],
        binaries: &["blob"],
        json: &[],
        decimals: &["decimal", "numeric"],
        integers: &[
            ("tinyint", 64),
            ("smallint", 64),
            ("mediumint", 64),
            ("int", 64),
            ("integer", 64),
            ("bigint", 64),
        ],
        unsigned: &[],
        unsigned_modifier: false,
        inexact_decimals: true,
        date_has_time: false,
        timestamp_is_zoned: false,
        whole_minutes: &[],
        enforces_types: false,
        fraction_digits: |_| None,
        row_versions: &[],
    },
    table_suffix: "",
    case_sensitive_names: false,
    conflicts: Conflicts::Clause,
    identity: IdentityInsert::Accepted,
    multiple_rows: true,
    streams: true,
    stores_non_finite: false,
    text_holds_nul: true,
    triggers: Some(
        "SELECT sql FROM main.sqlite_master WHERE type='trigger' AND sql IS NOT NULL ORDER BY \
         rowid",
    ),
};

impl TableData for Data {
    fn rules(&self) -> &'static DataRules {
        &RULES
    }

    fn literal(&self, value: &DbValue) -> String {
        literal(value, ["false", "true"], text, |hex| format!("X'{hex}'"))
    }

    fn matches(&self, column: &str, _data_type: &str, value: &DbValue, literal: &str) -> String {
        match value {
            DbValue::Text(_) | DbValue::Json(_) => format!("{column} COLLATE BINARY = {literal}"),
            _ => format!("{column} = {literal}"),
        }
    }

    /// An integer that is the whole primary key is the row number.
    fn assigns(&self, schema: &TableSchema, column: &TableColumn) -> bool {
        column.primary_key
            && column.data_type.eq_ignore_ascii_case("INTEGER")
            && schema.columns.iter().filter(|c| c.primary_key).count() == 1
            && !schema.ddl.to_ascii_uppercase().contains("WITHOUT ROWID")
    }

    fn is_computed(&self, column: &TableColumn) -> bool {
        let extra = column.extra.to_ascii_uppercase();
        extra == "HIDDEN"
            || extra.starts_with("GENERATED VIRTUAL")
            || extra.starts_with("GENERATED STORED")
    }
}

/// A statement ends at the first NUL, so such a text is written as binary data.
fn text(value: &str) -> String {
    if value.contains('\0') {
        let hex = crate::db::value::hex_bytes(value.as_bytes());
        return format!("CAST(X'{hex}' AS TEXT)");
    }
    SQL.string(value)
}

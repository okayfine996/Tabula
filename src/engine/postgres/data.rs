//! Rows of PostgreSQL.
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
        integer: "BIGINT",
        any_integer: "BIGINT",
        number: Some("NUMERIC"),
        exact: |_, _| Some("NUMERIC".into()),
        double: "DOUBLE PRECISION",
        flag: "BOOLEAN",
        boolean: "BOOLEAN",
        binary: "BYTEA",
        json: "JSONB",
        datetime: "TIMESTAMP",
        zoned_datetime: None,
    },
    reads: ReadRules {
        booleans: &["bool", "boolean"],
        binaries: &["bytea"],
        json: &["json", "jsonb"],
        decimals: &["decimal", "numeric"],
        integers: &[
            ("smallint", 16),
            ("int2", 16),
            ("int", 32),
            ("integer", 32),
            ("int4", 32),
            ("bigint", 64),
            ("int8", 64),
            ("serial", 64),
        ],
        unsigned: &[],
        unsigned_modifier: false,
        inexact_decimals: false,
        date_has_time: false,
        timestamp_is_zoned: false,
        whole_minutes: &[],
        enforces_types: true,
        fraction_digits: |_| Some(6),
        row_versions: &[],
    },
    table_suffix: "",
    case_sensitive_names: true,
    conflicts: Conflicts::Clause,
    identity: IdentityInsert::Clause("OVERRIDING SYSTEM VALUE"),
    multiple_rows: true,
    streams: true,
    stores_non_finite: true,
    text_holds_nul: false,
    triggers: None,
};

impl TableData for Data {
    fn rules(&self) -> &'static DataRules {
        &RULES
    }

    fn literal(&self, value: &DbValue) -> String {
        literal(
            value,
            ["false", "true"],
            |text| SQL.string(text),
            |hex| format!("decode('{hex}', 'hex')"),
        )
    }

    fn matches(&self, column: &str, data_type: &str, value: &DbValue, literal: &str) -> String {
        let is_text = ReadRules::is(
            &data_type.to_ascii_lowercase(),
            &["json", "text", "varchar", "citext", "character", "name"],
        );
        match value {
            DbValue::Json(_) | DbValue::Text(_) if is_text => {
                format!(r#"{column}::text COLLATE "C" = {literal}"#)
            }
            _ => format!("{column} = {literal}"),
        }
    }

    fn refuses_value(&self, column: &TableColumn) -> bool {
        column
            .extra
            .to_ascii_lowercase()
            .starts_with("generated always as identity")
    }

    fn assigns(&self, _schema: &TableSchema, column: &TableColumn) -> bool {
        column.extra.ends_with("SERIAL")
    }

    fn is_computed(&self, column: &TableColumn) -> bool {
        let extra = column.extra.to_ascii_uppercase();
        !extra.contains("AS IDENTITY") && extra.starts_with("GENERATED ALWAYS")
    }
}

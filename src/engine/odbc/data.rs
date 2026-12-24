//! Rows for an unknown data source. Only standard literals are written.
use super::dialect::RULES as SQL;
use crate::{
    db::{schema::TableColumn, value::DbValue},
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
        any_integer: "BIGINT",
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
        booleans: &[],
        binaries: &[],
        json: &[],
        decimals: &["decimal", "numeric"],
        integers: &[],
        unsigned: &[],
        unsigned_modifier: false,
        inexact_decimals: false,
        date_has_time: false,
        timestamp_is_zoned: false,
        whole_minutes: &[],
        enforces_types: true,
        fraction_digits: |_| None,
        row_versions: &[],
    },
    table_suffix: "",
    case_sensitive_names: false,
    conflicts: Conflicts::Unsupported,
    identity: IdentityInsert::Accepted,
    multiple_rows: true,
    streams: false,
    stores_non_finite: false,
    text_holds_nul: true,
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
            |hex| format!("X'{hex}'"),
        )
    }

    fn is_computed(&self, _column: &TableColumn) -> bool {
        false
    }
}

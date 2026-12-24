//! Rows of ClickHouse. It has no unique keys, so there are no conflicts to resolve.
use anyhow::{Result, bail};

use super::dialect::RULES as SQL;
use crate::{
    db::{
        schema::{TableColumn, TableSchema},
        value::DbValue,
    },
    engine::{
        ColumnTypes, Conflicts, DataRules, IdentityInsert, ReadRules, TableData, data::literal,
    },
    i18n::tr,
};

pub(super) struct Data;

static RULES: DataRules = DataRules {
    types: ColumnTypes {
        unknown: "Nullable(String)",
        text: "Nullable(String)",
        key_text: "String",
        sized_text: None,
        integer: "Nullable(Int64)",
        any_integer: "Nullable(Int64)",
        number: None,
        exact: |precision, scale| {
            (precision <= 76).then(|| format!("Nullable(Decimal({},{scale}))", precision.max(1)))
        },
        double: "Nullable(Float64)",
        flag: "Nullable(Bool)",
        boolean: "Nullable(Bool)",
        binary: "Nullable(String)",
        json: "Nullable(String)",
        datetime: "Nullable(DateTime64(6))",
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
    table_suffix: " ENGINE = MergeTree ORDER BY tuple()",
    case_sensitive_names: true,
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

    fn is_computed(&self, column: &TableColumn) -> bool {
        let extra = column.extra.to_ascii_uppercase();
        extra.contains("MATERIALIZED") || extra == "ALIAS"
    }

    fn empty_row(&self, _target: &str, _schema: &TableSchema) -> Result<String> {
        bail!(tr("该数据源不能写入只有默认值的行"))
    }
}

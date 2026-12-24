//! Rows of PostgreSQL.
use std::sync::LazyLock;

use regex::Regex;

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

    fn reads_date_time(&self, data_type: &str, value: &str) -> bool {
        static FORM: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
            Regex::new(
                r"^(?:(?<infinite>-?infinity)|(?<date>[0-9]{4,7}-[0-9]{2}-[0-9]{2})?(?: ?(?<time>[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,6})?)(?<zone>[+-][0-9]{2}(?::[0-9]{2}){0,2})?)?(?<era> BC)?)$",
            )
        });
        let Some(form) = FORM.as_ref().ok().and_then(|form| form.captures(value)) else {
            return false;
        };
        let has = |part| form.name(part).is_some();
        let zone_fits = has("zone") == data_type.contains("with time zone");
        if data_type.starts_with("timestamp") {
            has("infinite") || has("date") && has("time") && zone_fits
        } else if data_type.starts_with("time") {
            has("time") && !has("date") && !has("era") && zone_fits
        } else {
            has("infinite") || has("date") && !has("time")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_read_the_dates_and_times_that_the_server_writes() {
        let zoned = "timestamp with time zone";
        for (data_type, value, expected) in [
            (zoned, "2024-02-29 08:09:10.123456+00", true),
            (zoned, "0044-03-15 00:00:00-07:52:58 BC", true),
            (zoned, "infinity", true),
            (zoned, "2024-02-29 08:09:10", false),
            ("timestamp without time zone", "-infinity", true),
            (
                "timestamp without time zone",
                "2024-02-29 08:09:10+00",
                false,
            ),
            ("time with time zone", "08:09:10+05:30", true),
            ("time with time zone", "infinity", false),
            ("time without time zone", "24:00:00", true),
            ("date", "0044-03-15 BC", true),
            ("date", "2024-02-29 08:09:10", false),
            ("date", "", false),
            ("date", "now()", false),
        ] {
            assert_eq!(
                Data.reads_date_time(data_type, value),
                expected,
                "{data_type}: {value}"
            );
        }
    }
}

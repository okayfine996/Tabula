//! Rows of MySQL and MariaDB.
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;

use crate::{
    db::{
        schema::{TableColumn, TableSchema},
        value::DbValue,
    },
    engine::{
        ColumnTypes, Conflicts, DataRules, IdentityInsert, ReadRules, TableData,
        data::{base_type, declared_size, literal},
    },
};

pub(super) struct Data;

static RULES: DataRules = DataRules {
    types: ColumnTypes {
        unknown: "TEXT",
        text: "LONGTEXT",
        key_text: "VARCHAR(191)",
        sized_text: None,
        integer: "BIGINT",
        any_integer: "BIGINT",
        number: None,
        exact: |precision, scale| {
            (precision <= 65 && scale <= 30)
                .then(|| format!("DECIMAL({},{scale})", precision.max(1)))
        },
        double: "DOUBLE",
        flag: "INTEGER",
        boolean: "BOOLEAN",
        binary: "LONGBLOB",
        json: "JSON",
        datetime: "DATETIME(6)",
        zoned_datetime: None,
    },
    reads: ReadRules {
        booleans: &["bool", "boolean"],
        binaries: &[
            "binary",
            "varbinary",
            "tinyblob",
            "blob",
            "mediumblob",
            "longblob",
        ],
        json: &["json"],
        decimals: &["decimal", "numeric"],
        integers: &[
            ("tinyint", 8),
            ("smallint", 16),
            ("mediumint", 24),
            ("int", 32),
            ("integer", 32),
            ("bigint", 64),
            ("serial", 64),
        ],
        unsigned: &[],
        unsigned_modifier: true,
        inexact_decimals: false,
        date_has_time: false,
        timestamp_is_zoned: true,
        whole_minutes: &[],
        enforces_types: true,
        fraction_digits: |_| Some(0),
        row_versions: &[],
    },
    table_suffix: " ENGINE=InnoDB",
    case_sensitive_names: false,
    conflicts: Conflicts::Verbs {
        ignore: "INSERT IGNORE",
        replace: "REPLACE",
    },
    identity: IdentityInsert::Accepted,
    multiple_rows: true,
    streams: true,
    stores_non_finite: false,
    text_holds_nul: true,
    triggers: None,
};

impl TableData for Data {
    fn rules(&self) -> &'static DataRules {
        &RULES
    }

    fn literal(&self, value: &DbValue) -> String {
        literal(value, ["0", "1"], text, |hex| format!("X'{hex}'"))
    }

    fn matches(&self, column: &str, data_type: &str, value: &DbValue, literal: &str) -> String {
        match value {
            // The driver can reformat the spaces of a JSON value, so compare it parsed. MariaDB
            // lists the same column as LONGTEXT.
            DbValue::Json(_) if ReadRules::is(&data_type.to_ascii_lowercase(), &["json"]) => {
                format!("{column} = CAST({literal} AS JSON)")
            }
            DbValue::Text(_) | DbValue::Json(_) => format!(
                "CAST(CONVERT({column} USING utf8mb4) AS BINARY) = CAST({literal} AS BINARY)"
            ),
            _ => format!("{column} = {literal}"),
        }
    }

    fn max_bytes(&self, data_type: &str) -> Option<usize> {
        match base_type(data_type) {
            "tinyblob" => Some(255),
            "blob" => Some(65_535),
            "mediumblob" => Some(16_777_215),
            "binary" | "varbinary" => declared_size(data_type),
            _ => None,
        }
    }

    fn reads_date_time(&self, data_type: &str, value: &str) -> bool {
        // A TIME is also a duration, and a date can have no month or day.
        static DURATION: LazyLock<Result<Regex, regex::Error>> =
            LazyLock::new(|| Regex::new(r"^-?[0-9]{2,3}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,6})?$"));
        static DATE: LazyLock<Result<Regex, regex::Error>> =
            LazyLock::new(|| Regex::new("^[0-9]{4}-[0-9]{2}-[0-9]{2}$"));
        // Sessions run in UTC, so a TIMESTAMP is read and written without an offset.
        static MOMENT: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
            Regex::new(
                r"^[0-9]{4}-[0-9]{2}-[0-9]{2}[ T][0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,6})?$",
            )
        });
        let form = match base_type(data_type) {
            "time" => &DURATION,
            "date" => &DATE,
            "datetime" | "timestamp" => &MOMENT,
            _ => return false,
        };
        form.as_ref().is_ok_and(|form| form.is_match(value))
    }

    fn is_computed(&self, column: &TableColumn) -> bool {
        let extra = column.extra.to_ascii_uppercase();
        extra.contains("GENERATED") && !extra.contains("DEFAULT_GENERATED")
    }

    fn empty_row(&self, target: &str, _schema: &TableSchema) -> Result<String> {
        Ok(format!("INSERT INTO {target} () VALUES ()"))
    }
}

/// Independent of the character set and the `sql_mode` of the session. The mode decides whether a
/// backslash is an escape, so only a text without one can stay readable.
fn text(value: &str) -> String {
    let readable = |c: char| c != '\\' && (!c.is_control() || matches!(c, '\n' | '\r' | '\t'));
    if value.chars().all(readable) {
        let charset = if value.is_ascii() { "" } else { "_utf8mb4" };
        return format!("{charset}'{}'", value.replace('\'', "''"));
    }
    let hex = crate::db::value::hex_bytes(value.as_bytes());
    format!("CONVERT(X'{hex}' USING utf8mb4)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_keep_text_readable_unless_the_session_can_change_it() {
        for (value, expected) in [
            ("", "''"),
            ("it's", "'it''s'"),
            ("a\nb", "'a\nb'"),
            ("杭州", "_utf8mb4'杭州'"),
            ("a\\'b", "CONVERT(X'615c2762' USING utf8mb4)"),
            ("a\0", "CONVERT(X'6100' USING utf8mb4)"),
        ] {
            assert_eq!(text(value).to_lowercase(), expected.to_lowercase());
        }
    }

    #[test]
    fn test_should_read_durations_and_partial_dates() {
        for (data_type, value, expected) in [
            ("time(3)", "-100:09:10.125", true),
            ("time", "1 day", false),
            ("date", "0000-00-00", true),
            ("datetime(6)", "2024-00-00 00:00:00", true),
            ("timestamp", "2024-02-29 08:09:10", true),
            ("timestamp", "2024-02-29 08:09:10+00:00", false),
            ("varchar(9)", "0000-00-00", false),
        ] {
            assert_eq!(
                Data.reads_date_time(data_type, value),
                expected,
                "{data_type}: {value}"
            );
        }
    }
}

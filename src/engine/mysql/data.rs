//! Rows of MySQL and MariaDB.
use anyhow::Result;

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
        booleans: &["bool", "boolean", "tinyint(1)"],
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

    fn is_computed(&self, column: &TableColumn) -> bool {
        let extra = column.extra.to_ascii_uppercase();
        extra.contains("GENERATED") && !extra.contains("DEFAULT_GENERATED")
    }

    fn empty_row(&self, target: &str, _schema: &TableSchema) -> Result<String> {
        Ok(format!("INSERT INTO {target} () VALUES ()"))
    }
}

/// Independent of the character set and the `sql_mode` of the session.
fn text(value: &str) -> String {
    let hex = crate::db::value::hex_bytes(value.as_bytes());
    format!("CONVERT(X'{hex}' USING utf8mb4)")
}

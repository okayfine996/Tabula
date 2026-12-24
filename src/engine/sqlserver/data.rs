//! Rows of SQL Server.
use super::dialect::RULES as SQL;
use crate::{
    db::{
        schema::{TableColumn, TableSchema},
        value::DbValue,
    },
    engine::{
        ColumnTypes, Conflicts, DataRules, IdentityInsert, Merge, ReadRules, TableData,
        data::{base_type, declared_size, literal},
    },
};

pub(super) struct Data;

static RULES: DataRules = DataRules {
    types: ColumnTypes {
        unknown: "NVARCHAR(MAX)",
        text: "NVARCHAR(MAX)",
        key_text: "NVARCHAR(256)",
        sized_text: None,
        integer: "BIGINT",
        any_integer: "BIGINT",
        number: None,
        exact: |precision, scale| {
            (precision <= 38).then(|| format!("DECIMAL({},{scale})", precision.max(1)))
        },
        double: "FLOAT",
        flag: "BIT",
        boolean: "BIT",
        binary: "VARBINARY(MAX)",
        json: "NVARCHAR(MAX)",
        datetime: "DATETIME2",
        zoned_datetime: None,
    },
    reads: ReadRules {
        booleans: &["bit"],
        binaries: &["binary", "varbinary", "image"],
        json: &[],
        decimals: &["decimal", "numeric"],
        integers: &[
            ("tinyint", 8),
            ("smallint", 16),
            ("int", 32),
            ("bigint", 64),
        ],
        unsigned: &["tinyint"],
        unsigned_modifier: false,
        inexact_decimals: false,
        date_has_time: false,
        timestamp_is_zoned: false,
        whole_minutes: &["smalldatetime"],
        enforces_types: true,
        fraction_digits,
        row_versions: &["timestamp", "rowversion"],
    },
    table_suffix: "",
    case_sensitive_names: false,
    conflicts: Conflicts::Merge,
    identity: IdentityInsert::Session,
    multiple_rows: true,
    streams: true,
    stores_non_finite: false,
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
            ["0", "1"],
            |text| SQL.string(text),
            |hex| format!("0x{hex}"),
        )
    }

    fn matches(&self, column: &str, data_type: &str, value: &DbValue, literal: &str) -> String {
        let data_type = data_type.to_ascii_lowercase();
        let is_text = ReadRules::is(
            &data_type,
            &[
                "text", "ntext", "varchar", "nvarchar", "char", "nchar", "xml",
            ],
        );
        match value {
            DbValue::Text(_) | DbValue::Json(_) if is_text => format!(
                "CONVERT(VARBINARY(MAX),CONVERT(NVARCHAR(MAX),{column})) = \
                 CONVERT(VARBINARY(MAX),{literal})"
            ),
            DbValue::Bytes(_) if ReadRules::is(&data_type, &["image"]) => {
                format!("CONVERT(VARBINARY(MAX),{column}) = {literal}")
            }
            _ => format!("{column} = {literal}"),
        }
    }

    fn refuses_value(&self, column: &TableColumn) -> bool {
        column.extra.to_ascii_lowercase().contains("identity")
    }

    fn max_bytes(&self, data_type: &str) -> Option<usize> {
        matches!(base_type(data_type), "binary" | "varbinary")
            .then(|| declared_size(data_type))
            .flatten()
    }

    fn is_computed(&self, column: &TableColumn) -> bool {
        column.extra.to_ascii_uppercase().starts_with("COMPUTED AS")
            || ReadRules::is(
                &column.data_type.to_ascii_lowercase(),
                RULES.reads.row_versions,
            )
    }

    fn merge(&self, merge: &Merge<'_>) -> Option<String> {
        let columns = merge.columns.join(", ");
        let source = merge
            .columns
            .iter()
            .map(|column| format!("source.{column}"))
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "MERGE {} WITH (HOLDLOCK) AS target USING (VALUES ({})) AS source ({columns}) ON {}{} \
             WHEN NOT MATCHED THEN INSERT ({columns}) VALUES ({source});",
            merge.target,
            merge.values.join(", "),
            merge.predicate,
            merge.matched
        ))
    }

    fn identity_statements(&self, table: &str, schema: &TableSchema, accept: bool) -> Vec<String> {
        let numbered = schema
            .columns
            .iter()
            .any(|column| column.extra.to_ascii_uppercase().starts_with("IDENTITY("));
        let state = if accept { "ON" } else { "OFF" };
        numbered
            .then(|| format!("SET IDENTITY_INSERT {} {state};", SQL.table(table)))
            .into_iter()
            .collect()
    }
}

fn fraction_digits(data_type: &str) -> Option<usize> {
    if data_type.starts_with("smalldatetime") {
        Some(0)
    } else if data_type.starts_with("datetime2")
        || data_type.starts_with("datetimeoffset")
        || data_type.starts_with("time")
    {
        Some(7)
    } else if data_type.starts_with("datetime") {
        Some(3)
    } else {
        None
    }
}

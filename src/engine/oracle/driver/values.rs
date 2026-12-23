//! Converts Oracle column values to [`DbValue`].
//!
//! `NUMBER` holds 38 digits, so a value that does not fit an `i64` stays text. Dates use the
//! formats that [`super::native`] sets for the session, so an edited cell can be written back
//! unchanged.
use std::{collections::BTreeMap, fmt::Write};

use anyhow::{Context, Result, bail};
use oracledb::{
    DbObject, Error, FromDbValue, JsonValue, Metadata, NestedTable, OracleIntervalDS,
    OracleIntervalYM, OracleNumber, OracleTimestamp, Row, Varray, Vector, VectorData,
};

use crate::{
    db::value::{DbValue, hex_bytes},
    i18n::{tf, tr},
};

/// Reads values whose Rust type depends on the column type.
trait Visitor {
    type Output;

    fn visit<T: for<'a> FromDbValue<'a>>(
        self,
        convert: impl Fn(T) -> Result<DbValue>,
    ) -> Result<Self::Output>;
}

struct Cell<'a>(&'a mut Row, usize);

impl Visitor for Cell<'_> {
    type Output = DbValue;

    fn visit<T: for<'a> FromDbValue<'a>>(
        self,
        convert: impl Fn(T) -> Result<DbValue>,
    ) -> Result<DbValue> {
        self.0
            .take::<Option<T>>(self.1)?
            .map_or(Ok(DbValue::Null), convert)
    }
}

struct Attribute<'a>(&'a mut DbObject, &'a str);

impl Visitor for Attribute<'_> {
    type Output = DbValue;

    fn visit<T: for<'a> FromDbValue<'a>>(
        self,
        convert: impl Fn(T) -> Result<DbValue>,
    ) -> Result<DbValue> {
        self.0
            .take::<Option<T>>(self.1)?
            .map_or(Ok(DbValue::Null), convert)
    }
}

enum Elements {
    Array(Varray),
    Table(NestedTable),
}

impl Visitor for Elements {
    type Output = Vec<DbValue>;

    fn visit<T: for<'a> FromDbValue<'a>>(
        self,
        convert: impl Fn(T) -> Result<DbValue>,
    ) -> Result<Vec<DbValue>> {
        let values: std::result::Result<Vec<Option<T>>, Error> = match self {
            Self::Array(values) => values.try_into(),
            Self::Table(values) => values.try_into(),
        };
        values?
            .into_iter()
            .map(|value| value.map_or(Ok(DbValue::Null), &convert))
            .collect()
    }
}

/// Reads column `index` of the row.
///
/// # Errors
/// Returns an error for a type that has no faithful text form, such as a nested cursor.
pub(super) fn cell(row: &mut Row, index: usize, column: &Metadata) -> Result<DbValue> {
    read(column, Cell(row, index)).with_context(|| {
        tf!(
            "无法读取列「{}」",
            "Cannot read column \"{}\"",
            column.name()
        )
    })
}

fn read<V: Visitor>(column: &Metadata, visitor: V) -> Result<V::Output> {
    match column.db_type().name() {
        "DB_TYPE_NUMBER" | "DB_TYPE_BINARY_INTEGER" => {
            visitor.visit(|v: OracleNumber| Ok(number(&v)))
        }
        "DB_TYPE_BINARY_DOUBLE" => visitor.visit(|v: f64| Ok(DbValue::Float(v))),
        // Widening 1.1_f32 would show 1.100000023841858.
        "DB_TYPE_BINARY_FLOAT" => visitor.visit(|v: f32| {
            Ok(v.to_string()
                .parse()
                .map_or(DbValue::Float(f64::from(v)), DbValue::Float))
        }),
        "DB_TYPE_BOOLEAN" => visitor.visit(|v: bool| Ok(DbValue::Bool(v))),
        "DB_TYPE_DATE" => {
            visitor.visit(|v: OracleTimestamp| Ok(DbValue::DateTime(timestamp(&v, false))))
        }
        "DB_TYPE_TIMESTAMP" | "DB_TYPE_TIMESTAMP_TZ" | "DB_TYPE_TIMESTAMP_LTZ" => {
            visitor.visit(|v: OracleTimestamp| Ok(DbValue::DateTime(timestamp(&v, true))))
        }
        "DB_TYPE_INTERVAL_DS" => {
            visitor.visit(|v: OracleIntervalDS| Ok(DbValue::Text(day_second(&v))))
        }
        "DB_TYPE_INTERVAL_YM" => {
            visitor.visit(|v: OracleIntervalYM| Ok(DbValue::Text(year_month(&v))))
        }
        "DB_TYPE_RAW" | "DB_TYPE_LONG_RAW" | "DB_TYPE_BLOB" => {
            visitor.visit(|v: Vec<u8>| Ok(DbValue::Bytes(v)))
        }
        "DB_TYPE_JSON" => visitor.visit(|v: JsonValue| {
            let mut out = String::new();
            json(&v, &mut out)?;
            Ok(DbValue::Json(out))
        }),
        "DB_TYPE_VECTOR" => visitor.visit(|v: Vector| Ok(DbValue::Text(vector(&v)))),
        "DB_TYPE_OBJECT" => object(column, visitor),
        "DB_TYPE_CHAR"
        | "DB_TYPE_NCHAR"
        | "DB_TYPE_VARCHAR"
        | "DB_TYPE_NVARCHAR"
        | "DB_TYPE_LONG"
        | "DB_TYPE_LONG_NVARCHAR"
        | "DB_TYPE_CLOB"
        | "DB_TYPE_NCLOB"
        | "DB_TYPE_ROWID"
        | "DB_TYPE_UROWID" => visitor.visit(|v: String| Ok(DbValue::Text(v))),
        _ => bail!(tf!(
            "不支持 Oracle 类型 {}",
            "Oracle type {} is not supported",
            column.data_type()
        )),
    }
}

fn object<V: Visitor>(column: &Metadata, visitor: V) -> Result<V::Output> {
    let kind = column
        .db_object_type()
        .context(tr("驱动未返回对象类型定义"))?;
    if kind.is_object() {
        return visitor.visit(|mut value: DbObject| {
            let kind = value.db_object_type().clone();
            let mut out = String::from("{");
            for (index, attribute) in kind.attributes().iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(attribute.name())?);
                out.push(':');
                let item = read(attribute, Attribute(&mut value, attribute.name()))?;
                embed(attribute, &item, &mut out)?;
            }
            out.push('}');
            Ok(DbValue::Json(out))
        });
    }
    let element = kind
        .element_metadata()
        .context(tr("驱动未返回集合元素类型"))?;
    let list = |values: Vec<DbValue>| {
        let mut out = String::from("[");
        for (index, value) in values.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            embed(element, value, &mut out)?;
        }
        out.push(']');
        Ok(DbValue::Json(out))
    };
    if kind.is_varray() {
        visitor.visit(|value: Varray| list(read(element, Elements::Array(value))?))
    } else if kind.is_nested_table() {
        visitor.visit(|value: NestedTable| list(read(element, Elements::Table(value))?))
    } else {
        bail!(tf!(
            "不支持 Oracle 类型 {}",
            "Oracle type {} is not supported",
            kind.fqn()
        ))
    }
}

/// Writes a value inside a JSON document. Numbers keep all their digits.
fn embed(column: &Metadata, value: &DbValue, out: &mut String) -> Result<()> {
    match value {
        DbValue::Null => out.push_str("null"),
        DbValue::Json(text) => out.push_str(text),
        DbValue::Text(text) if column.db_type().name() == "DB_TYPE_NUMBER" => out.push_str(text),
        DbValue::Bool(_) | DbValue::Int(_) => out.push_str(&value.display()),
        DbValue::Float(number) if number.is_finite() => out.push_str(&number.to_string()),
        _ => out.push_str(&serde_json::to_string(&value.display())?),
    }
    Ok(())
}

pub(super) fn number(value: &OracleNumber) -> DbValue {
    let text = value.to_string();
    text.parse().map_or(DbValue::Text(text), DbValue::Int)
}

fn timestamp(value: &OracleTimestamp, fraction: bool) -> String {
    let mut text = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        value.year(),
        value.month(),
        value.day(),
        value.hour(),
        value.minute(),
        value.second(),
    );
    if fraction && value.nanoseconds() != 0 {
        let digits = format!("{:09}", value.nanoseconds());
        text.push('.');
        text.push_str(digits.trim_end_matches('0'));
    }
    // The driver reports time zones as the same instant in UTC.
    if value.is_utc() {
        text.push_str(" +00:00");
    }
    text
}

/// The form Oracle reads back: `+03 04:05:06.7`.
fn day_second(value: &OracleIntervalDS) -> String {
    let parts = [
        i64::from(value.days()),
        i64::from(value.hours()),
        i64::from(value.minutes()),
        i64::from(value.seconds()),
        i64::from(value.nanoseconds()),
    ];
    let sign = if parts.iter().any(|part| *part < 0) {
        '-'
    } else {
        '+'
    };
    let [days, hours, minutes, seconds, nanos] = parts.map(i64::abs);
    let mut text = format!("{sign}{days:02} {hours:02}:{minutes:02}:{seconds:02}");
    if nanos != 0 {
        text.push('.');
        text.push_str(format!("{nanos:09}").trim_end_matches('0'));
    }
    text
}

fn year_month(value: &OracleIntervalYM) -> String {
    let sign = if value.years() < 0 || value.months() < 0 {
        '-'
    } else {
        '+'
    };
    format!(
        "{sign}{:02}-{:02}",
        value.years().unsigned_abs(),
        value.months().unsigned_abs()
    )
}

fn json(value: &JsonValue, out: &mut String) -> Result<()> {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Boolean(v) => out.push_str(if *v { "true" } else { "false" }),
        JsonValue::Number(v) => out.push_str(&v.to_string()),
        JsonValue::BinaryDouble(v) if v.is_finite() => out.push_str(&v.to_string()),
        JsonValue::BinaryFloat(v) if v.is_finite() => out.push_str(&v.to_string()),
        JsonValue::BinaryDouble(v) => out.push_str(&serde_json::to_string(&v.to_string())?),
        JsonValue::BinaryFloat(v) => out.push_str(&serde_json::to_string(&v.to_string())?),
        JsonValue::String(v) => out.push_str(&serde_json::to_string(v)?),
        JsonValue::Raw(v) | JsonValue::JsonId(v) => write!(out, "\"{}\"", hex_bytes(v))?,
        JsonValue::Timestamp(v) => write!(out, "\"{v}\"")?,
        JsonValue::IntervalDS(v) => write!(out, "\"{v}\"")?,
        JsonValue::IntervalYM(v) => write!(out, "\"{v}\"")?,
        JsonValue::Vector(v) => out.push_str(&vector(v)),
        JsonValue::JsonArray(values) => {
            out.push('[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                json(value, out)?;
            }
            out.push(']');
        }
        JsonValue::JsonObject(values) => {
            out.push('{');
            // The driver returns members in random order.
            for (index, (name, value)) in
                values.iter().collect::<BTreeMap<_, _>>().iter().enumerate()
            {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(name)?);
                out.push(':');
                json(value, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn vector(value: &Vector) -> String {
    fn list<T: ToString>(values: &[T]) -> String {
        let values = values.iter().map(T::to_string).collect::<Vec<_>>();
        format!("[{}]", values.join(","))
    }
    let data = |values: &VectorData| match values {
        VectorData::Float32(v) => list(v),
        VectorData::Float64(v) => list(v),
        VectorData::Int8(v) => list(v),
        VectorData::Binary(v) => list(v),
    };
    match value {
        Vector::Dense(values) => data(values),
        // `[dimensions,[indices],[values]]`, with indices that start at 1 in SQL.
        Vector::Sparse(sparse) => format!(
            "[{},{},{}]",
            sparse.num_dimensions(),
            list(
                &sparse
                    .indices()
                    .iter()
                    .map(|index| index + 1)
                    .collect::<Vec<_>>()
            ),
            data(sparse.values())
        ),
    }
}

#[cfg(test)]
mod tests {
    use oracledb::{JsonValue, OracleIntervalDS, OracleIntervalYM, OracleTimestamp};

    use super::{day_second, json, timestamp, year_month};

    #[test]
    fn test_should_format_dates_and_intervals_for_the_session_formats() -> anyhow::Result<()> {
        let value = OracleTimestamp::new_timestamp(2026, 1, 2, 3, 4, 5, 120_000_000)?;
        assert_eq!(timestamp(&value, true), "2026-01-02 03:04:05.12");
        assert_eq!(timestamp(&value, false), "2026-01-02 03:04:05");
        let value = OracleTimestamp::new_utc_timestamp(2026, 1, 2, 3, 4, 5, 0)?;
        assert_eq!(timestamp(&value, true), "2026-01-02 03:04:05 +00:00");
        assert_eq!(
            day_second(&OracleIntervalDS::new(-3, -4, -5, -6, -700_000_000)),
            "-03 04:05:06.7"
        );
        assert_eq!(year_month(&OracleIntervalYM::new(0, -3)), "-00-03");
        Ok(())
    }

    #[test]
    fn test_should_write_json_members_in_a_stable_order() -> anyhow::Result<()> {
        let value = JsonValue::JsonObject(
            [
                ("b".to_owned(), JsonValue::Boolean(true)),
                (
                    "a\"".to_owned(),
                    JsonValue::JsonArray(vec![JsonValue::Null]),
                ),
            ]
            .into(),
        );
        let mut out = String::new();
        json(&value, &mut out)?;
        assert_eq!(out, r#"{"a\"":[null],"b":true}"#);
        Ok(())
    }
}

//! SQL Server values as grid values. Text forms are ones that the server accepts back.
use tiberius::{ColumnData, FromSqlOwned, time::chrono as tds_chrono};

use crate::db::value::DbValue;

pub(super) fn cell(value: ColumnData<'static>) -> DbValue {
    let value = match value {
        ColumnData::U8(value) => value.map(|value| DbValue::Int(value.into())),
        ColumnData::I16(value) => value.map(|value| DbValue::Int(value.into())),
        ColumnData::I32(value) => value.map(|value| DbValue::Int(value.into())),
        ColumnData::I64(value) => value.map(DbValue::Int),
        // Widen through the shortest text, so that 0.1 does not become 0.10000000149.
        ColumnData::F32(value) => value.map(|value| {
            DbValue::Float(value.to_string().parse().unwrap_or_else(|_| value.into()))
        }),
        ColumnData::F64(value) => value.map(DbValue::Float),
        ColumnData::Bit(value) => value.map(DbValue::Bool),
        ColumnData::String(value) => value.map(|value| DbValue::Text(value.into_owned())),
        ColumnData::Guid(value) => {
            value.map(|value| DbValue::Text(value.to_string().to_uppercase()))
        }
        ColumnData::Binary(value) => value.map(|value| DbValue::Bytes(value.into_owned())),
        ColumnData::Numeric(value) => value.map(|value| DbValue::Text(value.to_string())),
        ColumnData::Xml(value) => value.map(|value| DbValue::Text(value.to_string())),
        // The column stores 1/300 of a second and reads and writes three digits.
        value @ ColumnData::DateTime(_) => read::<tds_chrono::NaiveDateTime>(value).map(|value| {
            let value = value + chrono::Duration::microseconds(500);
            let text = value.format("%Y-%m-%d %H:%M:%S%.3f").to_string();
            DbValue::DateTime(trimmed(&text))
        }),
        value @ (ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_)) => {
            read::<tds_chrono::NaiveDateTime>(value).map(|value| {
                let text = value.format("%Y-%m-%d %H:%M:%S%.9f").to_string();
                DbValue::DateTime(trimmed(&text))
            })
        }
        value @ ColumnData::Date(_) => read::<tds_chrono::NaiveDate>(value)
            .map(|value| DbValue::DateTime(value.format("%Y-%m-%d").to_string())),
        value @ ColumnData::Time(_) => read::<tds_chrono::NaiveTime>(value)
            .map(|value| DbValue::Text(trimmed(&value.format("%H:%M:%S%.9f").to_string()))),
        value @ ColumnData::DateTimeOffset(_) => {
            read::<tds_chrono::DateTime<tds_chrono::FixedOffset>>(value).map(|value| {
                let time = trimmed(&value.format("%Y-%m-%dT%H:%M:%S%.9f").to_string());
                DbValue::DateTime(format!("{time}{}", value.format("%:z")))
            })
        }
    };
    value.unwrap_or(DbValue::Null)
}

fn read<T: FromSqlOwned>(value: ColumnData<'static>) -> Option<T> {
    T::from_sql_owned(value).ok().flatten()
}

/// Removes trailing zeros of the fraction.
fn trimmed(text: &str) -> String {
    text.trim_end_matches('0').strip_suffix('.').map_or_else(
        || {
            if text.contains('.') {
                text.trim_end_matches('0').to_owned()
            } else {
                text.to_owned()
            }
        },
        str::to_owned,
    )
}

#[cfg(test)]
mod tests {
    use tiberius::{ColumnData, numeric::Numeric};

    use super::{cell, trimmed};
    use crate::db::value::DbValue;

    #[test]
    fn test_should_keep_the_sign_and_scale_of_decimals() {
        for (value, scale, expected) in [
            (-150, 2, "-1.50"),
            (-50, 2, "-0.50"),
            (5, 3, "0.005"),
            (-42, 0, "-42"),
            (0, 4, "0.0000"),
        ] {
            assert_eq!(
                cell(ColumnData::Numeric(Some(Numeric::new_with_scale(
                    value, scale
                )))),
                DbValue::Text(expected.into())
            );
        }
        assert_eq!(cell(ColumnData::F32(Some(0.1))), DbValue::Float(0.1));
    }

    #[test]
    fn test_should_trim_only_the_fraction() {
        assert_eq!(trimmed("10:00:00.000000000"), "10:00:00");
        assert_eq!(trimmed("10:00:00.120000000"), "10:00:00.12");
        assert_eq!(trimmed("2020-10-10 10:20:30"), "2020-10-10 10:20:30");
    }
}

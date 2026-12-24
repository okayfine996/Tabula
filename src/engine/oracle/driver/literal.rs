//! Oracle SQL literals and the rows written with them.
//!
//! The output does not depend on session formats, so the same text works in this app, in a dump
//! file and in SQL*Plus. See "Literals" and "Data Conversion Functions" in the SQL Language
//! Reference.
use anyhow::{Result, ensure};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime};

use crate::{
    db::{
        schema::{TableColumn, TableSchema},
        string_literal,
        value::{DbValue, hex_bytes},
    },
    i18n::tf,
};

/// A text literal holds 4000 bytes unless the server uses extended strings. Stay well below it.
const TEXT_BYTES: usize = 4000;
const CHUNK_BYTES: usize = 2000;
/// `HEXTORAW` reads its argument as a text literal, so a RAW literal holds half as many bytes.
const RAW_BYTES: usize = 2000;

/// Joins text pieces into a BLOB. Oracle has no literal or built-in conversion for more than 2000
/// bytes, and a function declared in the statement needs no privileges.
const BLOB_FUNCTION: &str = "(WITH FUNCTION tabula_blob(h CLOB) RETURN BLOB IS b BLOB; n \
                             PLS_INTEGER := DBMS_LOB.GETLENGTH(h); p PLS_INTEGER := 1; BEGIN \
                             DBMS_LOB.CREATETEMPORARY(b, TRUE); WHILE p <= n LOOP \
                             DBMS_LOB.APPEND(b, TO_BLOB(HEXTORAW(DBMS_LOB.SUBSTR(h, 4000, p)))); \
                             p := p + 4000; END LOOP; RETURN b; END; SELECT tabula_blob(";
const HINT: &str = "/*+ WITH_PLSQL */";

fn quoted(value: &str) -> String {
    string_literal(&crate::config::connection::DatabaseKind::Oracle, value)
}

fn clob(value: &str) -> String {
    let mut parts = Vec::new();
    let mut rest = value;
    while !rest.is_empty() {
        let mut end = rest.len().min(CHUNK_BYTES);
        while !rest.is_char_boundary(end) {
            end = end.saturating_sub(1);
        }
        let (head, tail) = rest.split_at(end);
        parts.push(format!("TO_CLOB({})", quoted(head)));
        rest = tail;
    }
    parts.join("\n||")
}

pub(crate) fn text(value: &str) -> String {
    if value.len() <= TEXT_BYTES {
        quoted(value)
    } else {
        clob(value)
    }
}

/// Text for a stored value. Only a LOB can be empty, because an empty `VARCHAR2` is NULL.
pub(crate) fn stored_text(value: &str) -> String {
    if value.is_empty() {
        "EMPTY_CLOB()".into()
    } else {
        text(value)
    }
}

pub(crate) fn bytes(value: &[u8]) -> String {
    if value.is_empty() {
        // An empty text literal is NULL.
        return "EMPTY_BLOB()".into();
    }
    let hex = hex_bytes(value);
    if value.len() <= RAW_BYTES {
        format!("HEXTORAW('{hex}')")
    } else {
        format!("{BLOB_FUNCTION}{}) FROM DUAL)", clob(&hex))
    }
}

/// Reads `YYYY-MM-DD HH:MM:SS[.f] ±HH:MM`, the form this app shows, as well as RFC 3339.
pub(crate) fn zoned(value: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value)
        .or_else(|_| DateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f %:z"))
        .ok()
}

pub(crate) fn datetime(value: &str) -> String {
    let value = value.trim();
    let in_range = |year: i32| (1..=9999).contains(&year);
    if let Some(time) = zoned(value).filter(|time| in_range(time.year())) {
        return format!("TIMESTAMP '{}'", time.format("%Y-%m-%d %H:%M:%S%.f %:z"));
    }
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d")
        && in_range(date.year())
    {
        return format!("DATE '{}'", date.format("%Y-%m-%d"));
    }
    let time = ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(value, format).ok());
    match time {
        Some(time) if in_range(time.year()) => {
            format!("TIMESTAMP '{}'", time.format("%Y-%m-%d %H:%M:%S%.f"))
        }
        // Dates before the common era go through the session format.
        _ => quoted(value),
    }
}

/// Allows a statement to contain the function that a large binary literal declares.
pub(crate) fn with_declarations(sql: String) -> String {
    if !sql.contains(BLOB_FUNCTION) {
        return sql;
    }
    match sql.split_once(' ') {
        Some((verb, rest)) => format!("{verb} {HINT} {rest}"),
        None => sql,
    }
}

/// Undoes [`with_declarations`], so that the statement can be changed and declared again.
pub(crate) fn without_declarations(sql: String) -> String {
    match sql.split_once(' ') {
        Some((verb, rest)) if rest.starts_with(HINT) && sql.contains(BLOB_FUNCTION) => {
            format!("{verb} {}", rest.trim_start_matches(HINT).trim_start())
        }
        _ => sql,
    }
}

/// SQL*Plus reads a statement with declarations up to a line that holds only a slash.
pub(crate) fn terminated(sql: &str) -> String {
    if sql.contains(BLOB_FUNCTION) {
        format!("{sql}\n/\n")
    } else {
        format!("{sql};\n")
    }
}

/// Compares a column with a value that was read from it.
pub(crate) fn matches(column: &str, data_type: &str, value: &DbValue, literal: &str) -> String {
    let kind = data_type
        .split(['(', ' '])
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let clob = |value: &DbValue| match value {
        DbValue::Text(value) | DbValue::Json(value) if value.is_empty() => stored_text(value),
        DbValue::Text(value) | DbValue::Json(value) => clob(value),
        _ => format!("TO_CLOB({literal})"),
    };
    match kind.as_str() {
        "CLOB" | "NCLOB" => format!("DBMS_LOB.COMPARE({column}, {}) = 0", clob(value)),
        "BLOB" => {
            let literal = if literal.starts_with("HEXTORAW") {
                format!("TO_BLOB({literal})")
            } else {
                literal.to_owned()
            };
            format!("DBMS_LOB.COMPARE({column}, {literal}) = 0")
        }
        "JSON" => format!("JSON_EQUAL({column}, {literal})"),
        "XMLTYPE" => format!(
            "DBMS_LOB.COMPARE(XMLSERIALIZE(CONTENT {column} AS CLOB), {}) = 0",
            clob(value)
        ),
        "BINARY_FLOAT" => format!("{column} = TO_BINARY_FLOAT({literal})"),
        "BINARY_DOUBLE" => format!("{column} = TO_BINARY_DOUBLE({literal})"),
        _ => format!("{column} = {literal}"),
    }
}

/// A row of defaults. Oracle has no `DEFAULT VALUES`.
pub(crate) fn default_row(target: &str, schema: &TableSchema) -> Result<String> {
    let column = schema.columns.first();
    ensure!(
        column.is_some(),
        tf!(
            "表「{}」没有字段",
            "Table \"{}\" has no columns",
            schema.name
        )
    );
    let name = column.map_or("", |column| column.name.as_str());
    Ok(format!(
        "INSERT INTO {target} ({}) VALUES (DEFAULT)",
        crate::db::quote_identifier(&crate::config::connection::DatabaseKind::Oracle, name)
    ))
}

pub(crate) fn identity(column: &TableColumn) -> bool {
    column.extra.ends_with("AS IDENTITY")
}

/// Several rows in one statement. The caller checks that every column without a value has no
/// default, because a sequence advances only once for the whole statement.
pub(crate) fn insert_all(rows: &[String]) -> String {
    let rows = rows
        .iter()
        .map(|row| row.strip_prefix("INSERT ").unwrap_or(row))
        .collect::<Vec<_>>()
        .join("\n  ");
    format!("INSERT ALL\n  {rows}\nSELECT 1 FROM DUAL")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_write_literals_that_ignore_session_formats() {
        assert_eq!(text("it's"), "'it''s'");
        assert_eq!(bytes(&[0, 255]), "HEXTORAW('00ff')");
        for (value, expected) in [
            ("2026-01-02", "DATE '2026-01-02'"),
            ("2026-01-02 03:04:05", "TIMESTAMP '2026-01-02 03:04:05'"),
            (
                "2026-01-02T03:04:05.120",
                "TIMESTAMP '2026-01-02 03:04:05.120'",
            ),
            (
                "2026-01-02 03:04:05.5 +00:00",
                "TIMESTAMP '2026-01-02 03:04:05.500 +00:00'",
            ),
            (
                "2026-01-02T03:04:05Z",
                "TIMESTAMP '2026-01-02 03:04:05 +00:00'",
            ),
            ("x' OR 1=1", "'x'' OR 1=1'"),
        ] {
            assert_eq!(datetime(value), expected);
        }
    }

    #[test]
    fn test_should_split_long_text_between_characters() {
        let value = "中'".repeat(1500);
        let literal = text(&value);
        let joined = literal
            .split("\n||")
            .map(|part| {
                part.strip_prefix("TO_CLOB('")
                    .and_then(|part| part.strip_suffix("')"))
                    .unwrap_or_default()
                    .replace("''", "'")
            })
            .collect::<String>();
        assert_eq!(joined, value);
    }

    #[test]
    fn test_should_declare_a_function_only_for_large_binary_values() {
        let small = format!("INSERT INTO t VALUES ({})", bytes(&[1; 2000]));
        assert_eq!(with_declarations(small.clone()), small);
        let large = with_declarations(format!("INSERT INTO t VALUES ({})", bytes(&[1; 2001])));
        assert!(large.starts_with("INSERT /*+ WITH_PLSQL */ INTO t"));
        assert!(terminated(&large).ends_with("\n/\n"));
    }
}

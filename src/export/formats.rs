//! Formats use one registry for query results, table streams and local jobs.
use std::{io::Write, sync::atomic::AtomicU64};

use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio_util::sync::CancellationToken;

use super::{DbValue, QueryResultSet, export_checkpoint};
use crate::i18n::{tf, tr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum StreamFormat {
    Csv,
    Tsv,
    Text,
    Json,
    Ndjson,
    Xml,
    Parquet,
    Dbf,
    Html,
    Markdown,
    Sql,
}
impl StreamFormat {
    pub const ALL: [Self; 11] = [
        Self::Csv,
        Self::Tsv,
        Self::Text,
        Self::Json,
        Self::Ndjson,
        Self::Xml,
        Self::Parquet,
        Self::Dbf,
        Self::Html,
        Self::Markdown,
        Self::Sql,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::Text => tr("TXT · 制表符"),
            Self::Xml => "XML",
            Self::Json => "JSON",
            Self::Ndjson => "NDJSON",
            Self::Parquet => "Parquet",
            Self::Dbf => "DBF · UTF-8",
            Self::Html => tr("HTML 报表"),
            Self::Markdown => "Markdown",
            Self::Sql => "SQL INSERT",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Text => "txt",
            Self::Xml => "xml",
            Self::Json => "json",
            Self::Ndjson => "ndjson",
            Self::Parquet => "parquet",
            Self::Dbf => "dbf",
            Self::Html => "html",
            Self::Markdown => "md",
            Self::Sql => "sql",
        }
    }
    pub fn parse(ext: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|f| f.extension() == ext)
            .ok_or_else(|| {
                anyhow::anyhow!(tf!("未知的导出格式 {ext}", "Unknown export format {ext}"))
            })
    }
    pub(super) fn validate(self, columns: &[String]) -> Result<()> {
        if matches!(
            self,
            Self::Json | Self::Ndjson | Self::Xml | Self::Dbf | Self::Parquet
        ) {
            let mut seen = std::collections::HashSet::new();
            for col in columns {
                let key = if self == Self::Dbf {
                    col.to_uppercase()
                } else {
                    col.clone()
                };
                ensure!(
                    !col.is_empty() && seen.insert(key),
                    tf!(
                        "{} 要求非空、唯一的列名，请为重复的列设置别名 · {col}",
                        "{} needs unique, non-empty column names. Set an alias for duplicate \
                         columns · {col}",
                        self.label()
                    )
                );
            }
        }
        Ok(())
    }
    pub(super) fn header(
        self,
        output: &mut impl Write,
        title: &str,
        columns: &[String],
    ) -> Result<()> {
        match self {
            Self::Json => output.write_all(b"[")?,
            Self::Xml => {
                ensure!(
                    columns.iter().all(|s| s.chars().all(xml_char)),
                    tr("XML 列名不能包含控制字符，请先设置列别名")
                );
                writeln!(
                    output,
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<table format=\"tabula-1\">"
                )?;
            }
            Self::Html => {
                let name = escape(title);
                write!(
                    output,
                    r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
<title>{name}</title>
<style>
body{{margin:32px;color:#162d34;font:14px/1.6 system-ui,sans-serif}}
h1{{margin:0 0 20px;font-size:22px;font-weight:600}}
table{{border-collapse:separate;border-spacing:0;min-width:100%;font-variant-numeric:tabular-nums}}
th,td{{padding:8px 12px;border-bottom:1px solid #dce6e7;text-align:left;white-space:pre-wrap;vertical-align:top}}
th{{position:sticky;top:0;background:#e7f3f1;color:#16594e}}
tbody tr:nth-child(even){{background:#f8fafa}}
tbody tr:hover{{background:#e7f5f3}}
td.n{{text-align:right}}td.empty{{color:#70898e;font-style:italic}}
@media print{{body{{margin:0;font-size:10px}}th{{position:static}}tr{{break-inside:avoid}}}}
</style></head><body><h1>{name}</h1><table data-tabula-preserve="true"><thead><tr>"#
                )?;
                for field in columns {
                    write!(output, "<th scope=\"col\">{}</th>", escape(field))?
                }
                writeln!(output, "</tr></thead><tbody>")?;
            }
            Self::Markdown => {
                write!(output, "|")?;
                for col in columns {
                    write!(output, " {} |", markdown(col))?
                }
                writeln!(output, "\n|{}", " --- |".repeat(columns.len()))?;
            }
            _ => {}
        }
        Ok(())
    }
    pub(super) fn report(
        self,
        file: &mut impl Write,
        result: &QueryResultSet,
        cancel: Option<&CancellationToken>,
        progress: Option<&AtomicU64>,
    ) -> Result<()> {
        let mut out = std::io::BufWriter::new(file);
        for row in result.rows.iter() {
            match self {
                Self::Xml => {
                    write!(out, "  <row>")?;
                    for (column, value) in result.columns.iter().zip(row) {
                        let (ty, mut text) = match value {
                            DbValue::Null => ("null", String::new()),
                            DbValue::Bool(_) => ("bool", value.display()),
                            DbValue::Int(_) => ("int", value.display()),
                            DbValue::Float(_) => ("float", value.display()),
                            DbValue::Bytes(b) => ("binary", STANDARD.encode(b)),
                            DbValue::Text(_) => ("text", value.display()),
                            DbValue::DateTime(_) => ("datetime", value.display()),
                            DbValue::Json(_) => ("json", value.display()),
                        };
                        let attr = if !text.chars().all(xml_char) {
                            text = STANDARD.encode(text);
                            " encoding=\"base64\""
                        } else {
                            ""
                        };
                        let name = escape(&column.name)
                            .replace('\n', "&#10;")
                            .replace('\t', "&#9;");
                        write!(
                            out,
                            "<field name=\"{name}\" type=\"{ty}\"{attr}>{}</field>",
                            escape(&text)
                        )?
                    }
                    writeln!(out, "</row>")?;
                }
                Self::Html => {
                    write!(out, "<tr>")?;
                    for v in row {
                        let class = match v {
                            DbValue::Int(_) | DbValue::Float(_) => " class=\"n\"",
                            DbValue::Null => " class=\"empty\" data-tabula-null=\"true\"",
                            _ => "",
                        };
                        write!(out, "<td{class}>{}</td>", escape(&v.display()))?;
                    }
                    writeln!(out, "</tr>")?;
                }
                Self::Markdown => {
                    write!(out, "|")?;
                    for v in row {
                        let s = if matches!(v, DbValue::Null) {
                            "*NULL*".into()
                        } else {
                            markdown(&v.display())
                        };
                        write!(out, " {s} |")?;
                    }
                    writeln!(out)?;
                }
                _ => unreachable!(),
            }
            export_checkpoint(cancel, progress)?
        }
        out.flush()?;
        Ok(())
    }
    pub(super) fn footer(self) -> &'static [u8] {
        match self {
            Self::Xml => b"</table>\n",
            Self::Html => b"</tbody></table></body></html>\n",
            Self::Json => b"]",
            _ => b"",
        }
    }
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
        .replace('\r', "&#13;")
}
fn xml_char(c: char) -> bool {
    matches!(c,'\t'|'\r'|'\n'|'\u{20}'..='\u{d7ff}'|'\u{e000}'..='\u{fffd}'|'\u{10000}'..='\u{10ffff}')
}
/// Configurable options for CSV / delimited text exports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsvOptions {
    pub no_header: bool,
    pub delimiter: u8,
    pub quote: u8,
    pub null_text: String,
    pub utf8_bom: bool,
    pub crlf: bool,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            no_header: false,
            delimiter: b',',
            quote: b'"',
            null_text: "NULL".into(),
            utf8_bom: false,
            crlf: false,
        }
    }
}

impl CsvOptions {
    pub fn tsv() -> Self {
        Self {
            delimiter: b'\t',
            ..Self::default()
        }
    }
}

/// Format rows into batched multi-row SQL `INSERT INTO ... VALUES (...), (...);` statements.
/// Writes one row per statement for an engine whose `VALUES` takes only one.
pub fn format_multi_row_inserts(
    kind: &crate::config::connection::DatabaseKind,
    table: &str,
    columns: &[crate::db::Column],
    rows: &[Vec<DbValue>],
    batch_size: usize,
) -> Result<String> {
    if rows.is_empty() || columns.is_empty() {
        return Ok(String::new());
    }
    let data = kind.data()?;
    let effective_batch = if data.rules().multiple_rows {
        batch_size.clamp(1, 500)
    } else {
        1
    };
    let target = crate::db::table_identifier(kind, table);
    let col_list = columns
        .iter()
        .map(|c| crate::db::quote_identifier(kind, &c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let mut out = String::new();
    for chunk in rows.chunks(effective_batch) {
        let mut statement = format!("INSERT INTO {target} ({col_list}) VALUES ");
        for (i, row) in chunk.iter().enumerate() {
            if i > 0 {
                statement.push_str(", ");
            }
            let vals = row
                .iter()
                .map(|v| data.stored_literal(v))
                .collect::<Vec<_>>()
                .join(", ");
            statement.push('(');
            statement.push_str(&vals);
            statement.push(')');
        }
        out.push_str(&data.terminated(&data.declared(statement)));
    }
    Ok(out)
}

fn markdown(s: &str) -> String {
    let mut result = String::new();
    for c in s.chars() {
        match c {
            '\n' => result.push_str("<br>"),
            '\r' => result.push_str("&#13;"),
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '|' | '\\' | '*' | '_' | '[' | ']' | '~' | '!' | '\u{60}' => {
                result.push('\\');
                result.push(c)
            }
            _ => result.push(c),
        }
    }
    result
}

#[cfg(test)]
mod format_option_tests {
    use super::*;
    use crate::{config::connection::DatabaseKind, db::Column};

    #[test]
    fn test_should_batch_multi_row_inserts_and_respect_oracle_single_row() -> Result<()> {
        let cols = vec![
            Column { name: "id".into() },
            Column {
                name: "name".into(),
            },
        ];
        let rows = vec![
            vec![DbValue::Int(1), DbValue::Text("a".into())],
            vec![DbValue::Int(2), DbValue::Text("b".into())],
            vec![DbValue::Int(3), DbValue::Null],
        ];
        let pg = format_multi_row_inserts(&DatabaseKind::Postgres, "items", &cols, &rows, 2)?;
        let stmts: Vec<&str> = pg.lines().collect();
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].contains("(1, 'a'), (2, 'b');"));
        assert!(stmts[1].contains("(3, NULL);"));

        let ora = format_multi_row_inserts(&DatabaseKind::Oracle, "items", &cols, &rows, 10)?;
        assert_eq!(ora.lines().count(), 3);
        Ok(())
    }
}

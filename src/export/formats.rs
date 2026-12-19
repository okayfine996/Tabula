//! Formats use one registry for query results, table streams and local jobs.
use std::{io::Write, sync::atomic::AtomicU64};

use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio_util::sync::CancellationToken;

use super::{DbValue, QueryResultSet, export_checkpoint};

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
            Self::Text => "TXT · 制表符",
            Self::Xml => "XML",
            Self::Json => "JSON",
            Self::Ndjson => "NDJSON",
            Self::Parquet => "Parquet",
            Self::Dbf => "DBF · UTF-8",
            Self::Html => "HTML 报表",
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
            .ok_or_else(|| anyhow::anyhow!("未知的导出格式 {ext}"))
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
                    "{} 要求非空、唯一的列名，请为重复的列设置别名 · {col}",
                    self.label()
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
                    "XML 列名不能包含控制字符，请先设置列别名"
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
</style></head><body><h1>{name}</h1><table><thead><tr>"#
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
                            DbValue::Null => " class=\"empty\"",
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

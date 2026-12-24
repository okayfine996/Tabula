//! Decode a selected source once on the import worker. Re-opening a file
//! with different options always rebuilds the preview and column mappings.
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{DbValue, FixedWidths, ImportData, access, document, html, office};
use crate::{
    i18n::{tf, tr},
    local_file::{read_limited, validate_input},
};

const MAX_INPUT: u64 = 256 * 1024 * 1024;
const MAX_CELLS: usize = 8_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextEncoding {
    Utf8,
    Gbk,
    Utf16Le,
    Utf16Be,
    Big5,
    Western,
    Japanese,
}
impl TextEncoding {
    pub const ALL: [Self; 7] = [
        Self::Utf8,
        Self::Gbk,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::Big5,
        Self::Western,
        Self::Japanese,
    ];
    pub fn label(self) -> &'static str {
        self.encoding().name()
    }
    pub(crate) fn encoding(self) -> &'static encoding_rs::Encoding {
        match self {
            Self::Utf8 => encoding_rs::UTF_8,
            Self::Gbk => encoding_rs::GBK,
            Self::Utf16Le => encoding_rs::UTF_16LE,
            Self::Utf16Be => encoding_rs::UTF_16BE,
            Self::Big5 => encoding_rs::BIG5,
            Self::Western => encoding_rs::WINDOWS_1252,
            Self::Japanese => encoding_rs::SHIFT_JIS,
        }
    }
    pub(crate) fn detect(bytes: &[u8], prefix: bool) -> Self {
        if bytes.starts_with(&[0xff, 0xfe]) {
            Self::Utf16Le
        } else if bytes.starts_with(&[0xfe, 0xff]) {
            Self::Utf16Be
        } else if match std::str::from_utf8(bytes) {
            Ok(_) => true,
            Err(error) => prefix && error.error_len().is_none(),
        } {
            Self::Utf8
        } else {
            Self::Gbk
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Format {
    Delimited,
    Html,
    Json,
    JsonLines,
    Xml,
    Workbook,
    Access,
    Dbf,
    Parquet,
    Odbc,
}
impl Format {
    pub fn path(path: &Path) -> Result<Self> {
        Ok(match extension(path).as_str() {
            "csv" | "txt" | "tsv" | "tab" | "psv" | "fwf" | "dat" => Self::Delimited,
            "html" | "htm" => Self::Html,
            "json" => Self::Json,
            "jsonl" | "ndjson" => Self::JsonLines,
            "xml" => Self::Xml,
            "xlsx" | "xlsm" | "xls" | "xlsb" | "ods" | "xla" | "xlam" => Self::Workbook,
            "mdb" | "accdb" => Self::Access,
            "dbf" => Self::Dbf,
            "parquet" | "parq" | "pq" => Self::Parquet,
            _ => bail!(tr("支持 CSV、TSV、TXT、定宽文本、HTML \
                           表格、JSON、NDJSON、XML、Excel、ODS、Access、DBF 与 \
                           Parquet 文件")),
        })
    }
}
fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct FileOptions {
    pub fixed_widths: Option<FixedWidths>,
    pub null_text: Option<String>,
    pub quote: Option<u8>,
    pub encoding: Option<TextEncoding>,
    pub sheet: Option<String>,
    pub delimiter: Option<u8>,
    pub no_header: bool,
    pub empty_null: bool,
    pub skip: usize,
}
impl FileOptions {
    pub(super) fn text_value(&self, text: &str) -> DbValue {
        if self.empty_null && text.is_empty() || self.null_text.as_deref() == Some(text) {
            DbValue::Null
        } else {
            DbValue::Text(text.to_owned())
        }
    }

    pub fn validate(&self, format: Format) -> Result<()> {
        ensure!(self.skip <= 1_000_000, tr("最多跳过 100 万行"));
        ensure!(
            self.sheet.as_ref().is_none_or(|s| s.len() <= 4096),
            tr("工作表名称过长")
        );
        ensure!(
            self.null_text
                .as_ref()
                .is_none_or(|s| !s.is_empty() && s.len() <= 128 && !s.contains(['\0', '\n', '\r'])),
            tr("NULL 标记应为 1 至 128 字节的单行文本")
        );
        ensure!(
            self.fixed_widths.is_none()
                || (format == Format::Delimited && self.delimiter.is_none()),
            tr("定宽模式不使用分隔符")
        );
        if let Some(d) = self.delimiter {
            ensure!(
                (d == b'\t' || d.is_ascii_graphic() || d == b' ')
                    && d != self.quote.unwrap_or(b'"'),
                tr("分隔符应为单个可见 ASCII 字符或制表符，且不能与引号相同")
            );
        }
        ensure!(
            matches!(self.quote, None | Some(b'"' | b'\'')),
            tr("只支持单引号或双引号")
        );
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct FileSettings {
    pub format: Format,
    pub options: FileOptions,
    pub sheets: Vec<String>,
}

pub(super) fn check_size(rows: usize, columns: usize) -> Result<()> {
    ensure!(
        columns <= 16384 && rows.saturating_mul(columns) <= MAX_CELLS,
        tr("导入预览最多支持 16,384 列和 800 万个单元格，请拆分文件")
    );
    Ok(())
}

pub fn load_file(path: &Path, options: FileOptions) -> Result<(ImportData, FileSettings)> {
    let format = Format::path(path)?;
    options.validate(format)?;
    let limit = if format == Format::Html {
        html::MAX_HTML_BYTES
    } else {
        MAX_INPUT
    };
    validate_input(path, limit).with_context(|| {
        tf!(
            "导入预览支持最大 {} MiB 的本地文件，请先拆分文件",
            "The import preview supports local files of at most {} MiB. Split the file first",
            limit / 1024 / 1024
        )
    })?;
    let mut settings = FileSettings {
        format,
        options,
        sheets: Vec::new(),
    };
    let options = &mut settings.options;
    let data = match format {
        Format::Workbook => office::workbook(path, &mut settings)?,
        Format::Access => access::read(path, &mut settings)?,
        Format::Dbf => office::dbf(path, options.encoding)?,
        Format::Parquet => office::parquet(path)?,
        _ => {
            let bytes = read_limited(path, limit)?;
            let enc = *options
                .encoding
                .get_or_insert_with(|| TextEncoding::detect(&bytes, false));
            let text = enc
                .encoding()
                .decode_without_bom_handling_and_without_replacement(&bytes)
                .with_context(|| {
                    tf!(
                        "文件不是有效的 {} 文本，请选择正确的编码",
                        "The file is not valid {} text. Select the correct encoding",
                        enc.label()
                    )
                })?;
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            match format {
                Format::Html => html::read(text, &mut settings)?,
                Format::Delimited if options.fixed_widths.is_some() => options
                    .fixed_widths
                    .as_ref()
                    .context(tr("请填写文本列宽"))?
                    .read(text, options)?,
                Format::Delimited => {
                    options
                        .delimiter
                        .get_or_insert_with(|| match extension(path).as_str() {
                            "tsv" | "tab" => b'\t',
                            "psv" => b'|',
                            _ => detect_delimiter(text, options.quote.unwrap_or(b'"')),
                        });
                    delimited(text, options)?
                }
                Format::Json | Format::JsonLines => {
                    document::json(text, format == Format::JsonLines)?
                }
                Format::Xml => document::xml(text)?,
                _ => bail!(tr("文件不支持文本解码")),
            }
        }
    };
    ensure!(
        !data.columns.is_empty() && !data.rows.is_empty(),
        tr("文件没有数据行")
    );
    check_size(data.rows.len(), data.columns.len())?;
    Ok((data, settings))
}

pub const DELIMITERS: [(u8, &str); 5] = [
    (b',', "逗号"),
    (b'\t', "制表符"),
    (b';', "分号"),
    (b'|', "竖线"),
    (b' ', "空格"),
];

fn detect_delimiter(text: &str, quote: u8) -> u8 {
    // Score only separators outside quoted fields. Prefer a consistent
    // number of fields over extra punctuation inside descriptions.
    let mut winner = (0, 0, b',');
    for &(byte, _) in &DELIMITERS[..4] {
        let mut rdr = csv::ReaderBuilder::new()
            .delimiter(byte)
            .quote(quote)
            .has_headers(false)
            .flexible(true)
            .from_reader(text.as_bytes());
        let mut sample = rdr
            .records()
            .take(16)
            .filter_map(|r| r.ok().map(|r| r.len()));
        let Some(first) = sample.next().filter(|&n| n > 1) else {
            continue;
        };
        let matching = sample.filter(|&n| n == first).count();
        if (matching, first) > (winner.0, winner.1) {
            winner = (matching, first, byte)
        }
    }
    winner.2
}

pub(super) fn headings(values: &[DbValue], no_header: bool) -> Vec<String> {
    values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            let s = if no_header || *value == DbValue::Null {
                String::new()
            } else {
                value.display()
            };
            if s.trim().is_empty() {
                format!("column_{}", i + 1)
            } else {
                s
            }
        })
        .collect()
}

pub(super) fn delimited(text: &str, options: &FileOptions) -> Result<ImportData> {
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(options.delimiter.unwrap_or(b','))
        .quote(options.quote.unwrap_or(b'"'))
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut columns = Vec::new();
    let mut rows = Vec::new();
    for (index, record) in reader.records().enumerate().skip(options.skip) {
        let record = record?;
        if columns.is_empty() {
            columns = if options.no_header {
                (1..=record.len()).map(|i| format!("column_{i}")).collect()
            } else {
                record.iter().map(str::to_string).collect()
            };
            if !options.no_header {
                continue;
            }
        }
        ensure!(
            record.len() == columns.len(),
            tf!(
                "记录 {} 有 {} 列，应为 {} 列，请检查分隔符或引号",
                "Record {} has {} columns instead of {}. Check the delimiter or quotes",
                index + 1,
                record.len(),
                columns.len()
            )
        );
        check_size(rows.len() + 1, columns.len())?;
        rows.push(
            record
                .iter()
                .map(|value| options.text_value(value))
                .collect(),
        );
    }
    ensure!(!rows.is_empty(), tr("没有数据行，请确认首行是否为字段名"));
    Ok(ImportData { columns, rows })
}

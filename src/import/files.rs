//! Decode a selected source once on the import worker. Re-opening a file
//! with different options always rebuilds the preview and column mappings.
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use super::{DbValue, ImportData, document, office};
use crate::local_file::{read_limited, validate_input};

const MAX_INPUT: u64 = 256 * 1024 * 1024;
const MAX_CELLS: usize = 8_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    pub(super) fn encoding(self) -> &'static encoding_rs::Encoding {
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
    fn detect(bytes: &[u8]) -> Self {
        if bytes.starts_with(&[0xff, 0xfe]) {
            Self::Utf16Le
        } else if bytes.starts_with(&[0xfe, 0xff]) {
            Self::Utf16Be
        } else if std::str::from_utf8(bytes).is_ok() {
            Self::Utf8
        } else {
            Self::Gbk
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Delimited,
    Json,
    JsonLines,
    Xml,
    Workbook,
    Dbf,
    Parquet,
    Odbc,
}
impl Format {
    pub fn path(path: &Path) -> Result<Self> {
        Ok(match extension(path).as_str() {
            "csv" | "txt" | "tsv" | "tab" | "psv" => Self::Delimited,
            "json" => Self::Json,
            "jsonl" | "ndjson" => Self::JsonLines,
            "xml" => Self::Xml,
            "xlsx" | "xlsm" | "xls" | "xlsb" | "ods" | "xla" | "xlam" => Self::Workbook,
            "dbf" => Self::Dbf,
            "parquet" | "parq" | "pq" => Self::Parquet,
            _ => bail!("支持 CSV、TSV、TXT、JSON、NDJSON、XML、Excel、ODS、DBF 与 Parquet 文件"),
        })
    }
}
fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

#[derive(Clone, Default, Debug)]
pub struct FileOptions {
    pub encoding: Option<TextEncoding>,
    pub sheet: Option<String>,
    pub delimiter: Option<u8>,
    pub no_header: bool,
    pub empty_null: bool,
    pub skip: usize,
}
#[derive(Clone)]
pub struct FileSettings {
    pub format: Format,
    pub options: FileOptions,
    pub sheets: Vec<String>,
}

pub(super) fn check_size(rows: usize, columns: usize) -> Result<()> {
    ensure!(
        columns <= 16384 && rows.saturating_mul(columns) <= MAX_CELLS,
        "导入预览最多支持 16,384 列和 800 万个单元格，请拆分文件"
    );
    Ok(())
}

pub fn load_file(path: &Path, options: FileOptions) -> Result<(ImportData, FileSettings)> {
    let format = Format::path(path)?;
    validate_input(path, MAX_INPUT).context("导入预览支持最大 256 MiB 的本地文件，请先拆分文件")?;
    let mut settings = FileSettings {
        format,
        options,
        sheets: Vec::new(),
    };
    let options = &mut settings.options;
    let data = match format {
        Format::Workbook => office::workbook(path, &mut settings)?,
        Format::Dbf => office::dbf(path, options.encoding)?,
        Format::Parquet => office::parquet(path)?,
        _ => {
            let bytes = read_limited(path, MAX_INPUT)?;
            let enc = *options
                .encoding
                .get_or_insert_with(|| TextEncoding::detect(&bytes));
            let text = enc
                .encoding()
                .decode_without_bom_handling_and_without_replacement(&bytes)
                .with_context(|| {
                    format!("文件不是有效的 {} 文本，请选择正确的编码", enc.label())
                })?;
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            match format {
                Format::Delimited => {
                    options
                        .delimiter
                        .get_or_insert_with(|| match extension(path).as_str() {
                            "tsv" | "tab" => b'\t',
                            "psv" => b'|',
                            _ => detect_delimiter(text),
                        });
                    delimited(text, options)?
                }
                Format::Json | Format::JsonLines => {
                    document::json(text, format == Format::JsonLines)?
                }
                Format::Xml => document::xml(text)?,
                _ => unreachable!(),
            }
        }
    };
    ensure!(
        !data.columns.is_empty() && !data.rows.is_empty(),
        "文件没有数据行"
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

fn detect_delimiter(text: &str) -> u8 {
    // Score only separators outside quoted fields. Prefer a consistent
    // number of fields over extra punctuation inside descriptions.
    let mut winner = (0, 0, b',');
    for &(byte, _) in &DELIMITERS[..4] {
        let mut rdr = csv::ReaderBuilder::new()
            .delimiter(byte)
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
            "记录 {} 有 {} 列，应为 {} 列，请检查分隔符或引号",
            index + 1,
            record.len(),
            columns.len()
        );
        check_size(rows.len() + 1, columns.len())?;
        rows.push(
            record
                .iter()
                .map(|value| {
                    if options.empty_null && value.is_empty() {
                        DbValue::Null
                    } else {
                        DbValue::Text(value.to_string())
                    }
                })
                .collect(),
        );
    }
    ensure!(!rows.is_empty(), "没有数据行，请确认首行是否为字段名");
    Ok(ImportData { columns, rows })
}

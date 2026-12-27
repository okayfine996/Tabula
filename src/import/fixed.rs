//! Fixed-width records use Unicode scalar offsets after text decoding.
//! An explicit final star takes all remaining characters, including an empty tail.
use std::{fmt, num::NonZeroUsize, str::FromStr};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{
    DbValue, ImportData,
    files::{FileOptions, check_size, headings},
};
use crate::i18n::{tf, tr};

const MAX_RECORD: usize = 1_048_576;
const MAX_SPEC: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FixedWidths {
    widths: Vec<NonZeroUsize>,
    tail: bool,
}

impl FromStr for FixedWidths {
    type Err = anyhow::Error;
    fn from_str(text: &str) -> Result<Self> {
        ensure!(!text.is_empty(), tr("请填写每列的宽度，例如 4,8,12,*"));
        ensure!(text.len() <= MAX_SPEC, tr("列宽的文本不能超过 4096 字节"));
        let mut widths = Vec::new();
        let mut total = 0usize;
        let mut tail = false;
        for token in text.split([',', '，']).map(str::trim) {
            ensure!(!tail, tr("星号只能出现在最后一列"));
            if token == "*" {
                tail = true;
                continue;
            }
            ensure!(
                token.bytes().all(|b| b.is_ascii_digit()),
                tr("列宽请填写正整数，用逗号分隔")
            );
            let n = token
                .parse::<NonZeroUsize>()
                .context(tr("列宽必须是正整数"))?;
            total = total.saturating_add(n.get());
            ensure!(
                total <= MAX_RECORD,
                tf!(
                    "每行总宽度不能超过 {MAX_RECORD} 个字符",
                    "The total width per row must not exceed {MAX_RECORD} characters"
                )
            );
            widths.push(n);
        }
        ensure!(!widths.is_empty(), tr("请指定至少一列的宽度"));
        Ok(Self { widths, tail })
    }
}

impl TryFrom<String> for FixedWidths {
    type Error = anyhow::Error;
    fn try_from(value: String) -> Result<Self> {
        value.parse()
    }
}

impl From<FixedWidths> for String {
    fn from(value: FixedWidths) -> Self {
        value.to_string()
    }
}

impl fmt::Display for FixedWidths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, width) in self.widths.iter().enumerate() {
            if i != 0 {
                f.write_str(",")?;
            }
            write!(f, "{width}")?;
        }
        if self.tail {
            f.write_str(",*")?;
        }
        Ok(())
    }
}

impl FixedWidths {
    pub(crate) fn preview(&self, line: &str) -> Result<Vec<String>> {
        self.fields(line, &FileOptions::default())
            .map(|row| row.iter().map(DbValue::display).collect())
    }
    fn fields(&self, line: &str, options: &FileOptions) -> Result<Vec<DbValue>> {
        let mut remaining = line;
        let mut row = Vec::with_capacity(self.widths.len().saturating_add(usize::from(self.tail)));
        for (index, width) in self.widths.iter().enumerate() {
            let mut chars = remaining.chars();
            ensure!(
                chars.nth(width.get().saturating_sub(1)).is_some(),
                tf!(
                    "第 {} 列不足 {width} 个字符",
                    "Column {} has fewer than {width} characters",
                    index.saturating_add(1)
                )
            );
            let suffix = chars.as_str();
            let length = remaining.len().saturating_sub(suffix.len());
            let value = remaining.get(..length).context(tr("无法定位文本字段"))?;
            row.push(options.text_value(value.trim_matches(' ')));
            remaining = suffix;
        }
        if self.tail {
            row.push(options.text_value(remaining.trim_matches(' ')));
        } else {
            ensure!(
                remaining.is_empty(),
                tr("行末有多余字符，请调整列宽或在末尾添加 ,*")
            );
        }
        Ok(row)
    }

    pub(super) fn read(&self, text: &str, options: &FileOptions) -> Result<ImportData> {
        let headings_options = FileOptions::default();
        let mut columns = Vec::new();
        let mut rows = Vec::new();
        for (index, line) in text.lines().enumerate().skip(options.skip) {
            ensure!(
                line.len() <= MAX_RECORD.saturating_mul(4),
                tf!(
                    "第 {} 行过长",
                    "Line {} is too long",
                    index.saturating_add(1)
                )
            );
            let row = self
                .fields(
                    line,
                    if columns.is_empty() && !options.no_header {
                        &headings_options
                    } else {
                        options
                    },
                )
                .with_context(|| {
                    tf!(
                        "定宽文本第 {} 行",
                        "Fixed-width text line {}",
                        index.saturating_add(1)
                    )
                })?;
            if columns.is_empty() {
                columns = headings(&row, options.no_header);
                if !options.no_header {
                    continue;
                }
            }
            check_size(rows.len().saturating_add(1), columns.len())?;
            rows.push(row);
        }
        ensure!(!rows.is_empty(), tr("没有数据行，请检查跳过行数和表头设置"));
        Ok(ImportData { columns, rows })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_split_by_character_and_preserve_leading_zeroes() -> Result<()> {
        let widths = "3， 4, *".parse::<FixedWidths>()?;
        assert_eq!(widths.to_string(), "3,4,*");
        let options = FileOptions {
            skip: 1,
            empty_null: true,
            ..Default::default()
        };
        let data = widths.read(
            "说明\r\nID 城市  备注\r\n003香港  🛥\r\n012東京  \r\n",
            &options,
        )?;
        assert_eq!(data.columns, ["ID", "城市", "备注"]);
        assert_eq!(
            data.rows[0],
            [
                DbValue::Text("003".into()),
                DbValue::Text("香港".into()),
                DbValue::Text("🛥".into())
            ]
        );
        assert_eq!(data.rows[1][2], DbValue::Null);
        Ok(())
    }

    #[test]
    fn test_should_reject_ambiguous_or_truncated_fixed_records() -> Result<()> {
        for spec in [
            "",
            ",7",
            "1,,2",
            "0",
            "1,-1",
            "*,1",
            "*",
            "1,*,*",
            "1,1048576",
            "5.0",
        ] {
            assert!(spec.parse::<FixedWidths>().is_err(), "{spec}");
        }
        let widths = "2,2".parse::<FixedWidths>()?;
        for text in ["AABB\n123", "AABB\n12345"] {
            let error = widths
                .read(text, &FileOptions::default())
                .err()
                .context("expected width mismatch")?;
            assert!(error.to_string().contains("第 2 行"));
        }
        Ok(())
    }
}

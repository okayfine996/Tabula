//! Page boundaries are *byte* offsets into the unmodified original.
//! A search may cross a page. A replacement only splices the visible range.
use std::ops::Range;

use anyhow::{Context as _, Result, ensure};

use super::{BYTES_PER_PAGE, DatabaseKind, DbValue, TEXT_PER_PAGE, files::Format};
use crate::{
    db::schema::TableColumn,
    i18n::{tf, tr},
};

#[derive(Clone, Copy)]
pub(super) enum Content<'a> {
    Binary(&'a [u8]),
    Text(&'a str),
}

impl<'a> Content<'a> {
    pub(super) fn new(value: &'a DbValue, binary: bool) -> Self {
        match value {
            DbValue::Bytes(bytes) => Self::Binary(bytes),
            DbValue::Text(s) | DbValue::Json(s) | DbValue::DateTime(s) => Self::Text(s),
            _ if binary => Self::Binary(&[]),
            _ => Self::Text(""),
        }
    }

    pub(super) fn bytes(self) -> &'a [u8] {
        match self {
            Self::Binary(b) => b,
            Self::Text(s) => s.as_bytes(),
        }
    }
    pub(super) fn binary(self) -> bool {
        matches!(self, Self::Binary(_))
    }
    fn step(self) -> usize {
        if self.binary() {
            BYTES_PER_PAGE
        } else {
            TEXT_PER_PAGE
        }
    }
    pub(super) fn pages(self) -> usize {
        self.bytes().len().div_ceil(self.step()).max(1)
    }
    pub(super) fn range(self, page: usize) -> Range<usize> {
        let start = page.min(self.pages() - 1) * self.step();
        let end = (start + self.step()).min(self.bytes().len());
        match self {
            Self::Binary(_) => start..end,
            Self::Text(s) => s.floor_char_boundary(start)..s.floor_char_boundary(end),
        }
    }
    pub(super) fn page_at(self, offset: usize) -> usize {
        let page = (offset / self.step()).min(self.pages() - 1);
        if offset >= self.range(page).end {
            (page + 1).min(self.pages() - 1)
        } else {
            page
        }
    }

    pub(super) fn editor(self, page: usize) -> String {
        let range = self.range(page);
        match self {
            Self::Text(s) => s[range].to_string(),
            Self::Binary(b) => b[range]
                .chunks(16)
                .map(|line| {
                    line.iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
    pub(super) fn replace(
        self,
        page: usize,
        input: &str,
        format: Format,
        kind: &DatabaseKind,
        field: &TableColumn,
    ) -> Result<DbValue> {
        let mut bytes = self.bytes().to_vec();
        let range = self.range(page);
        match self {
            Self::Binary(_) => {
                bytes.splice(range, unhex(input)?);
            }
            Self::Text(_) => {
                bytes.splice(range, input.bytes());
            }
        }
        format.decode(bytes, kind, field, false)
    }

    pub(super) fn find(self, needle: &[u8], start: usize, back: bool) -> Option<Range<usize>> {
        let data = self.bytes();
        if needle.is_empty() || needle.len() > data.len() {
            return None;
        }
        let start = start.min(data.len());
        let pos = if back {
            // Match by start offset even when hits overlap, e.g. "aba" in "ababa".
            let end = start.saturating_add(needle.len() - 1).min(data.len());
            let finder = memchr::memmem::FinderRev::new(needle);
            finder.rfind(&data[..end]).or_else(|| finder.rfind(data))
        } else {
            let finder = memchr::memmem::Finder::new(needle);
            finder
                .find(&data[start..])
                .map(|i| start + i)
                .or_else(|| finder.find(data))
        }?;
        Some(pos..pos + needle.len())
    }
}

pub(super) fn unhex(input: &str) -> Result<Vec<u8>> {
    let raw = input.trim();
    let raw = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .unwrap_or(raw);
    let hex = raw
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect::<String>();
    ensure!(
        hex.len().is_multiple_of(2) && hex.is_ascii(),
        tr("每个字节需要两位十六进制数字")
    );
    (0..hex.len())
        .step_by(2)
        .map(|i| {
            let pair = &hex[i..i + 2];
            ensure!(
                pair.as_bytes().iter().all(u8::is_ascii_hexdigit),
                tf!(
                    "第 {} 字节不是有效的十六进制数",
                    "Byte {} is not a valid hex number",
                    i / 2 + 1
                )
            );
            u8::from_str_radix(pair, 16).context(tr("十六进制数字无效"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::{
        BYTES_PER_PAGE, Content, DatabaseKind as Db, DbValue, Format, TEXT_PER_PAGE, TableColumn,
        unhex,
    };

    fn field(ty: &str) -> TableColumn {
        TableColumn {
            name: "data".into(),
            data_type: ty.into(),
            nullable: true,
            primary_key: false,
            default_value: None,
            extra: String::new(),
            comment: None,
        }
    }
    #[test]
    fn page_edits_preserve_unseen_binary_and_support_overlapping_search() -> Result<()> {
        let mut data = vec![0xff; BYTES_PER_PAGE - 1];
        data.extend_from_slice(b"ababa");
        data.extend(vec![0x01; BYTES_PER_PAGE]);
        let parts = Content::Binary(&data);
        let first = parts.find(b"aba", 0, false).unwrap();
        assert_eq!(parts.page_at(first.start), 0);
        let second = parts.find(b"aba", first.start + 1, false).unwrap();
        assert_eq!(second.start, first.start + 2);
        assert_eq!(parts.page_at(second.start), 1);
        assert_eq!(parts.find(b"aba", second.start, true), Some(first.clone()));
        assert_eq!(parts.find(b"aba", first.start, true), Some(second));
        assert_eq!(parts.find(b"aba", data.len(), false), Some(first));
        assert!(parts.find(b"abc", 0, false).is_none());
        assert_eq!(unhex("0X00 ff\n88")?, vec![0, 255, 136]);
        for bad in ["1", "abc", "a二", "zz", "+1"] {
            assert!(unhex(bad).is_err());
        }
        assert_eq!(unhex(&parts.editor(1))?, data[parts.range(1)]);
        let edited = parts.replace(
            1,
            "de ad be ef",
            Format::Bytes,
            &Db::Postgres,
            &field("bytea"),
        )?;
        data.splice(BYTES_PER_PAGE..2 * BYTES_PER_PAGE, [0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(edited, DbValue::Bytes(data));
        Ok(())
    }

    #[test]
    fn utf8_search_crosses_page_breaks_and_json_validation_uses_the_whole_value() -> Result<()> {
        let text = format!("{}🙂世界", "a".repeat(TEXT_PER_PAGE - 1));
        let data = Content::Text(&text);
        let hit = data.find("🙂世".as_bytes(), 0, false).unwrap();
        assert_eq!(data.page_at(hit.start), 1);
        assert_eq!(data.editor(1), "🙂世界");
        assert_eq!(
            data.page_at(data.find("a🙂".as_bytes(), 0, false).unwrap().start),
            0
        );
        let text = format!("{{\"a\":\"{}🙂\"}}", "a".repeat(TEXT_PER_PAGE));
        let data = Content::Text(&text);
        let replace = |s| data.replace(1, s, Format::Json, &Db::Postgres, &field("json"));
        assert!(replace("缺结束符").is_err());
        assert_eq!(
            replace("改\"}")?,
            DbValue::Json(format!("{}改\"}}", &text[..TEXT_PER_PAGE]))
        );
        let raw = "\u{feff}NULL";
        assert_eq!(
            Content::Text("").replace(0, raw, Format::Utf8, &Db::Postgres, &field("text"))?,
            DbValue::Text(raw.into())
        );
        Ok(())
    }
}

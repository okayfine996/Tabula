//! Offline HTML table reader. A streaming tokenizer decodes entities and
//! optional closing tags without instantiating a browser or following links.
use std::{cell::RefCell, mem};

use anyhow::{Context, Result, bail, ensure};
use html5ever::tokenizer::{
    BufferQueue, StartTag, Tag, Token, TokenSink, TokenSinkResult, Tokenizer, states::RawKind,
};

use super::{
    DbValue, ImportData,
    files::{FileOptions, FileSettings, check_size, headings},
};
use crate::i18n::{tf, tr};

pub(super) const MAX_HTML_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TABLES: usize = 128;
const MAX_ROWS: usize = 200_000;
const MAX_CELLS: usize = 2_000_000;
const MAX_EXPANDED_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug)]
struct Cell {
    text: String,
    null: bool,
    across: usize,
    down: usize,
}

fn attr<'a>(tag: &'a Tag, key: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|a| &*a.name.local == key)
        .map(|a| a.value.as_ref())
}

impl Cell {
    fn from_tag(tag: &Tag) -> Result<Self> {
        let span = |name| -> Result<usize> {
            let Some(value) = attr(tag, name) else {
                return Ok(1);
            };
            let count = value
                .trim()
                .parse::<usize>()
                .with_context(|| tf!("无效的 {name}", "Invalid {name}"))?;
            ensure!(
                (1..=16384).contains(&count),
                tf!(
                    "HTML {name} 必须为 1 到 16384",
                    "HTML {name} must be 1 to 16384"
                )
            );
            Ok(count)
        };
        Ok(Self {
            text: String::new(),
            null: attr(tag, "data-tabula-null") == Some("true"),
            across: span("colspan")?,
            down: span("rowspan")?,
        })
    }
}

#[derive(Default, Debug)]
struct Table {
    label: String,
    caption: String,
    preserve: bool,
    rows: Vec<Vec<Cell>>,
}

impl Table {
    fn label(&self, number: usize) -> String {
        let title = if self.caption.trim().is_empty() {
            &self.label
        } else {
            &self.caption
        };
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut name = tf!("表 {number}", "Table {number}");
        if !title.is_empty() {
            name.push_str(" · ");
            name.extend(title.chars().take(50));
        }
        name
    }

    fn expand(self, options: &FileOptions) -> Result<ImportData> {
        let count = self.rows.len();
        let mut slots = vec![Vec::<Option<DbValue>>::new(); count];
        let mut width = 0;
        let mut bytes = 0usize;
        for (index, cells) in self.rows.into_iter().enumerate() {
            let mut col = 0usize;
            for cell in cells {
                while slots
                    .get(index)
                    .and_then(|r| r.get(col))
                    .is_some_and(Option::is_some)
                {
                    col = col.saturating_add(1);
                }
                let end = col.saturating_add(cell.across);
                let bottom = index.saturating_add(cell.down);
                check_size(count, end)?;
                ensure!(
                    count.saturating_mul(end) <= MAX_CELLS,
                    tr("HTML 表格展开后超过 200 万格")
                );
                let span = cell.down.saturating_mul(cell.across);
                bytes = bytes.saturating_add(cell.text.len().saturating_mul(span));
                ensure!(
                    bytes <= MAX_EXPANDED_BYTES,
                    tr("合并单元格展开后文本超过 128 MiB")
                );
                let text = if self.preserve {
                    &cell.text
                } else {
                    cell.text.trim()
                };
                for (offset, row) in slots
                    .get_mut(index..bottom)
                    .context(tr("合并单元格超出了表格末行"))?
                    .iter_mut()
                    .enumerate()
                {
                    let value = if cell.null {
                        DbValue::Null
                    } else if !options.no_header && index.saturating_add(offset) == options.skip {
                        DbValue::Text(text.to_owned())
                    } else {
                        options.text_value(text)
                    };
                    if row.len() < end {
                        row.resize(end, None);
                    }
                    for slot in row.get_mut(col..end).context(tr("HTML 列范围无效"))? {
                        ensure!(slot.is_none(), tr("HTML 合并单元格重叠"));
                        *slot = Some(value.clone());
                    }
                }
                width = width.max(end);
                col = end;
            }
        }
        let mut columns = Vec::new();
        let mut rows = Vec::new();
        for mut row in slots.into_iter().skip(options.skip) {
            row.resize(width, None);
            let values = row
                .into_iter()
                .map(|v| v.unwrap_or(DbValue::Null))
                .collect::<Vec<_>>();
            if columns.is_empty() {
                columns = headings(&values, options.no_header);
                if !options.no_header {
                    continue;
                }
            }
            rows.push(values);
        }
        ensure!(
            !rows.is_empty(),
            tr("此 HTML 表格没有数据行，请调整表头或跳过行数")
        );
        Ok(ImportData { columns, rows })
    }
}

#[derive(Debug, Default)]
struct Reader {
    raw: Option<String>,
    templates: usize,
    depth: usize,
    tables: Vec<Table>,
    table: Table,
    caption: bool,
    row: Vec<Cell>,
    cell: Option<Cell>,
    cells: usize,
    rows: usize,
}

impl Reader {
    fn finish_cell(&mut self) {
        if let Some(cell) = self.cell.take() {
            self.row.push(cell);
        }
    }

    fn finish_row(&mut self) -> Result<()> {
        self.finish_cell();
        if !self.row.is_empty() {
            self.rows = self.rows.saturating_add(1);
            ensure!(self.rows <= MAX_ROWS, tr("HTML 文件总行数超过 20 万"));
            self.table.rows.push(mem::take(&mut self.row));
        }
        Ok(())
    }

    fn finish_table(&mut self) -> Result<()> {
        self.finish_row()?;
        let table = mem::take(&mut self.table);
        self.caption = false;
        if !table.rows.is_empty() {
            ensure!(
                self.tables.len() < MAX_TABLES,
                tr("HTML 文件包含超过 128 张表格")
            );
            self.tables.push(table);
        }
        Ok(())
    }

    fn characters(&mut self, value: &str) -> Result<()> {
        if self.depth == 1 && self.raw.is_none() && self.templates == 0 {
            if let Some(cell) = &mut self.cell {
                ensure!(
                    cell.text.len().saturating_add(value.len()) <= 4 * 1024 * 1024,
                    tr("HTML 单元格超过 4 MiB")
                );
                cell.text.push_str(value);
            } else if self.caption && self.table.caption.len() < 1024 {
                self.table.caption.extend(value.chars().take(256));
            }
        }
        Ok(())
    }

    fn tag(&mut self, tag: Tag) -> Result<TokenSinkResult<()>> {
        let name: &str = tag.name.as_ref();
        let start = tag.kind == StartTag;
        if let Some(ignored) = &self.raw {
            if !start && ignored == name {
                self.raw = None;
            }
            return Ok(TokenSinkResult::Continue);
        }
        if start {
            let raw = match name {
                "script" => Some(RawKind::ScriptData),
                "style" | "iframe" | "noscript" | "noembed" | "xmp" => Some(RawKind::Rawtext),
                "title" | "textarea" => Some(RawKind::Rcdata),
                _ => None,
            };
            if let Some(kind) = raw {
                self.raw = Some(name.to_owned());
                return Ok(TokenSinkResult::RawData(kind));
            }
        }
        if name == "template" {
            self.templates = if start {
                self.templates.saturating_add(1)
            } else {
                self.templates.saturating_sub(1)
            };
            ensure!(self.templates <= 64, tr("HTML 模板嵌套过深"));
        }
        if self.templates > 0 {
            return Ok(TokenSinkResult::Continue);
        }
        if name == "table" {
            if start {
                self.depth = self.depth.saturating_add(1);
                ensure!(self.depth <= 64, tr("HTML 表格嵌套过深"));
                if self.depth == 1 {
                    self.table.label = attr(&tag, "aria-label")
                        .or_else(|| attr(&tag, "id"))
                        .unwrap_or_default()
                        .chars()
                        .take(128)
                        .collect();
                    self.table.preserve = attr(&tag, "data-tabula-preserve") == Some("true");
                }
            } else {
                if self.depth == 1 {
                    self.finish_table()?;
                }
                self.depth = self.depth.saturating_sub(1);
            }
        } else if self.depth == 1 {
            match name {
                "caption" => self.caption = start,
                "thead" | "tbody" | "tfoot" | "tr" => {
                    self.caption = false;
                    self.finish_row()?;
                }
                "td" | "th" => {
                    self.finish_cell();
                    if start {
                        self.cells = self.cells.saturating_add(1);
                        ensure!(self.cells <= MAX_CELLS, tr("HTML 文件超过 200 万个单元格"));
                        self.cell = Some(Cell::from_tag(&tag)?);
                    }
                }
                "br" if start => self.characters("\n")?,
                "p" | "div" | "li" if !start => self.characters("\n")?,
                _ => {}
            }
        }
        Ok(TokenSinkResult::Continue)
    }

    fn consume(&mut self, token: Token) -> Result<TokenSinkResult<()>> {
        match token {
            Token::TagToken(tag) => return self.tag(tag),
            Token::CharacterTokens(text) => self.characters(&text)?,
            Token::NullCharacterToken => bail!(tr("HTML 不能包含 NUL 字符")),
            Token::EOFToken => self.finish_table()?,
            _ => {}
        }
        Ok(TokenSinkResult::Continue)
    }
}

struct Sink(RefCell<Result<Reader>>);
impl TokenSink for Sink {
    type Handle = ();

    fn process_token(&self, token: Token, line: u64) -> TokenSinkResult<()> {
        let mut result = self.0.borrow_mut();
        if let Ok(reader) = result.as_mut() {
            match reader.consume(token) {
                Ok(next) => return next,
                Err(error) => {
                    *result = Err(error.context(tf!("HTML 第 {line} 行", "HTML line {line}")))
                }
            }
        }
        // Non-tag tokens (including EOF) must always acknowledge Continue.
        // Once the first error has been captured, ignore all subsequent input.
        TokenSinkResult::Continue
    }
}

pub(super) fn read(text: &str, settings: &mut FileSettings) -> Result<ImportData> {
    let queue = BufferQueue::default();
    queue.push_back(text.into());
    let tokenizer = Tokenizer::new(
        Sink(RefCell::new(Ok(Reader::default()))),
        Default::default(),
    );
    let _ = tokenizer.feed(&queue);
    tokenizer.end();
    let tables = tokenizer.sink.0.into_inner()?.tables;
    ensure!(!tables.is_empty(), tr("HTML 文件中未找到包含数据的表格"));
    settings.sheets = tables
        .iter()
        .enumerate()
        .map(|(i, t)| t.label(i.saturating_add(1)))
        .collect();
    let options = &mut settings.options;
    let index = if let Some(name) = &options.sheet {
        settings
            .sheets
            .iter()
            .position(|s| s == name)
            .context(tr("HTML 文件的表格已更改，请重新选择"))?
    } else {
        tables
            .iter()
            .position(|t| t.rows.len() > 1)
            .unwrap_or_default()
    };
    options.sheet = settings.sheets.get(index).cloned();
    let table = tables
        .into_iter()
        .nth(index)
        .context(tr("没有选中 HTML 表格"))?;
    if table.rows.len() == 1 && options.skip == 0 {
        options.no_header = true;
    }
    table.expand(options)
}

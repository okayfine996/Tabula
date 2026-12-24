//! How an exported data dictionary looks and what it contains.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::i18n::tr;

const MAX_TITLE: usize = 200;
const MAX_NOTE: usize = 4_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Theme {
    #[default]
    Teal,
    Blue,
    /// No colored areas, for black-and-white printers.
    Plain,
}

impl Theme {
    pub const ALL: [Self; 3] = [Self::Teal, Self::Blue, Self::Plain];

    pub fn label(self) -> &'static str {
        match self {
            Self::Teal => tr("青绿"),
            Self::Blue => tr("海蓝"),
            Self::Plain => tr("黑白打印"),
        }
    }

    /// The accent and the background of table headings, as CSS colors.
    pub fn colors(self) -> (&'static str, &'static str) {
        match self {
            Self::Teal => ("#007668", "#edf5f4"),
            Self::Blue => ("#1d5fa8", "#ebf2fa"),
            Self::Plain => ("#222222", "#ffffff"),
        }
    }
}

/// A part of the dictionary that a template can leave out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Part {
    Defaults,
    References,
    Comments,
    Indexes,
    ForeignKeys,
    Definitions,
    Others,
}

impl Part {
    pub const ALL: [Self; 7] = [
        Self::Defaults,
        Self::References,
        Self::Comments,
        Self::Indexes,
        Self::ForeignKeys,
        Self::Definitions,
        Self::Others,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Defaults => tr("默认值"),
            Self::References => tr("引用"),
            Self::Comments => tr("注释"),
            Self::Indexes => tr("索引"),
            Self::ForeignKeys => tr("外键"),
            Self::Definitions => tr("定义"),
            Self::Others => tr("其他对象"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Template {
    pub theme: Theme,
    /// Empty uses the name of the connection.
    pub title: String,
    pub note: String,
    pub hidden: Vec<Part>,
}

impl Template {
    pub fn shows(&self, part: Part) -> bool {
        !self.hidden.contains(&part)
    }

    pub fn toggle(&mut self, part: Part) {
        if self.shows(part) {
            self.hidden.push(part);
        } else {
            self.hidden.retain(|p| *p != part);
        }
    }

    /// # Errors
    /// Returns an error when a text is too long.
    pub fn validate(&self) -> Result<()> {
        ensure!(self.title.len() <= MAX_TITLE, tr("标题最多 200 字节"));
        ensure!(self.note.len() <= MAX_NOTE, tr("说明最多 4000 字节"));
        Ok(())
    }
}

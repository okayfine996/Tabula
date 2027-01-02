//! Bounded text already visible to the user. Collecting it never executes SQL.
use crate::{
    ai::{Part, PartSource},
    i18n::{by_locale, tr},
};

/// Which existing editor output the user chose to attach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    Diagnostics,
    Failure,
    Plan,
}

impl Evidence {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Diagnostics => by_locale("SQL 诊断", "SQL diagnostics"),
            Self::Failure => by_locale("上次查询错误", "Last query error"),
            Self::Plan => tr("执行计划"),
        }
    }

    pub(crate) fn limit(self) -> usize {
        match self {
            Self::Diagnostics => 4_000,
            Self::Failure => 2_000,
            Self::Plan => 16_000,
        }
    }

    /// The preview keeps precisely this excerpt, including any truncation notice.
    pub(crate) fn excerpt(self, text: &str) -> String {
        match text.char_indices().nth(self.limit()) {
            Some((end, _)) => {
                let mut visible = text.get(..end).unwrap_or_default().to_owned();
                visible.push_str(tr("\n（后面的内容已省略）"));
                visible
            }
            None => text.to_owned(),
        }
    }

    pub(crate) fn part(self, excerpt: String) -> Part {
        let (source, heading) = match self {
            Self::Diagnostics => (
                PartSource::Diagnostics,
                by_locale("\n\nSQL 诊断\n", "\n\nSQL diagnostics\n"),
            ),
            Self::Failure => (PartSource::Failure, tr("\n\n错误信息\n")),
            Self::Plan => (PartSource::Plan, tr("\n\n执行计划\n")),
        };
        Part::new(source, excerpt).after(heading)
    }
}

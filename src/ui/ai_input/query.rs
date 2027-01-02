//! Quote an explicitly chosen SQL buffer from the same open connection.
//! A cheap copy-on-write editor snapshot catches edits even when the byte length stays the same.
use std::{
    fmt::{self, Debug, Formatter, Write as _},
    ops::Range,
};

use anyhow::{Result, ensure};
use gpui_kit::component::input::Rope;

use super::*;
use crate::{config::ai::Consent, studio::assistant::inline::MAX_SELECTIONS};

#[derive(Clone, PartialEq, Eq)]
pub(in crate::ui) struct Query {
    pub(super) id: EntityId,
    pub(super) title: String,
    document: Rope,
    selections: Vec<Range<usize>>,
    /// The cursor matters only when quoting the current statement with @editor.
    cursor: Option<usize>,
}

impl Debug for Query {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Query")
            .field("id", &self.id)
            .field("bytes", &self.document.len())
            .field("selections", &self.selections)
            .finish_non_exhaustive()
    }
}

fn missing_sql() -> &'static str {
    tr("此连接没有可引用的 SQL，请先在查询中选择语句")
}

impl Query {
    pub(super) fn kind(&self) -> &'static str {
        if !self.selections.is_empty() {
            by_locale("查询选区", "Query selection")
        } else {
            by_locale("查询全文", "Full query")
        }
    }

    fn describe(tab: &QueryTab, cx: &App) -> Self {
        let editor = tab.state.read(cx);
        // The primary caret may be empty while other cursors select private fragments.
        // Keep a sentinel above the limit so no oversized selection falls back to full SQL.
        let mut selections = editor
            .selections()
            .into_iter()
            .filter_map(|(range, _)| (!range.is_empty()).then_some(range))
            .take(MAX_SELECTIONS + 1)
            .collect::<Vec<_>>();
        selections.sort_unstable_by_key(|range| range.start);
        Self {
            id: tab.state.entity_id(),
            title: tab.panel.read(cx).document_label().1,
            document: editor.text().clone(),
            selections,
            cursor: None,
        }
    }

    pub(super) fn snapshot(&self, owner: &impl Composer, cx: &App) -> Result<String> {
        let missing = by_locale(
            "查询标签或选区已更改，请重新选择。",
            "The tab or selection changed. Select it again.",
        );
        let workspace = owner.owner().upgrade().context(missing)?;
        let workspace = workspace.read(cx);
        if self.cursor.is_some() {
            ensure!(
                owner.offers_editor_sql()
                    && workspace.editor_matches(owner.target_config())
                    && workspace.editor_query(cx).as_ref() == Some(self),
                missing
            );
            return self.editor_sql(workspace, cx);
        }
        let tab = workspace
            .reference_tabs(owner, cx)
            .find(|tab| tab.state.entity_id() == self.id)
            .context(missing)?;
        ensure!(*self == Self::describe(tab, cx), missing);
        self.text()
    }

    fn editor_sql(&self, workspace: &Workspace, cx: &App) -> Result<String> {
        if !self.selections.is_empty() {
            return self.text();
        }
        let scope = workspace.current_scope(cx).context(missing_sql())?;
        let sql = scope.sql().context(missing_sql())?.trim();
        Ok(sql.to_owned())
    }

    /// The selected text. `None` when nothing is selected.
    pub(super) fn selected_sql(&self) -> Result<Option<String>> {
        if self.selections.is_empty() {
            return Ok(None);
        }
        self.text().map(Some)
    }

    fn text(&self) -> Result<String> {
        ensure!(
            self.selections.len() <= MAX_SELECTIONS,
            tf!(
                "一次最多引用 {MAX_SELECTIONS} 个 SQL 选区。",
                "Select at most {MAX_SELECTIONS} SQL ranges per reference."
            )
        );
        let bytes = if self.selections.is_empty() {
            self.document.len()
        } else {
            self.selections
                .iter()
                .fold(0usize, |bytes, range| bytes.saturating_add(range.len()))
        };
        ensure!(
            bytes <= MAX_SQL * 4,
            by_locale(
                "查询过长，请先选择需要的部分。",
                "This query is too long. Select a smaller range."
            )
        );
        let mut text = String::with_capacity(bytes);
        if self.selections.is_empty() {
            write!(text, "{}", self.document)?;
        } else {
            for range in &self.selections {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                let part = self.document.try_slice(range.clone()).context(by_locale(
                    "所选的 SQL 已更改，请重新选择。",
                    "The SQL selection changed. Select it again.",
                ))?;
                write!(text, "{part}")?;
            }
        }
        ensure!(
            !text.trim().is_empty(),
            by_locale("查询内容为空。", "This query is empty.")
        );
        Ok(text)
    }
}

impl Workspace {
    pub(super) fn editor_matches(&self, target: &ConnectionConfig) -> bool {
        self.session.active.as_ref().is_some_and(|active| {
            active.config.is_same_target(target)
                && Consent::target_key(&active.config) == Consent::target_key(target)
        })
    }

    /// Browsing completions never splits the SQL or materializes selected text.
    pub(super) fn editor_query(&self, cx: &App) -> Option<Query> {
        if !self.offers_ai() {
            return None;
        }
        let tab = self.sql_tab()?;
        let editor = tab.state.read(cx);
        if tab.connection()? != self.session.id()? || editor.text().len() == 0 {
            return None;
        }
        let mut query = Query::describe(tab, cx);
        query.cursor = Some(editor.cursor());
        Some(query)
    }

    /// The keyboard shortcut and @editor share the same selection and size limits.
    pub(in crate::ui) fn sql_for_agent(&self, cx: &App) -> Result<String> {
        self.editor_query(cx)
            .context(missing_sql())?
            .editor_sql(self, cx)
    }

    fn reference_tabs<'a>(
        &'a self,
        owner: &'a impl Composer,
        cx: &'a App,
    ) -> impl Iterator<Item = &'a QueryTab> {
        let target = owner.target_config();
        let current = self
            .session_at(target)
            .and_then(|session| session.active.as_ref());
        let valid = self.settings_snapshot.ai.preferences.enabled
            && current.is_some_and(|active| {
                active.config.kind.is_sql()
                    && Consent::target_key(&active.config) == Consent::target_key(target)
            });
        let editing = owner.source_editor();
        self.query_tabs.iter().filter(move |tab| {
            valid
                && tab.is_sql()
                && tab.connection() == Some(target.id.as_str())
                && Some(tab.state.entity_id()) != editing
                && tab.state.read(cx).text().len() > 0
        })
    }

    pub(super) fn query_references(&self, owner: &impl Composer, cx: &App) -> Vec<Query> {
        self.reference_tabs(owner, cx)
            .map(|tab| Query::describe(tab, cx))
            .collect()
    }
}

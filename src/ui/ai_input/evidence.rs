//! Explicit references to local editor output. Read the selected text only after
//! rechecking the active editor, database, and version of the SQL it describes.
use std::fmt::Write as _;

use anyhow::{Result, ensure};
use gpui_kit::component::input::RopeExt as _;

use super::*;
use crate::studio::{agent::Reference, evidence::Evidence};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct Output {
    pub(super) editor: EntityId,
    pub(super) kind: Evidence,
    pub(super) title: String,
}

fn changed() -> &'static str {
    by_locale(
        "查询或诊断信息已更改，请重新选择。",
        "The query or its diagnostics changed. Select the reference again.",
    )
}

impl Workspace {
    fn evidence_tab(&self, owner: &impl Composer) -> Option<&QueryTab> {
        if !owner.offers_evidence()
            || !self.offers_ai()
            || !self.editor_matches(owner.target_config())
        {
            return None;
        }
        let tab = self.sql_tab()?;
        if tab.connection()? != owner.target_config().id
            || owner
                .source_editor()
                .is_some_and(|id| id != tab.state.entity_id())
        {
            return None;
        }
        Some(tab)
    }

    pub(super) fn evidence_choices(&self, owner: &impl Composer, cx: &App) -> Vec<Output> {
        let Some(tab) = self.evidence_tab(owner) else {
            return Vec::new();
        };
        let mut choices = Vec::new();
        let mut add = |kind: Evidence| {
            let title = tab.panel.read(cx).document_label().1;
            choices.push(Output {
                editor: tab.state.entity_id(),
                kind,
                title: format!("{title} · {}", kind.label()),
            });
        };
        if tab.presentation.analysis.as_ref().is_some_and(|analysis| {
            !analysis.document.issues.is_empty() && self.analysis_is_current(analysis, cx)
        }) {
            add(Evidence::Diagnostics);
        }
        if let Some(run) = &tab.ai.run
            && tab.state.read(cx).text() == run.scope.source_text()
        {
            if run.failure.is_some() {
                add(Evidence::Failure);
            } else if tab.execution_plan.lock().is_some() {
                add(Evidence::Plan);
            }
        }
        choices
    }
}

impl Output {
    pub(super) fn snapshot(&self, owner: &impl Composer, cx: &App) -> Result<Reference> {
        let workspace = owner.owner().upgrade().context(changed())?;
        let workspace = workspace.read(cx);
        ensure!(
            workspace.evidence_choices(owner, cx).contains(self),
            changed()
        );
        let tab = workspace.evidence_tab(owner).context(changed())?;
        let text = match self.kind {
            Evidence::Diagnostics => self.warnings(tab, cx)?,
            Evidence::Failure => {
                let (_, error) = tab
                    .ai
                    .run
                    .as_ref()
                    .and_then(|run| run.failure.as_ref())
                    .context(changed())?;
                self.kind.excerpt(error)
            }
            Evidence::Plan => {
                let (report, _) = tab
                    .execution_plan
                    .lock()
                    .as_ref()
                    .map(plan::View::inspection)
                    .context(changed())?;
                self.kind.excerpt(&report.text)
            }
        };
        ensure!(!text.trim().is_empty(), changed());
        Ok(Reference::Evidence {
            kind: self.kind,
            name: self.title.clone(),
            text,
        })
    }

    fn warnings(&self, tab: &QueryTab, cx: &App) -> Result<String> {
        let analysis = tab.presentation.analysis.as_ref().context(changed())?;
        let rope = tab.state.read(cx).text();
        let mut text = String::new();
        for issue in &analysis.document.issues {
            let at = rope.offset_to_position(issue.bytes.start);
            let line = at.line.saturating_add(1);
            let column = at.character.saturating_add(1);
            writeln!(text, "{line}:{column}  {}", issue.message)?;
            if text.len() > self.kind.limit() * 4 {
                break;
            }
        }
        Ok(self.kind.excerpt(text.trim_end()))
    }
}

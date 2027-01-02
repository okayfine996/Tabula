//! Shared review for an editor generation and an explicit SQL block from an Agent reply.
use std::sync::OnceLock;

use gpui_kit::component::input::{
    LineDecoration, LineDecorationCollection, LineDecorationProvider, Position, RopeExt as _,
};

use super::*;
use crate::{
    sql_highlighting::language_for,
    studio::assistant::{
        inline::{LineKind, Patch},
        review::Review as NameReview,
    },
};

const REVIEW: &str = "TabulaInline && phase == review";

gpui_kit::actions!([
    NextChange,
    PreviousChange,
    KeepChange,
    SkipChange,
    AcceptChanges,
    DiscardChanges,
    StopOrDiscard,
]);

pub(in crate::ui) fn bind_keys(cx: &mut App) {
    let scope = Some(REVIEW);
    cx.bind_keys([
        KeyBinding::new("f8", NextChange, scope),
        KeyBinding::new("shift-f8", PreviousChange, scope),
        KeyBinding::new("cmd-y", KeepChange, scope),
        KeyBinding::new("ctrl-y", KeepChange, scope),
        KeyBinding::new("cmd-alt-z", SkipChange, scope),
        KeyBinding::new("ctrl-alt-z", SkipChange, scope),
        KeyBinding::new("shift-alt-y", AcceptChanges, scope),
        KeyBinding::new("shift-alt-z", DiscardChanges, scope),
        KeyBinding::new("enter", AcceptChanges, scope),
        KeyBinding::new("escape", StopOrDiscard, scope),
    ]);
}

/// The prompt and the read-only comparison are siblings in the query tab.
pub(in crate::ui) fn review_keys(body: Div, owner: &Entity<Inline>) -> Div {
    let handler = |decision, next| {
        let owner = owner.clone();
        move |w: &mut Window, cx: &mut App| {
            owner.update(cx, |s, cx| s.choose_hunk(decision, next, w, cx));
        }
    };
    let (previous, next) = (handler(None, false), handler(None, true));
    let (keep, skip) = (handler(Some(true), true), handler(Some(false), true));
    let (accept, discard, confirm) = (owner.clone(), owner.clone(), owner.clone());
    let (stop, edit) = (owner.clone(), owner.clone());
    generation::with_keys(body, owner, true)
        .on_action(move |_: &EditWithAi, w, cx| {
            edit.update(cx, |s, cx| s.revise(Revision::EditPrompt, w, cx));
        })
        .on_action(move |_: &StopOrDiscard, w, cx| {
            stop.update(cx, |s, cx| s.cancel(w, cx));
        })
        .on_action(move |_: &PreviousChange, w, cx| previous(w, cx))
        .on_action(move |_: &NextChange, w, cx| next(w, cx))
        .on_action(move |_: &KeepChange, w, cx| keep(w, cx))
        .on_action(move |_: &SkipChange, w, cx| skip(w, cx))
        .on_action(move |_: &ExecuteQuery, _, cx| {
            confirm.update(cx, |s, cx| s.accept(cx));
        })
        .on_action(move |_: &AcceptChanges, _, cx| {
            accept.update(cx, |s, cx| s.accept(cx));
        })
        .on_action(move |_: &DiscardChanges, _, cx| {
            discard.update(cx, |_, cx| cx.emit(Ask::Close));
        })
}

/// Colors the lines of a comparison. Icons also distinguish insertions and deletions.
struct Marks(Vec<LineKind>);

impl LineDecorationProvider for Marks {
    fn line_decorations(&self, rows: std::ops::Range<usize>, _: &App) -> Vec<LineDecoration> {
        rows.filter_map(|row| {
            let (icon, color) = match self.0.get(row)? {
                LineKind::Same => return None,
                LineKind::Added => ("icons/plus.svg", good()),
                LineKind::Removed => ("icons/minus.svg", danger()),
            };
            let color = Hsla::from(color);
            Some(
                LineDecoration::new(row)
                    .with_background(color.opacity(0.14))
                    .with_gutter_icon(icon, color),
            )
        })
        .collect()
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}

type Checks = Arc<OnceLock<Vec<(usize, NameReview)>>>;

pub(super) struct Review {
    pub(super) names: Checks,
    pub(super) patch: Patch,
    pub(super) view: Entity<EditorState>,
    pub(super) summary: String,
    marks: LineDecorationCollection,
    rows: Vec<usize>,
    active: usize,
}

impl Review {
    fn new(patch: Patch, active: usize, kind: &DatabaseKind, w: &mut Window, cx: &mut App) -> Self {
        let language = language_for(kind);
        let merged = patch.merged();
        let summary = merged.summary();
        let view = cx.new(|cx| {
            EditorState::new(w, cx)
                .language(language.to_owned())
                .active_line_only_when_focused(true)
                .default_value(merged.text)
        });
        let marks = view.update(cx, |view, cx| {
            view.create_line_decorations_collection(Rc::new(Marks(merged.lines)), cx)
        });
        let review = Self {
            names: Checks::default(),
            patch,
            view,
            marks,
            summary,
            rows: merged.rows,
            active,
        };
        review.reveal(cx);
        review
    }

    /// Building a candidate can happen in the background. Moving its cursor must not
    /// focus an invisible editor or take keyboard input away from the active tab.
    fn reveal(&self, cx: &mut App) {
        if let Some(line) = self
            .rows
            .get(self.active)
            .and_then(|line| u32::try_from(*line).ok())
        {
            self.view.update(cx, |view, cx| {
                let offset = view.text().position_to_offset(&Position::new(line, 0));
                view.set_selected_range(offset..offset, cx);
            });
        }
    }

    /// The line of the comparison with the change that the buttons are for.
    pub(super) fn active_row(&self) -> Option<usize> {
        self.rows
            .get(self.active)
            .or_else(|| self.rows.first())
            .copied()
    }

    pub(super) fn bar(&self, cx: &Context<Inline>) -> Option<Div> {
        let total = self.patch.len();
        if total < 2 {
            return None;
        }
        let index = self.active + 1;
        let kept = self.patch.edits().count();
        let label = tf!(
            "第 {index}/{total} 处 · 已保留 {kept} 处",
            "Change {index}/{total} · {kept} kept"
        );
        let included = self.patch.kept(self.active);
        let (verb, icon) = if included {
            (tr("跳过这处"), I::Minus)
        } else {
            (tr("保留这处"), I::Check)
        };
        Some(
            row()
                .gap_1()
                .child(
                    icon_btn("inline-previous-hunk", I::ChevronUp, tr("上一处修改"))
                        .on_click(cx.listener(|s, _, w, cx| s.choose_hunk(None, false, w, cx))),
                )
                .child(
                    icon_btn("inline-next-hunk", I::ChevronDown, tr("下一处修改"))
                        .on_click(cx.listener(|s, _, w, cx| s.choose_hunk(None, true, w, cx))),
                )
                .child(caption_text("inline-hunk", label))
                .child(tool("inline-toggle-hunk", icon, verb).on_click(
                    cx.listener(move |s, _, w, cx| s.choose_hunk(Some(!included), true, w, cx)),
                )),
        )
    }
}

impl Inline {
    pub(super) fn change_for_editor(
        &self,
        proposals: &[(&Scope, &str)],
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Change {
        let now = self.setting.editor.read(cx).value().to_string();
        let edits = proposals
            .iter()
            .map(|(scope, sql)| Some((scope.locate(&now)?, *sql)))
            .collect::<Option<Vec<_>>>();
        let diff = edits
            .and_then(|edits| Patch::new(now, edits))
            .map(|patch| Review::new(patch, 0, &self.setting.source.kind, w, cx));
        let text = proposals
            .iter()
            .map(|(_, sql)| *sql)
            .collect::<Vec<_>>()
            .join("\n\n");
        Change { text, diff }
    }

    fn choose_hunk(
        &mut self,
        keep: Option<bool>,
        next: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self
            .ending_mut()
            .and_then(|end| end.proposal.as_mut())
            .and_then(|c| c.diff.as_mut())
        else {
            return;
        };
        let count = review.patch.len();
        if count == 0 {
            return;
        }
        let active = if next {
            (review.active + 1) % count
        } else {
            (review.active + count - 1) % count
        };
        let changed = keep.filter(|&keep| review.patch.kept(review.active) != keep);
        if let Some(keep) = changed {
            review.names = Checks::default();
            review.patch.set_kept(review.active, keep);
            let merged = review.patch.merged();
            review.summary = merged.summary();
            review.rows = merged.rows;
            review
                .view
                .update(cx, |view, cx| view.set_value(merged.text, w, cx));
            review.marks.set_provider(Rc::new(Marks(merged.lines)), cx);
        }
        review.active = active;
        review.reveal(cx);
        review.view.update(cx, |view, cx| view.focus(w, cx));
        self.anchor.reveal();
        if changed.is_some()
            && let Some(ending) = self.ending()
        {
            self.check_names(ending, cx);
        }
        cx.notify();
    }
}

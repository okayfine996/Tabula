//! What this conversation leaves to the user: drafts of SQL to review, and its writes.
//!
//! An agent in a code editor shows the files it has edited, to keep or to reject. Here nothing is
//! edited: a draft only reaches the editor through the review there, and a write is already
//! decided when it runs. So the bar offers the review for the one, and says what has become of
//! the other.
use super::{
    super::ai_parts::{caption_text, status_icon},
    view::{lines, step_look},
    *,
};
use crate::i18n::english_unit;

/// What became of a write, as far as the user has to care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    Committed,
    /// It may have changed something, and nobody knows.
    Unsure,
}

impl Fate {
    fn of(step: &Step) -> Option<Self> {
        if !matches!(step.kind, StepKind::Write { .. }) {
            return None;
        }
        match step.state {
            StepState::Done => Some(Self::Committed),
            StepState::Unknown => Some(Self::Unsure),
            // Only a statement that can have left something behind has a query to check it.
            StepState::Failed | StepState::Stopped => step.check.as_ref().map(|_| Self::Unsure),
            StepState::Running
            | StepState::Asking
            | StepState::Refused
            | StepState::RolledBack
            | StepState::TooLong => None,
        }
    }
}

/// The steps in the bar, in the order of the conversation.
#[derive(Default)]
struct Summary<'a> {
    drafts: Vec<(usize, &'a Step)>,
    writes: Vec<(usize, &'a Step, Fate)>,
}

impl Summary<'_> {
    fn label(&self) -> String {
        let mut parts = Vec::new();
        let drafts = self.drafts.len();
        if drafts > 0 {
            let unit = english_unit(drafts, "draft", "drafts");
            parts.push(tf!(
                "{drafts} 份 SQL 草稿待审阅",
                "{drafts} SQL {unit} to review"
            ));
        }
        let committed = self.writes.iter().filter(|w| w.2 == Fate::Committed);
        let count = committed.clone().count();
        if count > 0 {
            let rows = committed
                .filter_map(|(_, step, _)| affected(step))
                .fold(0_u64, u64::saturating_add);
            let unit = english_unit(count, "write", "writes");
            parts.push(tf!(
                "已执行 {count} 次写入，影响 {rows} 行",
                "{count} {unit} ran, {rows} rows changed"
            ));
        }
        let unsure = self.writes.len() - count;
        if unsure > 0 {
            let unit = english_unit(unsure, "write", "writes");
            parts.push(tf!("{unsure} 次写入需要核对", "{unsure} {unit} to check"));
        }
        parts.join(" · ")
    }
}

fn affected(step: &Step) -> Option<u64> {
    match step.kind {
        StepKind::Write { affected } => affected,
        StepKind::Read | StepKind::Draft | StepKind::Question => None,
    }
}

impl Agent {
    fn summary(&self) -> Summary<'_> {
        let mut summary = Summary::default();
        for (index, entry) in self.entries.iter().enumerate() {
            let Entry::Step { step, .. } = entry else {
                continue;
            };
            if self.drafts.contains(&step.id) {
                summary.drafts.push((index, step));
            } else if let Some(fate) = Fate::of(step) {
                summary.writes.push((index, step, fate));
            }
        }
        summary
    }

    /// The editor has taken this SQL over, so it does not wait here any more.
    pub(super) fn settle_drafts(&mut self, sql: &str, cx: &mut Context<Self>) {
        let taken = self.entries.iter().filter_map(|entry| match entry {
            Entry::Step { step, .. } if step.sql.as_deref() == Some(sql) => Some(step.id),
            _ => None,
        });
        let taken = taken.collect::<Vec<_>>();
        self.drafts.retain(|id| !taken.contains(id));
        cx.notify();
    }

    pub(super) fn work_bar(&self, cx: &Context<Self>) -> Option<Div> {
        let summary = self.summary();
        if summary.drafts.is_empty() && summary.writes.is_empty() {
            return None;
        }
        let open = self.shows_work;
        let label = summary.label();
        let unsure = summary.writes.iter().any(|w| w.2 == Fate::Unsure);
        let (icon, color) = if unsure {
            (I::TriangleAlert, warning())
        } else {
            (I::ListChecks, muted())
        };
        let arrow = if open {
            I::ChevronDown
        } else {
            I::ChevronRight
        };
        let first = summary
            .drafts
            .first()
            .and_then(|(_, step)| step.sql.clone());
        let head = row()
            .gap_1()
            .child(
                chip("agent-work")
                    .test_support()
                    .aria_label(label.clone())
                    .aria_expanded(open)
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .child(glyph(arrow, 14.))
                    .child(status_icon(icon, 14., color))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.shows_work = !s.shows_work;
                        cx.notify();
                    })),
            )
            .when_some(first, |head, sql| {
                head.child(
                    tool(
                        "agent-review-draft",
                        I::ListChecks,
                        by_locale("审阅草稿", "Review draft"),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(Ask::ReviewSql(sql.clone()));
                    })),
                )
            });
        let drafts = summary.drafts.iter();
        let drafts = drafts.map(|(index, step)| self.draft_row(*index, step, cx));
        let writes = summary.writes.iter();
        let writes = writes.map(|(index, step, _)| self.write_row(*index, step, cx));
        Some(column().text_xs().child(head).when(open, |bar| {
            bar.child(
                column()
                    .id("agent-work-items")
                    .max_h(rems(9.))
                    .overflow_y_scroll()
                    .pl_2()
                    .children(drafts)
                    .children(writes),
            )
        }))
    }

    fn work_row(&self, index: usize, step: &Step, cx: &Context<Self>) -> Div {
        let (icon, color, state) = step_look(step);
        let id = step.id;
        row()
            .gap_1()
            .child(status_icon(icon, 13., color))
            .child(
                div()
                    .id(("agent-work-item", id))
                    .test_support()
                    .aria_label(format!("{} · {state}", step.title))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(step.title.clone()),
            )
            .child(
                icon_btn(
                    ("agent-work-jump", id),
                    I::ArrowDownToLine,
                    by_locale("定位到工具步骤", "Jump to tool step"),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.scroller
                        .update(cx, |list, cx| list.scroll_to_item(index, cx));
                    s.focus_editor(w, cx);
                })),
            )
    }

    fn draft_row(&self, index: usize, step: &Step, cx: &Context<Self>) -> Div {
        let id = step.id;
        let sql = step.sql.clone().unwrap_or_default();
        self.work_row(index, step, cx)
            .child(
                icon_btn(
                    ("agent-draft-review", id),
                    I::ListChecks,
                    tr("审阅 SQL 修改"),
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(Ask::ReviewSql(sql.clone()));
                })),
            )
            .child(
                icon_btn(
                    ("agent-draft-dismiss", id),
                    I::X,
                    by_locale("移出待审阅", "Remove from review"),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.drafts.retain(|draft| *draft != id);
                    s.focus_editor(w, cx);
                    cx.notify();
                })),
            )
    }

    fn write_row(&self, index: usize, step: &Step, cx: &Context<Self>) -> Div {
        let id = step.id;
        self.work_row(index, step, cx)
            .when_some(affected(step), |line, rows| {
                line.child(
                    div()
                        .text_color(muted())
                        .child(tf!("{rows} 行", "{rows} rows")),
                )
            })
            .when_some(step.check.clone(), |line, check| {
                line.child(
                    icon_btn(
                        ("agent-work-check", id),
                        I::SquareTerminal,
                        tr("打开核对查询"),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(Ask::OpenSql(check.clone()));
                    })),
                )
            })
    }

    /// A draft is shown in full, because it is what the user has asked for.
    pub(super) fn draft_card(&self, step: &Step, cx: &Context<Self>) -> AnyElement {
        let id = step.id;
        let sql = step.sql.as_deref().unwrap_or_default();
        column()
            .id(("agent-draft", id))
            .test_support()
            .role(Role::Group)
            .aria_label(step.title.clone())
            .gap_1()
            .p_2()
            .rounded(px(8.))
            .border_1()
            .border_color(line())
            .child(
                row()
                    .gap_2()
                    .child(status_icon(I::SquareTerminal, 14., muted()))
                    .child(div().flex_1().min_w_0().child(step.title.clone())),
            )
            .child(
                div()
                    .id(("agent-draft-sql", id))
                    .test_support()
                    .role(Role::Paragraph)
                    .aria_label(sql.to_owned())
                    .max_h(rems(15.))
                    .overflow_y_scroll()
                    .p_2()
                    .rounded(px(6.))
                    .bg(panel())
                    .font_family(mono_font())
                    .text_size(px(12.))
                    .child(lines(sql)),
            )
            .child(self.statement_actions(step, sql, cx))
            .child(caption_text(
                ("agent-draft-note", id),
                by_locale(
                    "尚未执行，也没有改动编辑器。",
                    "It has not run, and the editor has not changed.",
                ),
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Fate, Step, StepKind, StepState, Summary};

    fn step(kind: StepKind, state: StepState, check: Option<&str>) -> Step {
        Step {
            id: 1,
            title: String::new(),
            kind,
            sql: None,
            input: None,
            state,
            result: String::new(),
            check: check.map(str::to_owned),
            chart: None,
        }
    }

    #[test]
    fn test_should_only_count_writes_that_may_have_changed_something() {
        let write = StepKind::Write { affected: Some(3) };
        let fate = |state, check| Fate::of(&step(write, state, check));
        assert_eq!(fate(StepState::Done, None), Some(Fate::Committed));
        assert_eq!(fate(StepState::Unknown, None), Some(Fate::Unsure));
        assert_eq!(
            fate(StepState::Failed, Some("SELECT 1")),
            Some(Fate::Unsure)
        );
        for state in [
            StepState::Failed,
            StepState::Refused,
            StepState::RolledBack,
            StepState::Asking,
        ] {
            assert_eq!(fate(state, None), None);
        }
        assert_eq!(Fate::of(&step(StepKind::Read, StepState::Done, None)), None);
    }

    #[test]
    fn test_should_say_what_waits_and_what_has_changed() {
        let write = step(StepKind::Write { affected: Some(3) }, StepState::Done, None);
        let lost = step(StepKind::Write { affected: None }, StepState::Unknown, None);
        let draft = step(StepKind::Draft, StepState::Done, None);
        let summary = Summary {
            drafts: vec![(0, &draft)],
            writes: vec![(1, &write, Fate::Committed), (2, &lost, Fate::Unsure)],
        };
        let label = summary.label();
        for part in ["1 份 SQL 草稿", "1 次写入，影响 3 行", "1 次写入需要核对"] {
            assert!(label.contains(part), "{label}");
        }
    }
}

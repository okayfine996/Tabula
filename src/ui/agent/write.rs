//! The questions about a statement that writes: before it runs, and before its rows stay.
use dbtools::agent::{DECISION_WAIT, Proposal};
use gpui_kit::component::input::{Input, InputState};

use super::{
    super::ai_parts::{caption_text, status},
    view::{in_view, lines},
    *,
};

/// A statement that waits for the user.
pub(super) struct Draft {
    proposal: Proposal,
    /// Where the user types the name of the object.
    name: Entity<InputState>,
}

impl Draft {
    pub(super) fn new(proposal: Proposal, w: &mut Window, cx: &mut Context<Agent>) -> Self {
        let name = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe(&name, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        Self { proposal, name }
    }

    pub(super) fn typed(&self, cx: &App) -> String {
        self.name.read(cx).value().trim().to_owned()
    }

    pub(super) fn field(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }

    fn is_ready(&self, cx: &App) -> bool {
        let name = self.proposal.name.as_deref();
        name.is_none_or(|name| self.typed(cx) == name)
    }
}

/// The room for a statement in a card. More has to be scrolled into view.
const SHOWN_LINES: usize = 9;
const SHOWN_CHARS: usize = 600;

/// The whole statement. The scrollbar hides itself, so a long one also says that it goes on.
fn statement(sql: &str) -> Div {
    let (count, chars) = (sql.lines().count(), sql.chars().count());
    column()
        .flex_shrink_0()
        .gap_1()
        .child(
            div()
                .id("agent-write-sql")
                .test_support()
                .role(Role::Paragraph)
                .aria_label(sql.to_owned())
                .max_h(rems(12.))
                .font_family(mono_font())
                .text_size(px(12.))
                .child(lines(sql))
                .overflow_y_scrollbar(),
        )
        .when(count > SHOWN_LINES || chars > SHOWN_CHARS, |body| {
            let text = tf!(
                "语句较长，共 {count} 行、{chars} 个字符。请滚动看完再决定。",
                "This statement is long: {count} lines, {chars} characters. Scroll through all of \
                 it before you decide."
            );
            body.child(status(
                "agent-write-long",
                I::TriangleAlert,
                warning(),
                text,
            ))
        })
}

fn rows_text(expected: Option<u64>) -> String {
    match expected {
        Some(rows) => tf!("预计影响 {rows} 行", "{rows} rows expected"),
        None => tr("影响未知").to_owned(),
    }
}

impl Agent {
    pub(super) fn write_card(&self, draft: &Draft, cx: &Context<Self>) -> Div {
        let config = self.access.config();
        let proposal = &draft.proposal;
        let environment = match config.environment.trim() {
            "" => tr("未设置环境").into(),
            name => environment_label(name),
        };
        let title = tf!(
            "在“{} · {}”（{environment}）上执行这条写入？",
            "Run this write on “{} · {}” ({environment})?",
            config.name,
            config.target_name()
        );
        let mut effect = if proposal.structure {
            tr("修改结构").to_owned()
        } else {
            rows_text(proposal.expected)
        };
        effect.push_str(" · ");
        effect.push_str(if !proposal.can_roll_back {
            tr("无法回滚")
        } else if proposal.data {
            tr("可回滚：行数与预计不同时，先由你决定是否提交")
        } else {
            tr("在事务中执行：失败时不留下改动，成功后立即提交")
        });
        let (icon, color) = if proposal.can_roll_back && proposal.name.is_none() {
            (I::Info, muted())
        } else {
            (I::TriangleAlert, warning())
        };
        let run = if proposal.name.is_some() {
            Button::new("agent-write-run")
                .danger()
                .small()
                .icon(glyph(I::Play, 15.))
                .label(tr("执行这一条"))
        } else {
            action_btn("agent-write-run", I::Play, tr("执行这一条"))
        };
        let sql = proposal.sql.clone();
        let details = column()
            .gap_2()
            .child(status("agent-write", I::ShieldCheck, ink(), title))
            .when(!proposal.purpose.is_empty(), |card| {
                let purpose = tf!("Agent 的说明：{}", "The agent says: {}", proposal.purpose);
                card.child(caption_text("agent-write-purpose", purpose))
            })
            .child(statement(&proposal.sql))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(div().flex_1().min_w(rems(12.)).child(status(
                        "agent-write-effect",
                        icon,
                        color,
                        effect,
                    )))
                    .when_some(proposal.rows.clone(), |bar, rows| {
                        bar.child(tool("agent-write-rows", I::Eye, tr("查看这些行")).on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.emit(Ask::OpenSql(rows.clone()));
                            }),
                        ))
                    }),
            );
        let actions = column()
            .gap_2()
            .when_some(proposal.name.as_ref(), |card, name| {
                let ask = tf!(
                    "此操作风险较高。输入“{name}”后才能执行。",
                    "This can do large damage. Type “{name}” to run it."
                );
                card.child(caption_text("agent-write-risk", ask)).child(
                    Input::new(&draft.name)
                        .small()
                        .max_w(rems(24.))
                        .aria_label(tr("对象名")),
                )
            })
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        run.disabled(!draft.is_ready(cx) || !self.takes_yes())
                            .on_click(cx.listener(|s, click, w, cx| {
                                s.accept(click, Verdict::Once, w, cx);
                            })),
                    )
                    .child(
                        tool("agent-write-open", I::SquareTerminal, tr("在查询中打开")).on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(Ask::OpenSql(sql.clone()))),
                        ),
                    )
                    .child(
                        tool("agent-deny", I::X, tr("拒绝"))
                            .on_click(cx.listener(|s, _, w, cx| s.decide(Verdict::Refuse, w, cx))),
                    ),
            );
        in_view(details, actions)
    }

    pub(super) fn settle_card(
        &self,
        sql: &str,
        expected: Option<u64>,
        affected: u64,
        cx: &Context<Self>,
    ) -> Div {
        let title = tf!(
            "实际影响 {affected} 行（{}）。提交这些改动？",
            "{affected} rows changed ({}). Commit them?",
            rows_text(expected)
        );
        let minutes = DECISION_WAIT.as_secs() / 60;
        let detail = tf!(
            "改动还没有提交，并且锁住了相关的行。{minutes} 分钟内没有决定时会回滚。",
            "The change is not committed yet and keeps these rows locked. It is rolled back if \
             you do not decide within {minutes} minutes."
        );
        let details = column()
            .gap_2()
            .child(status("agent-settle", I::TriangleAlert, warning(), title))
            .child(statement(sql))
            .child(caption_text("agent-settle-detail", detail));
        in_view(
            details,
            row()
                .gap_2()
                .flex_wrap()
                .child(
                    action_btn("agent-roll-back", I::Undo2, tr("回滚"))
                        .on_click(cx.listener(|s, _, w, cx| s.decide(Verdict::Refuse, w, cx))),
                )
                .child(
                    tool(
                        "agent-commit",
                        I::Check,
                        tf!("提交 {affected} 行", "Commit {affected} rows"),
                    )
                    .disabled(!self.takes_yes())
                    .on_click(cx.listener(|s, click, w, cx| {
                        s.accept(click, Verdict::Once, w, cx);
                    })),
                ),
        )
    }
}

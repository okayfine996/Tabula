//! What the tab of a conversation shows.
//!
//! The text of the model is shown as text: links do not open and images do not load, because both
//! could carry data out.
use gpui_kit::component::message_scroller::MessageScroller;

use super::{
    super::ai_parts::{caption_text, full_text, model_menu, status},
    *,
};

/// A part of a reply: prose, or the content of a code block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Segment<'a> {
    Prose(&'a str),
    Code(&'a str),
}

/// Splits a reply at the lines with three backticks. A block that has not ended yet goes on to the
/// end, so that its text does not jump when the last line arrives.
fn segments(text: &str) -> Vec<Segment<'_>> {
    let mut found = Vec::new();
    let (mut start, mut at, mut code) = (0, 0, false);
    for line in text.split_inclusive('\n') {
        let next = at + line.len();
        if line.trim_start().starts_with("```") {
            found.push((code, start..at));
            code = !code;
            start = next;
        }
        at = next;
    }
    found.push((code, start..text.len()));
    found
        .into_iter()
        .filter_map(|(code, range)| {
            let part = text.get(range)?.trim_matches('\n').trim_end();
            (!part.trim().is_empty()).then_some(if code {
                Segment::Code(part)
            } else {
                Segment::Prose(part)
            })
        })
        .collect()
}

/// Text with one element for each line, so that a longer reply only lays out its last line again.
pub(super) fn lines(text: &str) -> Div {
    let line = |line: &str| div().min_h(rems(0.6)).child(line.to_owned());
    column().children(text.lines().map(line))
}

fn state_look(state: &StepState) -> (I, Rgba, &'static str) {
    match state {
        StepState::Running => (I::Loader, muted(), tr("正在执行")),
        StepState::Asking => (I::CircleQuestionMark, warning(), tr("等待确认")),
        StepState::Done => (I::CircleCheck, good(), tr("完成")),
        StepState::Failed => (I::TriangleAlert, danger(), tr("失败")),
        StepState::Refused => (I::Ban, muted(), tr("未允许")),
        StepState::Stopped => (I::Square, muted(), tr("已停止")),
        StepState::RolledBack => (I::Undo2, muted(), tr("已回滚")),
        StepState::Unknown => (I::TriangleAlert, danger(), tr("结果未知")),
        StepState::TooLong => (I::TriangleAlert, warning(), tr("结果未发送")),
    }
}

/// A question whose details scroll if there is little room, so that its buttons stay in view.
pub(super) fn in_view(details: Div, actions: Div) -> Div {
    column()
        .gap_2()
        .child(
            details
                .id("agent-question-details")
                .min_h_0()
                .overflow_y_scroll(),
        )
        .child(actions.flex_shrink_0())
}

impl Agent {
    /// The target of the conversation. It is always visible.
    fn header(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let config = self.access.config();
        let environment = match config.environment.trim() {
            "" => tr("未设置环境").into(),
            name => environment_label(name),
        };
        let database = config.target_name();
        let mode = config.read_only.then(|| tr("只读连接"));
        let mut label = tf!(
            "目标：{} · {database} · {environment}",
            "Target: {} · {database} · {environment}",
            config.name
        );
        if let Some(mode) = mode {
            label.push_str(&format!(" · {mode}"));
        }
        row()
            .id("agent-target")
            .test_support()
            .role(Role::Group)
            .aria_label(label)
            .flex_wrap()
            .flex_shrink_0()
            .gap_2()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(line())
            .text_size(px(12.))
            .text_color(muted())
            .child(engine_icon(&config.kind))
            .child(
                div()
                    .text_size(px(13.))
                    .font_medium()
                    .text_color(ink())
                    .child(config.name.clone()),
            )
            .child(database)
            .child(
                row()
                    .gap_1()
                    .child(dot(environment_color(&config.environment)))
                    .child(environment),
            )
            .children(mode.map(|mode| row().gap_1().child(glyph(I::Lock, 12.)).child(mode)))
            .when(!self.known, |bar| {
                bar.child(div().text_color(danger()).child(tr("连接已删除")))
            })
            .child(div().flex_1())
            .when(!self.entries.is_empty(), |bar| {
                let current = self.kept.is_some() && !self.unsaved;
                let name = if current {
                    tr("对话已保存")
                } else {
                    tr("保存对话")
                };
                bar.child(
                    icon_btn("agent-keep", I::Save, name)
                        .disabled(current || !matches!(self.phase, Phase::Idle))
                        .on_click(cx.listener(|s, _, w, cx| s.keep(w, cx))),
                )
            })
            .when_some(self.kept, |bar, id| {
                let saved = SavedTitle {
                    id,
                    title: Self::title(self).to_string(),
                    saved_at: String::new(),
                };
                bar.child(
                    icon_btn("agent-forget", I::Trash, tr("删除已保存的对话"))
                        .disabled(!matches!(self.phase, Phase::Idle))
                        .on_click(
                            cx.listener(move |s, _, w, cx| s.ask_to_forget(saved.clone(), w, cx)),
                        ),
                )
            })
    }

    fn empty(&self, cx: &Context<Self>) -> Div {
        let (intro, examples) = words::start(self.model(), self.level.get());
        column()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .p_4()
            .child(glyph(I::Bot, 26.).text_color(accent()))
            .child(
                div()
                    .text_size(px(15.))
                    .font_semibold()
                    .child(tr("了解这个数据库")),
            )
            .child(caption_text("agent-intro", intro))
            .children(examples.map(|(id, text)| {
                tool(id, I::MessageSquare, text)
                    .on_click(cx.listener(move |s, _, w, cx| s.prefill(text, w, cx)))
            }))
            .children(self.closed_plugins())
            .when(!self.saved.is_empty(), |page| {
                page.child(self.saved_list(cx))
            })
    }

    fn saved_list(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let rows = self.saved.iter().map(|saved| {
            let (id, copy) = (saved.id, saved.clone());
            let open = tf!("继续对话“{}”", "Go on with “{}”", saved.title);
            row()
                .w_full()
                .gap_2()
                .child(
                    chip(("agent-saved", id.unsigned_abs()))
                        .test_support()
                        .role(Role::Button)
                        .aria_label(open)
                        .flex_1()
                        .min_w_0()
                        .child(glyph(I::MessagesSquare, 14.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(saved.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(muted())
                                .child(saved.saved_at.clone()),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| s.open_saved(id, w, cx))),
                )
                .child(
                    icon_btn(
                        ("agent-forget", id.unsigned_abs()),
                        I::Trash,
                        tr("删除已保存的对话"),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.ask_to_forget(copy.clone(), w, cx))),
                )
        });
        column()
            .id("agent-saved-list")
            .w_full()
            .max_w(rems(32.))
            .max_h(rems(14.))
            .mt_3()
            .gap_1()
            .overflow_y_scroll()
            .child(caption_text("agent-saved-title", tr("已保存的对话")))
            .children(rows)
    }

    fn row(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        match self.entries.get(index) {
            None => div().into_any_element(),
            Some(Entry::Question(text)) => row()
                .justify_end()
                .child(
                    div()
                        .id(("agent-question", index))
                        .test_support()
                        .role(Role::Paragraph)
                        .aria_label(text.clone())
                        .max_w(relative(0.85))
                        .px_3()
                        .py_2()
                        .rounded(px(8.))
                        .bg(selected())
                        .child(lines(text)),
                )
                .into_any_element(),
            Some(Entry::Text(text)) => self.answer(index, text, cx),
            Some(Entry::Step {
                step,
                opened,
                shows_data,
            }) => self.step(step, opened.as_ref(), *shows_data, cx),
            Some(Entry::Notice(text)) => row()
                .id(("agent-notice", index))
                .test_support()
                .role(Role::Status)
                .aria_label(text.clone())
                .gap_2()
                .text_size(px(12.))
                .text_color(warning())
                .child(glyph(I::TriangleAlert, 14.))
                .child(div().flex_1().min_w_0().child(text.clone()))
                .into_any_element(),
        }
    }

    fn answer(&self, index: usize, text: &str, cx: &Context<Self>) -> AnyElement {
        let arriving = self.is_working() && index + 1 == self.entries.len();
        // A remark before a step is not an answer.
        let leads_on = matches!(self.entries.get(index + 1), Some(Entry::Step { .. }));
        let parts = segments(text).into_iter().enumerate().map(|(part, found)| {
            let sql = match found {
                Segment::Prose(text) => return lines(text).into_any_element(),
                Segment::Code(sql) => sql,
            };
            let name = |what: &str| SharedString::from(format!("agent-{what}-{index}-{part}"));
            let (copied, opened) = (sql.to_owned(), sql.to_owned());
            column()
                .rounded(px(6.))
                .border_1()
                .border_color(line())
                .bg(panel())
                .child(
                    div()
                        .id(name("sql"))
                        .px_3()
                        .py_2()
                        .overflow_x_scroll()
                        .whitespace_nowrap()
                        .font_family(mono_font())
                        .child(lines(sql)),
                )
                .when(!arriving, |block| {
                    block.child(
                        row()
                            .gap_1()
                            .px_1()
                            .border_t_1()
                            .border_color(line())
                            .child(
                                tool(name("open"), I::SquareTerminal, tr("在查询中打开")).on_click(
                                    cx.listener(move |_, _, _, cx| {
                                        cx.emit(Ask::OpenSql(opened.clone()));
                                    }),
                                ),
                            )
                            .child(tool(name("copy"), I::Copy, tr("复制")).on_click(
                                move |_, _, cx| cx.write_to_clipboard(copied.clone().into()),
                            )),
                    )
                })
                .into_any_element()
        });
        let whole = text.to_owned();
        column()
            .id(("agent-answer", index))
            .test_support()
            .role(Role::Paragraph)
            .aria_label(whole.clone())
            .gap_2()
            .children(parts)
            .when(!arriving && !leads_on, |answer| {
                answer.child(
                    row().child(
                        icon_btn(("agent-copy-answer", index), I::Copy, tr("复制回复"))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(whole.clone().into())),
                    ),
                )
            })
            .into_any_element()
    }

    /// One line for each step. It opens to show the statement and everything that was returned.
    fn step(
        &self,
        step: &Step,
        opened: Option<&Entity<EditorState>>,
        shows_data: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (icon, color, state) = state_look(&step.state);
        let id = step.id;
        let ended = !matches!(step.state, StepState::Running | StepState::Asking);
        let label = format!("{} · {state}", step.title);
        let head = chip(("agent-step", id))
            .test_support()
            .aria_label(label)
            .aria_expanded(opened.is_some())
            .w_full()
            .min_w_0()
            .child(glyph(icon, 14.).text_color(color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(step.title.clone()),
            )
            .child(div().text_size(px(12.)).text_color(color).child(state))
            .when(ended, |head| {
                let arrow = if opened.is_some() {
                    I::ChevronUp
                } else {
                    I::ChevronDown
                };
                head.child(glyph(arrow, 14.))
                    .on_click(cx.listener(move |s, _, w, cx| s.toggle_step(id, w, cx)))
            });
        let chart = step
            .chart
            .as_ref()
            .map(|chart| self.chart(id, chart, step.sql.as_deref(), shows_data, cx));
        column()
            .child(head)
            .children(chart)
            .when_some(opened, |body, text| {
                let caption = if step.state == StepState::TooLong {
                    tr("返回的内容，没有发送给 AI 服务")
                } else {
                    tr("返回并发送给 AI 服务的内容")
                };
                body.child(
                    column()
                        .gap_1()
                        .pl_6()
                        .pr_2()
                        .pb_2()
                        .when_some(step.sql.as_ref(), |body, sql| {
                            body.child(caption_text("agent-step-sql", "SQL"))
                                .child(
                                    div()
                                        .id(("agent-step-text", id))
                                        .test_support()
                                        .aria_label(sql.clone())
                                        .font_family(mono_font())
                                        .text_size(px(12.))
                                        .child(lines(sql)),
                                )
                                .child(
                                    row()
                                        .gap_1()
                                        .child(
                                            tool(
                                                ("agent-step-open", id),
                                                I::SquareTerminal,
                                                tr("在查询中打开"),
                                            )
                                            .on_click(
                                                {
                                                    let sql = sql.clone();
                                                    cx.listener(move |_, _, _, cx| {
                                                        cx.emit(Ask::OpenSql(sql.clone()));
                                                    })
                                                },
                                            ),
                                        )
                                        .when_some(step.check.clone(), |bar, check| {
                                            bar.child(
                                                tool(
                                                    ("agent-step-check", id),
                                                    I::ListChecks,
                                                    tr("打开核对查询"),
                                                )
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(Ask::OpenSql(check.clone()));
                                                })),
                                            )
                                        }),
                                )
                        })
                        .when_some(step.input.as_ref(), |body, input| {
                            body.child(caption_text("agent-step-input-caption", tr("全部参数")))
                                .child(
                                    div()
                                        .id(("agent-step-input", id))
                                        .test_support()
                                        .aria_label(input.clone())
                                        .font_family(mono_font())
                                        .text_size(px(12.))
                                        .child(lines(input)),
                                )
                        })
                        .child(caption_text("agent-step-caption", caption))
                        .child(full_text("agent-step-result", caption, text)),
                )
            })
            .into_any_element()
    }

    fn consent(&self, consent: &Consent, cx: &Context<Self>) -> Div {
        let config = self.access.config();
        let environment = match config.environment.trim() {
            "" => tr("未设置").into(),
            name => environment_label(name),
        };
        let title = tf!(
            "允许 Agent 查看“{}”的结构，并发送到 {}？",
            "Let the agent read the structure of “{}” and send it to {}?",
            config.name,
            Kind::by_key(&consent.service).map_or(consent.service.as_str(), |kind| kind.name())
        );
        let rules = if crate::config::environment::Environment::is_guarded(&config.environment) {
            tf!(
                "环境：{environment}，按生产环境处理。每个对话首次读取结构时询问，\
                 每次读取执行计划和查询数据前都询问。",
                "Environment: {environment}. It is treated as production: you are asked once per \
                 conversation before it reads structures, and before every plan and query."
            )
        } else {
            tf!(
                "环境：{environment}，按非生产环境处理。读取结构和执行计划时不再询问，\
                 首次查询数据时询问。如果这不对，请先在连接设置中修改环境。",
                "Environment: {environment}. It is not treated as production: you are not asked \
                 again before it reads structures and plans, but before the first query of data. \
                 If this is wrong, change the environment in the connection settings first."
            )
        };
        let details = column()
            .gap_2()
            .child(status("agent-consent", I::ShieldCheck, ink(), title))
            .child(caption_text("agent-terms", words::terms(self.model())))
            .children(
                matches!(self.receiver(), Some(Recipient::External(_))).then(|| {
                    caption_text(
                        "agent-external-terms",
                        tr(
                            "内容交给这台电脑上的外部 Agent，由它发给自己的 AI 服务。Tabula \
                             会记录交给它的内容，但无法列出它实际发出的内容。",
                        ),
                    )
                }),
            )
            .child(caption_text("agent-rules", rules));
        in_view(
            details,
            row()
                .gap_2()
                .child(
                    action_btn("agent-agree", I::Check, tr("允许并继续"))
                        .disabled(!self.takes_yes())
                        .on_click(cx.listener(|s, click, w, cx| {
                            if s.is_from_user(click, w, cx) {
                                s.agree(w, cx);
                            }
                        })),
                )
                .child(
                    tool("agent-refuse", I::X, tr("取消"))
                        .on_click(cx.listener(|s, _, w, cx| s.refuse(w, cx))),
                ),
        )
    }

    fn waiting(&self, waiting: &Waiting, cx: &Context<Self>) -> Div {
        let choice = |yes, more: Option<Button>, no| {
            row()
                .gap_2()
                .flex_wrap()
                .child(
                    action_btn("agent-allow", I::Check, yes)
                        .disabled(!self.takes_yes())
                        .on_click(cx.listener(|s, click, w, cx| {
                            s.accept(click, Verdict::Once, w, cx);
                        })),
                )
                .children(more)
                .child(
                    tool("agent-deny", I::X, no)
                        .on_click(cx.listener(|s, _, w, cx| s.decide(Verdict::Refuse, w, cx))),
                )
        };
        match waiting {
            Waiting::Confirm {
                operation,
                rule,
                title,
                sql,
                service,
                ..
            } => {
                let config = self.access.config();
                let question = tf!(
                    "允许在“{} · {}”上{}？",
                    "Allow this on “{} · {}”: {}?",
                    config.name,
                    config.target_name(),
                    operation.name()
                );
                let sent = match operation {
                    Operation::Structure => tf!(
                        "名称、类型、键、索引和注释会发送到 {service}。",
                        "Names, types, keys, indexes and comments go to {service}."
                    ),
                    Operation::Plan => tf!(
                        "不会执行该语句。计划会发送到 {service}，其中可能包含数据值。",
                        "The statement does not run. The plan goes to {service} and may hold \
                         values from the data."
                    ),
                    // A statement that writes and a plugin have cards of their own.
                    Operation::Query if !self.access.config().kind.is_sql() => tf!(
                        "这是列表中的读取命令，不会写入。最多 50 行结果会发送到 {service}。",
                        "This is a reading command from the list and does not write. Up to 50 \
                         rows of the result go to {service}."
                    ),
                    Operation::Write | Operation::Plugin | Operation::Query => tf!(
                        "以只读方式执行，数据库会拒绝写入。最多 50 行结果会发送到 {service}。",
                        "It runs read-only: the database refuses writes. Up to 50 rows of the \
                         result go to {service}."
                    ),
                };
                let whole = (*rule == Rule::OncePerConversation).then(|| {
                    tool("agent-allow-all", I::ShieldCheck, tr("本次对话允许"))
                        .tooltip(tr("在此对话中不再询问同类操作"))
                        .disabled(!self.takes_yes())
                        .on_click(cx.listener(|s, click, w, cx| {
                            s.accept(click, Verdict::Conversation, w, cx);
                        }))
                });
                let details = column()
                    .gap_2()
                    .child(status("agent-confirm", I::ShieldCheck, ink(), question))
                    .when(sql.is_none(), |card| {
                        card.child(caption_text("agent-confirm-title", title.clone()))
                    })
                    .when_some(sql.as_ref(), |card, sql| {
                        card.child(
                            div()
                                .id("agent-confirm-sql")
                                .test_support()
                                .role(Role::Paragraph)
                                .aria_label(sql.clone())
                                .max_h(rems(9.))
                                .flex_shrink_0()
                                .overflow_y_scroll()
                                .font_family(mono_font())
                                .text_size(px(12.))
                                .child(lines(sql)),
                        )
                    })
                    .child(caption_text("agent-confirm-scope", sent));
                in_view(details, choice(tr("允许这一次"), whole, tr("拒绝")))
            }
            Waiting::Write { draft, .. } => self.write_card(draft, cx),
            Waiting::Settle {
                sql,
                expected,
                affected,
                ..
            } => self.settle_card(sql, *expected, *affected, cx),
            Waiting::Plugin { card, service, .. } => self.plugin_card(card, service, cx),
            Waiting::Preview { text, .. } => {
                let title = tr("即将发送以下内容");
                let details = column()
                    .gap_2()
                    .child(status("agent-preview-title", I::Eye, ink(), title))
                    .child(full_text("agent-preview", tr("将发送的全文"), text));
                in_view(details, choice(tr("发送"), None, tr("停止")))
            }
        }
    }

    fn question(
        title: impl Into<SharedString>,
        detail: &'static str,
        yes: Button,
        cx: &Context<Self>,
    ) -> Div {
        let details = column()
            .gap_2()
            .child(status(
                "agent-question-title",
                I::CircleQuestionMark,
                ink(),
                title,
            ))
            .child(caption_text("agent-question-detail", detail));
        in_view(
            details,
            row().gap_2().child(yes).child(
                tool("agent-question-no", I::X, tr("取消"))
                    .on_click(cx.listener(|s, _, w, cx| s.refuse(w, cx))),
            ),
        )
    }

    fn card(&self, cx: &Context<Self>) -> Option<Div> {
        let body = match &self.phase {
            Phase::Consent(consent) => self.consent(consent, cx),
            Phase::Working(work) => self.waiting(work.waiting.as_ref()?, cx),
            Phase::Keep => Self::question(
                tr("把此对话保存到这台电脑？"),
                tr("保存的内容包括问题、回复、SQL \
                    和查询结果，其中可能有数据库中的数据。内容不加密，也不会同步。"),
                action_btn("agent-keep-yes", I::Save, tr("保存对话"))
                    .disabled(!self.takes_yes())
                    .on_click(cx.listener(|s, click, w, cx| {
                        if s.is_from_user(click, w, cx) {
                            s.keep(w, cx);
                        }
                    })),
                cx,
            ),
            Phase::Forget(saved) => Self::question(
                tf!(
                    "删除已保存的对话“{}”？",
                    "Delete the saved conversation “{}”?",
                    saved.title
                ),
                tr("无法恢复。已在标签页中打开的内容会保留到关闭标签页。"),
                Button::new("agent-forget-yes")
                    .danger()
                    .small()
                    .icon(glyph(I::Trash, 15.))
                    .label(tr("删除对话"))
                    .disabled(!self.takes_yes())
                    .on_click(cx.listener(|s, click, w, cx| {
                        if s.is_from_user(click, w, cx) {
                            s.forget(w, cx);
                        }
                    })),
                cx,
            ),
            Phase::Idle | Phase::Saving => return None,
        };
        Some(
            body.min_h_0()
                .mx_3()
                .mb_2()
                .p_3()
                .rounded(px(8.))
                .border_1()
                .border_color(line())
                .bg(panel()),
        )
    }

    fn level_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.entity();
        let current = self.level.get();
        let blocked = Level::ALL.map(|level| (level, self.access.blocked(level)));
        Button::new("agent-level")
            .ghost()
            .small()
            .text_size(px(12.))
            .icon(glyph(I::ShieldCheck, 14.))
            .label(current.name())
            .accessibility_label(tf!("权限：{}", "Permission: {}", current.name()))
            .tooltip(tf!("权限：{}", "Permission: {}", current.explanation()))
            .dropdown_menu(move |menu, _, _| {
                blocked.into_iter().fold(menu, |menu, (level, missing)| {
                    let owner = owner.clone();
                    let detail = missing.unwrap_or_else(|| level.explanation());
                    let item = PopupMenuItem::new(format!("{} — {detail}", level.name()))
                        .checked(level == current)
                        .disabled(missing.is_some());
                    menu.item(item.on_click(move |_, _, cx| {
                        owner.update(cx, |s, cx| {
                            s.set_level(level);
                            cx.notify();
                        });
                    }))
                })
            })
    }

    fn composer(&self, cx: &Context<Self>) -> Div {
        let owner = cx.entity();
        let settings = owner.clone();
        let receiver = model_menu(
            "agent",
            self.receiver().as_ref(),
            self.models.profiles(),
            &self.models.external().keys().copied().collect::<Vec<_>>(),
            move |receiver, cx| {
                owner.update(cx, |s, cx| {
                    s.chosen = Some(receiver);
                    cx.notify();
                });
            },
            move |cx| settings.update(cx, |_, cx| cx.emit(Ask::OpenSettings)),
        );
        let working = match &self.phase {
            Phase::Working(work) => Some(work.status.clone()),
            _ => None,
        };
        let send = match &working {
            Some(_) => tool("agent-stop", I::Square, tr("停止"))
                .on_click(cx.listener(|s, _, w, cx| s.stop(w, cx)))
                .into_any_element(),
            None => action_btn("agent-send", I::ArrowUp, tr("发送"))
                .disabled(matches!(self.phase, Phase::Consent(_) | Phase::Saving))
                .on_click(cx.listener(|s, _, w, cx| s.submit(w, cx)))
                .into_any_element(),
        };
        let composer = column()
            .flex_shrink_0()
            .gap_1()
            .px_3()
            .pb_2()
            .children(
                self.problem
                    .clone()
                    .map(|text| status("agent-problem", I::TriangleAlert, danger(), text)),
            )
            .children(working.map(|text| status("agent-status", I::Loader, muted(), text)))
            .children(self.mention_list(cx))
            .children(self.attached(cx))
            .children(self.file_list(cx))
            .child(Textarea::new(&self.input).aria_label(tr("Agent 问题")))
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .child(self.level_menu(cx))
                    .child(receiver)
                    .child(self.file_button(cx))
                    .child(div().flex_1())
                    .child(send),
            )
            .when(self.usage != (0, 0), |body| {
                let (input, output) = self.usage;
                body.child(
                    row()
                        .gap_2()
                        .child(caption_text(
                            "agent-usage",
                            tf!(
                                "此对话已用：输入 {input} token，输出 {output} token",
                                "Used in this conversation: {input} input and {output} output \
                                 tokens"
                            ),
                        ))
                        .child(
                            tool("agent-log", I::ScrollText, tr("查看发送记录"))
                                .text_size(px(12.))
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::OpenSettings))),
                        ),
                )
            });
        self.with_mention_keys(composer, cx)
    }
}

impl Render for Agent {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let card = self.card(cx);
        let body = if self.entries.is_empty() {
            // The card needs the room, and the examples have done their work.
            let empty = column().flex_1();
            if card.is_some() {
                empty.into_any_element()
            } else {
                empty.child(self.empty(cx)).into_any_element()
            }
        } else {
            let owner = cx.entity();
            let rows =
                MessageScroller::new("agent-rows", self.scroller.clone(), move |i, _, cx| {
                    owner.update(cx, |s, cx| s.row(i, cx))
                })
                .with_row_style(StyleRefinement::default().pb_2().px_4())
                .with_jump_button_label(tr("回到最新内容"));
            div()
                .flex_1()
                .min_h_0()
                .pt_2()
                .text_size(px(13.))
                .line_height(relative(1.6))
                .child(rows)
                .into_any_element()
        };
        self.with_dropped_files(column(), cx)
            .id("agent")
            .test_support()
            .role(Role::Group)
            .aria_label(tr("Agent 对话"))
            .track_focus(&self.focus)
            .on_action(cx.listener(|s, _: &StopQuery, w, cx| s.stop(w, cx)))
            .on_action(cx.listener(|s, _: &ExecuteQuery, w, cx| s.submit(w, cx)))
            .on_action(cx.listener(|_, _: &CloseQueryTab, _, cx| cx.emit(Ask::Close)))
            .size_full()
            .bg(paper())
            .text_color(ink())
            .child(self.header(cx))
            .child(body)
            .children(card)
            .child(self.composer(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Segment::{Code, Prose},
        segments,
    };

    #[test]
    fn test_should_tell_prose_from_code() {
        assert_eq!(
            segments("看这里：\n```sql\nSELECT 1;\n\nSELECT 2;\n```\n\n完。\n"),
            [
                Prose("看这里："),
                Code("SELECT 1;\n\nSELECT 2;"),
                Prose("完。")
            ]
        );
        assert_eq!(segments("a\n  ```\nSELECT"), [Prose("a"), Code("SELECT")]);
        assert_eq!(segments("用 ``` 表示"), [Prose("用 ``` 表示")]);
        assert!(segments("\n```\n").is_empty());
    }
}

//! What the tab of a conversation shows.
//!
//! The text of the model is shown as text: links do not open and images do not load, because both
//! could carry data out.
use gpui_kit::{
    base::{POPUP_PRIORITY, layer_priority},
    component::{ThemeStyled as _, message_scroller::MessageScroller},
};

use super::{
    super::ai_parts::{caption_text, full_text, status, status_icon},
    external::Discovery,
    picker::Menu,
    *,
};

/// A part of a reply: prose, or the content of a code block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Segment<'a> {
    Prose(&'a str),
    Code { start: usize, sql: &'a str },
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
            let start = range.start;
            let part = text.get(range)?.trim_matches('\n').trim_end();
            (!part.trim().is_empty()).then_some(if code {
                Segment::Code { start, sql: part }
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
        StepState::Running => (I::LoaderCircle, muted(), tr("正在执行")),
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
    fn header(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let zoomed = self.owner.upgrade().is_some_and(|owner| {
            owner
                .read(cx)
                .dock_area
                .as_ref()
                .is_some_and(|area| area.read(cx).is_zoomed())
        });
        let title = self.thread_name();
        let zoom = if zoomed {
            (I::Minimize2, tr("还原面板"))
        } else {
            (I::Maximize2, tr("展开面板"))
        };
        row()
            .gap_0p5()
            .flex_shrink_0()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(line())
            .child(self.menu(
                Menu::Threads,
                icon_btn("agent-threads", I::ClockArrowLeft, tr("切换对话")),
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .truncate()
                    .font_medium()
                    .text_size(rems(0.88))
                    .id("agent-thread-title")
                    .test_support()
                    .role(Role::Heading)
                    .aria_label(title.clone())
                    .cursor_pointer()
                    .child(title)
                    .on_click(cx.listener(|s, click: &ClickEvent, w, cx| {
                        if click.click_count() == 2 {
                            s.rename(w, cx);
                        }
                    })),
            )
            .when(!self.entries.is_empty(), |bar| {
                let current = self.kept.is_some() && !self.unsaved;
                let name = if current {
                    tr("对话已保存")
                } else {
                    tr("保存对话")
                };
                bar.child(
                    icon_btn("agent-keep", if current { I::Check } else { I::Save }, name)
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
            .child(self.menu(
                Menu::New,
                icon_btn("agent-new", I::Plus, tr("选择 Agent 新建对话")),
                cx,
            ))
            .child(
                icon_btn("agent-zoom", zoom.0, zoom.1)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::Zoom))),
            )
            .child(self.menu(
                Menu::More,
                icon_btn("agent-more", I::Ellipsis, tr("更多对话操作")),
                cx,
            ))
    }

    /// The database stays visible even as other tabs and connections change.
    fn target_label(&self) -> impl IntoElement + use<> {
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
            .gap_1()
            .min_w_0()
            .text_xs()
            .text_color(muted())
            .child(engine_icon(&config.kind))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(format!("{} · {database}", config.name)),
            )
            .child(dot(environment_color(&config.environment)))
            .child(div().max_w(rems(7.)).truncate().child(environment))
            .when(mode.is_some(), |bar| bar.child(glyph(I::Lock, 12.)))
            .when(!self.known, |bar| {
                bar.child(div().text_color(danger()).child(tr("连接已删除")))
            })
    }

    fn welcome(&self, cx: &Context<Self>) -> Option<Div> {
        if !self.entries.is_empty() || self.receiver().is_some() || self.thread.welcome_closed {
            return None;
        }
        let (intro, _) = words::start(self.model(), self.level.get());
        Some(
            column()
                .gap_2()
                .mx_3()
                .mt_3()
                .p_3()
                .rounded_md()
                .bg(panel())
                .child(
                    row()
                        .gap_2()
                        .child(glyph(I::Bot, 16.).text_color(accent()))
                        .child(
                            div()
                                .flex_1()
                                .font_semibold()
                                .child(tr("开始使用 Tabula Agent")),
                        )
                        .child(
                            icon_btn("agent-dismiss-welcome", I::X, tr("关闭引导")).on_click(
                                cx.listener(|s, _, w, cx| {
                                    s.thread.welcome_closed = true;
                                    s.focus_editor(w, cx);
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .child(caption_text("agent-intro", intro))
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            action_btn("agent-setup-provider", I::Server, tr("配置提供商"))
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(Ask::OpenSettings(Section::Providers))
                                })),
                        )
                        .child(
                            tool("agent-setup-external", I::Plus, tr("添加外部 Agent")).on_click(
                                cx.listener(|_, _, _, cx| {
                                    cx.emit(Ask::OpenSettings(Section::External))
                                }),
                            ),
                        ),
                ),
        )
    }

    fn row(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        match self.entries.get(index) {
            None => div().children(self.progress(cx)).into_any_element(),
            Some(Entry::Question(prompt)) => self.sent_prompt(prompt, cx),
            Some(Entry::Text { id, text }) => self.answer(index, *id, text, cx),
            Some(Entry::Step {
                step,
                opened,
                shows_data,
            }) => self.step(step, opened.as_ref(), *shows_data, cx),
            Some(Entry::Notice { id, text }) => row()
                .id(("agent-notice", *id))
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

    fn sent_prompt(&self, prompt: &SentPrompt, cx: &Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
        let id = prompt.id;
        let editable = self.can_revise(cx);
        let hint = if self.has_draft(cx) {
            tr("请先处理输入框里的草稿和附件")
        } else if prompt.original.is_some() {
            tr("编辑为追问。文件需重新附加")
        } else {
            tr("编辑为追问。已保存的对话只保留文字，请重新添加引用和文件")
        };
        row()
            .justify_end()
            .gap_1()
            .child(
                icon_btn(("agent-revise", id), I::Pencil, hint)
                    .accessibility_label(tr("编辑为追问"))
                    .disabled(!editable)
                    .on_click(cx.listener(move |s, _, w, cx| s.revise(id, w, cx))),
            )
            .child(
                div()
                    .id(("agent-question", id))
                    .test_support()
                    .role(Role::Paragraph)
                    .aria_label(prompt.shown.clone())
                    .max_w(relative(0.85))
                    .px_3()
                    .py_2()
                    .rounded(px(8.))
                    .bg(selected())
                    .when(editable, |bubble| {
                        bubble
                            .cursor_pointer()
                            .hover(|s| s.bg(hover()))
                            .on_click(cx.listener(move |s, _, w, cx| s.revise(id, w, cx)))
                    })
                    .child(lines(&prompt.shown)),
            )
            .context_menu(move |menu, _, cx| Self::message_menu(&owner, id, menu, cx))
            .into_any_element()
    }

    fn answer(&self, index: usize, id: u64, text: &str, cx: &Context<Self>) -> AnyElement {
        let arriving = self.is_working() && index + 1 == self.entries.len();
        // A remark before a step is not an answer.
        let leads_on = matches!(self.entries.get(index + 1), Some(Entry::Step { .. }));
        let parts = segments(text).into_iter().map(|found| {
            let (start, sql) = match found {
                Segment::Prose(text) => return lines(text).into_any_element(),
                Segment::Code { start, sql } => (start, sql),
            };
            let name = |what: &str| SharedString::from(format!("agent-{what}-{id}-{start}"));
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
        let owner = cx.weak_entity();
        column()
            .id(("agent-answer", id))
            .test_support()
            .role(Role::Paragraph)
            .aria_label(whole.clone())
            .gap_2()
            .children(parts)
            .when(!arriving && !leads_on, |answer| {
                answer.child(
                    row().child(
                        icon_btn(("agent-copy-answer", id), I::Copy, tr("复制回复"))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(whole.clone().into())),
                    ),
                )
            })
            .context_menu(move |menu, _, cx| Self::message_menu(&owner, id, menu, cx))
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
            .child(status_icon(icon, 14., color))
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
            .when(self.changes_service(consent), |details| {
                details.child(status(
                    "agent-history-transfer",
                    I::TriangleAlert,
                    warning(),
                    tr(
                        "此服务将收到对话历史，其中可能包含之前的提问、回复和查询结果。\
                         若只想发送新问题，请新建对话。",
                    ),
                ))
            })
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

    fn model_button(&self, cx: &Context<Self>) -> AnyElement {
        let (name, full) = if let Some(kind) = self.external() {
            let name = self.vendor.label(kind);
            (name.clone(), name)
        } else if let Some(Recipient::Profile(id)) = self.receiver()
            && let Some(p) = self.models.get(&id)
        {
            (
                p.model.clone(),
                format!("{} · {} · {}", p.name, p.model, p.host()),
            )
        } else {
            (tr("选择模型").to_owned(), tr("选择模型").to_owned())
        };
        let mut label = name.chars().take(24).collect::<String>();
        if name.chars().count() > 24 {
            label.push('…');
        }
        let status = match &self.vendor.discovery {
            Discovery::Loading { .. } => Some((tr("正在读取可用模型…"), I::LoaderCircle, muted())),
            Discovery::Failed(message) => Some((message.as_str(), I::TriangleAlert, danger())),
            _ => None,
        };
        let hint = status.map_or(full.clone(), |(text, _, _)| format!("{full}\n{text}"));
        let toggle = Button::new("agent-model")
            .ghost()
            .small()
            .text_size(rems(0.8))
            .when_some(status, |btn, (_, icon, color)| {
                btn.child(status_icon(icon, 13., color))
            })
            .label(label)
            .tooltip(hint.clone())
            .accessibility_label(hint)
            .child(glyph(I::ChevronDown, 12.));
        self.menu(Menu::Models, toggle, cx).into_any_element()
    }

    fn send_buttons(&self, cx: &Context<Self>) -> Div {
        let empty = self.input.read(cx).value().trim().is_empty();
        let blocked = empty || self.files.is_reading() || !self.known;
        let send = if let Phase::Working(work) = &self.phase {
            row()
                .gap_1()
                .when(!empty && work.waiting.is_none(), |r| {
                    r.child(
                        icon_btn("agent-enqueue", I::ListPlus, tr("加入队列"))
                            .disabled(blocked || work.stop.is_cancelled())
                            .on_click(cx.listener(|s, _, w, cx| s.enqueue(w, cx))),
                    )
                })
                .child(
                    icon_btn("agent-stop", I::Square, tr("停止"))
                        .disabled(work.stop.is_cancelled())
                        .on_click(cx.listener(|s, _, w, cx| s.stop(w, cx))),
                )
        } else {
            let can_send = !blocked && matches!(self.phase, Phase::Idle);
            row().child(
                icon_btn("agent-send", I::Send, tr("发送"))
                    .disabled(!can_send)
                    .when(can_send, |b| b.text_color(accent()))
                    .on_click(cx.listener(|s, _, w, cx| s.submit(w, cx))),
            )
        };
        let mode = self.level.get();
        let level = tool("agent-level", I::ShieldCheck, mode.name())
            .text_size(rems(0.8))
            .child(glyph(I::ChevronDown, 12.))
            .accessibility_label(tf!("权限：{}", "Permission: {}", mode.name()))
            .tooltip(tf!("权限：{}", "Permission: {}", mode.explanation()));
        row()
            .gap_0p5()
            .flex_wrap()
            .justify_end()
            .child(self.menu(Menu::Modes, level, cx))
            .when_some(self.vendor.effort(), |bar, name| {
                let hint = tf!("思考强度：{name}", "Reasoning effort: {name}");
                let button = Button::new("agent-effort")
                    .ghost()
                    .small()
                    .text_size(rems(0.8))
                    .label(name.chars().take(14).collect::<String>())
                    .accessibility_label(hint.clone())
                    .tooltip(hint)
                    .child(glyph(I::ChevronDown, 12.));
                bar.child(self.menu(Menu::Effort, button, cx))
            })
            .child(self.model_button(cx))
            .child(send)
    }

    fn footer(&self, cx: &Context<Self>) -> Div {
        let usage = (self.usage != (0, 0)).then(|| {
            let (input, output) = self.usage;
            let hint = tf!(
                "此对话已用：输入 {input} token，输出 {output} token",
                "Used in this conversation: {input} input and {output} output tokens"
            );
            icon_btn("agent-usage", I::ChartPie, hint)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::OpenSettings(Section::Journal))))
        });
        row()
            .flex_shrink_0()
            .flex_wrap()
            .justify_between()
            .gap_1()
            .child(
                row()
                    .min_w_0()
                    .gap_1()
                    .child(self.menu(
                        Menu::Context,
                        icon_btn("agent-context", I::Plus, tr("添加上下文")),
                        cx,
                    ))
                    .child(self.target_label())
                    .children(usage),
            )
            .child(self.send_buttons(cx))
    }

    /// Textarea completions keep focus in the draft. Resolve the caret after the
    /// textarea has laid out this frame, including wrapping and scrolling.
    fn completions(&self, fills: bool, cx: &Context<Self>) -> Option<Deferred> {
        if self.picker.is_open() || self.input.read(cx).is_composing() {
            return None;
        }
        let list = self
            .command_list(cx)
            .or_else(|| self.mention_list(cx))?
            .test_support()
            .w(rems(22.))
            .p_1()
            .popover_style(cx)
            .occlude()
            .capture_any_mouse_down(|_, w, _| w.prevent_default())
            .on_mouse_down_out(cx.listener(|s, _, _, cx| {
                s.dismiss_completions(cx);
            }));
        let input = self.input.downgrade();
        let menu = canvas(
            move |_, w, cx| {
                let input = input.upgrade()?;
                if !input.focus_handle(cx).is_focused(w) {
                    return None;
                }
                let geometry = input.read(cx).prepaint_caret_geometry()?;
                let mut caret = geometry.cursor_bounds();
                caret.origin.y += geometry.scroll_offset().y;
                caret.size.height = geometry.line_height();
                let gap = w.rem_size() * 0.25;
                // Keep the controls below a compact composer clear. GPUI flips
                // the menu to the other side if the preferred side is full.
                let (anchor, edge, dy) = if fills {
                    (Anchor::TopLeft, Anchor::BottomLeft, gap)
                } else {
                    (Anchor::BottomLeft, Anchor::TopLeft, -gap)
                };
                let mut popup = anchored()
                    .anchor(anchor)
                    .attach(caret, edge)
                    .offset(point(-gap, dy))
                    .snap_to_window_with_margin(gap)
                    .child(list)
                    .into_any_element();
                let space = w.viewport_size().map(AvailableSpace::Definite);
                popup.prepaint_as_root(Point::default(), space, w, cx);
                Some(popup)
            },
            |_, popup, w, cx| {
                if let Some(mut popup) = popup {
                    popup.paint(w, cx);
                }
            },
        )
        .absolute();
        Some(deferred(menu).with_priority(layer_priority(POPUP_PRIORITY)))
    }

    fn composer(&self, fills: bool, cx: &Context<Self>) -> Div {
        let textarea = Textarea::new(&self.input)
            .appearance(false)
            .bordered(false)
            .font_family(mono_font())
            .text_size(rems(0.88))
            .aria_label(tr("Agent 问题"))
            .h(relative(1.));
        let field = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .child(textarea)
            .children(self.completions(fills, cx));
        let editor = row()
            .items_start()
            .min_h_0()
            .map(|r| if fills { r.flex_1() } else { r.h(rems(4.6)) })
            .child(self.with_completion_keys(field, cx))
            .when(!self.entries.is_empty(), |r| {
                r.child(
                    icon_btn(
                        "agent-expand-input",
                        if fills { I::Minimize2 } else { I::Maximize2 },
                        self.expand_label(),
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.expand_editor(w, cx))),
                )
            });
        column()
            .gap_1()
            .px_2()
            .pb_2()
            .pt_1()
            .min_h_0()
            .when(fills, |c| c.flex_1())
            .when(!self.entries.is_empty(), |c| {
                c.border_t_1().border_color(line())
            })
            .children(
                self.problem
                    .clone()
                    .map(|text| status("agent-problem", I::TriangleAlert, danger(), text)),
            )
            .when(fills, |c| c.children(self.progress(cx)))
            .children(self.pending_messages(cx))
            .children(self.attached(cx))
            .children(self.file_list(cx))
            .child(editor)
            .child(self.footer(cx))
    }
}

impl Render for Agent {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let card = self.card(cx);
        let empty = self.entries.is_empty();
        let fills = (empty || self.thread.expanded) && card.is_none();
        let owner = cx.entity();
        let body = self
            .with_dropped_files(column(), cx)
            .size_full()
            .overflow_hidden()
            .bg(paper())
            .text_color(ink())
            .child(self.header(cx))
            .children(self.edit_bar(cx))
            .when(empty && card.is_none(), |page| {
                page.children(self.welcome(cx))
                    .children(self.closed_plugins())
            })
            .when(!empty && !fills, |page| {
                let rows =
                    MessageScroller::new("agent-rows", self.scroller.clone(), move |i, _, cx| {
                        owner.update(cx, |s, cx| {
                            div()
                                .when(s.matched() == Some(i), |row| {
                                    row.bg(selected()).rounded_md()
                                })
                                .child(s.row(i, cx))
                        })
                    })
                    .with_row_style(StyleRefinement::default().pb_2().px_3())
                    .with_jump_button_label(tr("回到最新内容"));
                page.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .pt_2()
                        .text_size(rems(0.88))
                        .line_height(relative(1.6))
                        .child(rows),
                )
            })
            .when(empty && card.is_some(), |page| page.child(div().flex_1()))
            .children(card)
            .child(self.composer(fills, cx));
        self.with_thread_keys(body, cx)
            .id("agent")
            .test_support()
            .role(Role::Group)
            .aria_label(tr("Agent 对话"))
            .track_focus(&self.focus)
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
                Code {
                    start: "看这里：\n```sql\n".len(),
                    sql: "SELECT 1;\n\nSELECT 2;"
                },
                Prose("完。")
            ]
        );
        assert_eq!(
            segments("a\n  ```\nSELECT"),
            [
                Prose("a"),
                Code {
                    start: "a\n  ```\n".len(),
                    sql: "SELECT"
                }
            ]
        );
        assert_eq!(segments("用 ``` 表示"), [Prose("用 ``` 表示")]);
        assert!(segments("\n```\n").is_empty());
    }
}

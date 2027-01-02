//! What the tab of a conversation shows.
//!
//! Model replies are rendered as Markdown with link navigation disabled and image loading blocked
//! so neither can carry data out.
use gpui_kit::{
    ClickEvent, ImageCacheError, ImageSource, Overflow, WhiteSpace,
    component::{
        ThemeStyled as _,
        message_scroller::MessageScroller,
        text::{TextView, TextViewStyle},
    },
};

use super::{
    super::ai_parts::{caption_text, full_text, status, status_icon},
    commands::Command,
    external::Discovery,
    picker::Menu,
    *,
};
use crate::ai::{is_sql_language, sql_suggestions};

/// TextView style tuned for the Agent panel: compact paragraph spacing, restrained heading scale
/// matching Zed's `MarkdownFont::Agent`, horizontal scroll on wide tables/code blocks, and top
/// padding reserved for code block actions once streaming completes.
fn agent_markdown_style(arriving: bool) -> TextViewStyle {
    let mut code_block = StyleRefinement::default();
    code_block.overflow.x = Some(Overflow::Scroll);
    code_block.text.white_space = Some(WhiteSpace::Nowrap);
    if !arriving {
        code_block.padding.top = Some(px(36.).into());
    }
    let mut table = StyleRefinement::default();
    table.overflow.x = Some(Overflow::Scroll);
    TextViewStyle::default()
        .paragraph_gap(rems(0.5))
        .heading_font_size(|level, base| match level {
            1 => base * 1.25,
            2 => base * 1.15,
            3 => base * 1.05,
            _ => base,
        })
        .code_block(code_block)
        .table(table)
}

/// Text with one element for each line, so that a longer reply only lays out its last line again.
pub(super) fn lines(text: &str) -> Div {
    let line = |line: &str| div().min_h(rems(0.6)).child(line.to_owned());
    column().children(text.lines().map(line))
}

pub(super) fn level_icon(level: Level) -> I {
    match level {
        Level::Minimal => I::MessageSquare,
        Level::Schema => I::TableProperties,
        Level::Read => I::Search,
        Level::Write => I::Pencil,
        Level::Bypass => I::ShieldOff,
    }
}

pub(super) fn step_look(step: &Step) -> (I, Rgba, &'static str) {
    if step.kind == StepKind::Question {
        match step.state {
            StepState::Asking => {
                let state = by_locale("等待回答", "Waiting for an answer");
                return (I::CircleQuestionMark, warning(), state);
            }
            StepState::Done => return (I::CircleCheck, good(), by_locale("已回答", "Answered")),
            StepState::Refused => return (I::Ban, muted(), by_locale("已跳过", "Skipped")),
            _ => {}
        }
    }
    if step.kind == StepKind::Draft && step.state == StepState::Done {
        let state = by_locale("待审阅", "To review");
        return (I::SquareTerminal, muted(), state);
    }
    match step.state {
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
                    .hover(|title| title.text_color(accent()))
                    .on_click(cx.listener(|s, _, w, cx| s.rename(w, cx))),
            )
            .when(self.title_job.is_some(), |bar| {
                bar.child(
                    icon_btn(
                        "agent-stop-title",
                        I::Square,
                        by_locale("停止生成标题", "Stop generating title"),
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.title_job = None;
                        cx.notify();
                    })),
                )
            })
            .when(!self.entries.is_empty(), |bar| {
                let current = self.kept.is_some() && !self.unsaved;
                let name = if current {
                    tr("对话已保存")
                } else {
                    tr("保存对话")
                };
                bar.child(
                    icon_btn("agent-keep", if current { I::Check } else { I::Save }, name)
                        .disabled(
                            current
                                || self.title_job.is_some()
                                || !matches!(self.phase, Phase::Idle),
                        )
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
        let (intro, _) = self.introduction();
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

    fn suggestions(&self, cx: &Context<Self>) -> Stateful<Div> {
        let spacer = column()
            .id("agent-empty")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .justify_end()
            .px_3()
            .pb_2()
            .gap_0p5();
        if self.welcome(cx).is_some() {
            return spacer;
        }
        let model = self.model();
        let (intro, examples) = self.introduction();
        let cmd_btn = |id: &'static str, icon: I, cmd: Command| {
            tool(id, icon, cmd.label().1)
                .w_full()
                .justify_start()
                .on_click(cx.listener(move |s, _, w, cx| s.perform_command(cmd, w, cx)))
        };
        let mut group = column()
            .id("agent-suggestions")
            .test_support()
            .role(Role::Group)
            .aria_label(intro)
            .gap_0p5()
            .child(
                div()
                    .mb_1()
                    .child(caption_text("agent-suggestions-intro", intro)),
            );
        if self.has_editor_sql(cx) {
            group = group
                .child(cmd_btn(
                    "agent-suggest-explain",
                    I::Sparkles,
                    Command::Explain,
                ))
                .child(cmd_btn("agent-suggest-optimize", I::Zap, Command::Optimize));
        }
        if self.offers_schema() && !matches!(model, DataModel::KeyValue | DataModel::Document) {
            group = group.child(cmd_btn(
                "agent-suggest-schema",
                I::TableProperties,
                Command::Schema,
            ));
        }
        if self.offers_schema() {
            group = group.child(cmd_btn(
                "agent-suggest-table",
                words::icon(model),
                Command::Table,
            ));
        }
        for (id, text) in examples {
            let suffix = id.strip_prefix("agent-example-").unwrap_or(id);
            let btn_id = SharedString::from(format!("agent-suggest-{suffix}"));
            group = group.child(
                tool(btn_id, I::MessageSquare, text)
                    .w_full()
                    .justify_start()
                    .on_click(cx.listener(move |s, _, w, cx| s.insert_text(text, w, cx))),
            );
        }
        spacer.child(group)
    }

    fn row(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        match self.entries.get(index) {
            None => div().children(self.progress(cx)).into_any_element(),
            Some(Entry::Question(prompt)) => self.sent_prompt(prompt, cx),
            Some(Entry::Text { id, text, stats }) => {
                let stats = stats
                    .as_ref()
                    .filter(|_| self.models.preferences.show_turn_stats);
                self.answer(index, *id, text, stats, cx)
            }
            Some(Entry::Step {
                step,
                opened,
                shows_data,
            }) if step.kind != StepKind::Draft => self.step(step, opened.as_ref(), *shows_data, cx),
            Some(Entry::Step { step, .. }) => self.draft_card(step, cx),
            Some(Entry::Thought(thought)) => self.thought(index, thought, cx),
            Some(Entry::Summary { id, text, expanded }) => {
                let id = *id;
                let icon = if *expanded {
                    I::ChevronDown
                } else {
                    I::ChevronRight
                };
                let label = if *expanded {
                    tr("收起对话摘要")
                } else {
                    tr("查看对话摘要")
                };
                column()
                    .gap_1()
                    .child(
                        row()
                            .flex_wrap()
                            .gap_2()
                            .child(glyph(I::ListCollapse, 15.).text_color(muted()))
                            .child(caption_text("agent-summary-label", tr("已压缩上下文")))
                            .child(tool(("agent-summary", id), icon, label).on_click(
                                cx.listener(move |s, _, _, cx| s.toggle_summary(id, cx)),
                            )),
                    )
                    .when(*expanded, |col| {
                        col.child(caption_text(
                            "agent-summary-detail",
                            tr("后续请求只保留以下问答摘录和新消息。完整记录仍在上方。"),
                        ))
                        .child(
                            div()
                                .id(("agent-summary-body", id))
                                .test_support()
                                .role(Role::Paragraph)
                                .aria_label(text.clone())
                                .max_h(rems(15.))
                                .overflow_y_scroll()
                                .p_2()
                                .text_sm()
                                .bg(hover())
                                .child(text.clone()),
                        )
                    })
                    .into_any_element()
            }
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
                .when(
                    self.resumable
                        && index + 1 == self.entries.len()
                        && matches!(self.phase, Phase::Idle),
                    |notice| {
                        notice.child(
                            tool("agent-resume", I::Play, by_locale("继续", "Continue"))
                                .tooltip(by_locale(
                                    "让 Agent 从中断的地方继续",
                                    "Let the agent go on from where it stopped",
                                ))
                                .on_click(cx.listener(|s, _, w, cx| s.resume(w, cx))),
                        )
                    },
                )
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

    fn render_answer_markdown(
        &self,
        id: u64,
        text: &str,
        arriving: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let view = TextView::markdown(("agent-md", id), text.to_owned())
            .style(agent_markdown_style(arriving))
            .selectable(true)
            .link(|_, _| None)
            .on_link_click(|_, _, _, _| {})
            .image_source(|_| {
                ImageSource::from(|_: &mut Window, _: &mut App| {
                    Some(Err(ImageCacheError::Asset("blocked".into())))
                })
            });
        let view = if arriving {
            view
        } else {
            let owner = cx.weak_entity();
            let blocks = sql_suggestions(text);
            let editor = self.access.config().kind.is_sql() && self.models.preferences.enabled;
            let direct = !self.models.preferences.require_sql_review;
            view.code_block_actions(move |block, _, _| {
                let sql = block.code().trim_end_matches(['\r', '\n']).to_owned();
                let lang = block.lang().filter(|lang| !lang.is_empty());
                let can_edit = editor
                    && lang.as_ref().is_some_and(|lang| is_sql_language(lang))
                    && blocks.iter().any(|block| block == sql.trim());
                let review_owner = owner.clone();
                let review = sql.trim().to_owned();
                let (inserted, opened, copied) = (sql.clone(), sql.clone(), sql);
                let (insert_owner, open_owner) = (owner.clone(), owner.clone());
                row()
                    .items_center()
                    .gap_1()
                    .when_some(lang, |bar, lang| {
                        bar.child(
                            div()
                                .text_size(px(11.))
                                .text_color(muted())
                                .pr_1()
                                .child(lang),
                        )
                    })
                    .when(can_edit, |bar| {
                        bar.child(
                            icon_btn("review", I::ListChecks, tr("审阅 SQL 修改")).on_click(
                                move |_, _, cx| {
                                    let _ = review_owner.update(cx, |_, cx| {
                                        cx.emit(Ask::ReviewSql(review.clone()))
                                    });
                                },
                            ),
                        )
                        .when(direct, |bar| {
                            bar.child(
                                icon_btn("insert", I::CornerDownLeft, tr("填入当前查询")).on_click(
                                    move |_, _, cx| {
                                        let _ = insert_owner.update(cx, |_, cx| {
                                            cx.emit(Ask::InsertSql(inserted.clone()))
                                        });
                                    },
                                ),
                            )
                        })
                        .child(
                            icon_btn("open", I::SquareTerminal, tr("在查询中打开")).on_click(
                                move |_, _, cx| {
                                    let _ = open_owner
                                        .update(cx, |_, cx| cx.emit(Ask::OpenSql(opened.clone())));
                                },
                            ),
                        )
                    })
                    .child(
                        icon_btn("copy", I::Copy, tr("复制"))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(copied.clone().into())),
                    )
            })
        };
        view.into_any_element()
    }

    fn answer(
        &self,
        index: usize,
        id: u64,
        text: &str,
        stats: Option<&SharedString>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let arriving = self.is_working() && index + 1 == self.entries.len();
        // A remark before a step is not an answer.
        let leads_on = matches!(
            self.entries.get(index + 1),
            Some(Entry::Step { .. } | Entry::Thought(_))
        );
        let whole = text.to_owned();
        let owner = cx.weak_entity();
        column()
            .id(("agent-answer", id))
            .test_support()
            .role(Role::Paragraph)
            .aria_label(whole.clone())
            .gap_2()
            .child(self.render_answer_markdown(id, text, arriving, cx))
            .when(!arriving && !leads_on, |answer| {
                answer.child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            icon_btn(("agent-copy-answer", id), I::Copy, tr("复制回复")).on_click(
                                move |_, _, cx| cx.write_to_clipboard(whole.clone().into()),
                            ),
                        )
                        .when_some(stats, |bar, text| {
                            bar.child(caption_text(("agent-turn-stats", id), text.clone()))
                        }),
                )
            })
            .context_menu(move |menu, _, cx| Self::message_menu(&owner, id, menu, cx))
            .into_any_element()
    }

    /// What the user can do with the statement of a step.
    pub(super) fn statement_actions(&self, step: &Step, sql: &str, cx: &Context<Self>) -> Div {
        let id = step.id;
        let can_edit = self.models.preferences.enabled && self.access.config().kind.is_sql();
        let (reviewed, inserted, opened) = (sql.to_owned(), sql.to_owned(), sql.to_owned());
        row()
            .gap_1()
            .flex_wrap()
            .when(can_edit, |bar| {
                bar.child(
                    tool(
                        ("agent-step-review", id),
                        I::ListChecks,
                        tr("审阅 SQL 修改"),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(Ask::ReviewSql(reviewed.clone()));
                    })),
                )
            })
            .when(!self.models.preferences.require_sql_review, |bar| {
                bar.child(
                    tool(
                        ("agent-step-insert", id),
                        I::CornerDownLeft,
                        tr("填入当前查询"),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(Ask::InsertSql(inserted.clone()));
                    })),
                )
            })
            .child(
                tool(
                    ("agent-step-open", id),
                    I::SquareTerminal,
                    tr("在查询中打开"),
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(Ask::OpenSql(opened.clone()));
                })),
            )
            .when_some(step.check.clone(), |bar, check| {
                bar.child(
                    tool(("agent-step-check", id), I::ListChecks, tr("打开核对查询")).on_click(
                        cx.listener(move |_, _, _, cx| {
                            cx.emit(Ask::OpenSql(check.clone()));
                        }),
                    ),
                )
            })
    }

    /// One line for each step. It opens to show the statement and everything that was returned.
    fn step(
        &self,
        step: &Step,
        opened: Option<&Entity<EditorState>>,
        shows_data: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (icon, color, state) = step_look(step);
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
            .when(
                step.kind == StepKind::Question && step.state == StepState::Done,
                |body| {
                    body.child(
                        div()
                            .id(("agent-step-answer", id))
                            .test_support()
                            .role(Role::Paragraph)
                            .aria_label(step.result.clone())
                            .pl_6()
                            .pr_2()
                            .child(lines(&step.result)),
                    )
                },
            )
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
                                .child(self.statement_actions(step, sql, cx))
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
        let service =
            Kind::by_key(&consent.service).map_or(consent.service.as_str(), |kind| kind.name());
        let title = if consent.minimal {
            tf!(
                "允许向 {service} 发送对话和附件？",
                "Send messages and attachments to {service}?"
            )
        } else if !self.offers_schema() {
            tf!(
                "允许向 {service} 发送“{}”的对话及工具结果？",
                "Share the thread for “{}” and tool results with {service}?",
                config.name
            )
        } else {
            tf!(
                "允许 Agent 查看“{}”的结构，并发送到 {}？",
                "Let the agent read the structure of “{}” and send it to {}?",
                config.name,
                service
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
            .child(caption_text(
                "agent-terms",
                if consent.minimal {
                    words::start(self.model(), Level::Minimal).0
                } else {
                    words::terms(self.model())
                },
            ))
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
            .when(!consent.minimal, |details| {
                details.child(caption_text(
                    "agent-rules",
                    self.sharing_rules(&environment),
                ))
            });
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
                let question = if *operation == Operation::Skill {
                    tr("允许 Agent 读取这项技能？").to_owned()
                } else {
                    tf!(
                        "允许在“{} · {}”上{}？",
                        "Allow this on “{} · {}”: {}?",
                        config.name,
                        config.target_name(),
                        operation.name()
                    )
                };
                let rows = self.models.preferences.max_result_rows.get();
                let sent = match operation {
                    Operation::Skill => tf!(
                        "技能全文会发送到 {service}。Tabula 不会运行技能中的脚本。",
                        "The full skill text goes to {service}. Tabula does not run its scripts."
                    ),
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
                        "这是列表中的读取命令，不会写入。最多 {rows} 行结果会发送到 {service}。",
                        "This is a reading command from the list and does not write. Up to {rows} \
                         rows of the result go to {service}."
                    ),
                    Operation::Write | Operation::Plugin | Operation::Query => tf!(
                        "以只读方式执行，数据库会拒绝写入。最多 {rows} 行结果会发送到 {service}。",
                        "It runs read-only: the database refuses writes. Up to {rows} rows of the \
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
            Waiting::Inquiry { card, .. } => self.inquiry_card(card, cx),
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
            Phase::Title(preview) => {
                let target = &preview.target;
                let name = format!("{} · {}", target.model, target.endpoint.label());
                let title = tf!(
                    "发送以下摘录给 {name} 生成标题？",
                    "Send this excerpt to {name} to generate a title?"
                );
                let details = column()
                    .gap_2()
                    .child(status("agent-title-receiver", I::Eye, ink(), title))
                    .child(full_text(
                        "agent-title-preview",
                        tr("将发送的全文"),
                        &preview.text,
                    ));
                let actions = row()
                    .gap_2()
                    .child(
                        action_btn(
                            "agent-generate-title",
                            I::Sparkles,
                            by_locale("生成标题", "Generate title"),
                        )
                        .disabled(!self.takes_yes())
                        .on_click(cx.listener(|s, click, w, cx| {
                            if s.is_from_user(click, w, cx) {
                                s.confirm_title(w, cx);
                            }
                        })),
                    )
                    .child(
                        tool("agent-title-cancel", I::X, tr("取消"))
                            .on_click(cx.listener(|s, _, w, cx| s.refuse(w, cx))),
                    );
                in_view(details, actions)
            }
            Phase::Working(work) => self.waiting(work.waiting.as_ref()?, cx),
            Phase::Keep { archive } => Self::question(
                if *archive {
                    tr("将对话保存到本机并关闭？")
                } else {
                    tr("把此对话保存到这台电脑？")
                },
                tr("保存的内容包括问题、回复、SQL \
                    和查询结果，其中可能有数据库中的数据。内容不加密，也不会同步。"),
                action_btn(
                    "agent-keep-yes",
                    I::Save,
                    if *archive {
                        tr("保存并归档")
                    } else {
                        tr("保存对话")
                    },
                )
                .disabled(!self.takes_yes() || (*archive && !self.archive_ready(cx)))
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

    fn profile_button(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.external().is_some()
            || (self.profile.is_none() && self.models.agent_profiles.entries().is_empty())
        {
            return None;
        }
        let name = self.profile.as_ref().map_or_else(
            || by_locale("标准方案", "Standard"),
            |profile| profile.name.as_str(),
        );
        let hint = tf!("Agent 方案：{name}", "Agent profile: {name}");
        let label = if name.chars().count() > 12 {
            format!("{}…", name.chars().take(11).collect::<String>())
        } else {
            name.to_owned()
        };
        let button = tool("agent-profile", I::SlidersHorizontal, label)
            .disabled(!matches!(self.phase, Phase::Idle))
            .text_size(rems(0.8))
            .accessibility_label(hint.clone())
            .tooltip(hint)
            .child(glyph(I::ChevronDown, 12.));
        Some(self.menu(Menu::Profiles, button, cx).into_any_element())
    }

    fn send_buttons(&self, cx: &Context<Self>) -> Div {
        let empty = self.input.read(cx).value().trim().is_empty();
        let blocked = empty
            || self.reading_material()
            || !self.known
            || !self.models.preferences.enabled
            || !self.profile_current(&self.models);
        let send = if let Phase::Working(work) = &self.phase {
            row()
                .gap_1()
                .when(!empty && work.waiting.is_none(), |r| {
                    r.when(self.can_interrupt(), |r| {
                        r.child(
                            icon_btn(
                                "agent-send-now",
                                I::Send,
                                by_locale("中断回复并立即发送", "Interrupt and send now"),
                            )
                            .disabled(blocked)
                            .on_click(cx.listener(|s, _, w, cx| s.send_immediately(w, cx))),
                        )
                    })
                    .child(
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
                    .on_click(cx.listener(|s, click: &ClickEvent, w, cx| {
                        s.submit(click.modifiers().secondary(cx), w, cx)
                    })),
            )
        };
        let mode = self.level.get();
        let level = tool("agent-level", level_icon(mode), mode.name())
            .text_size(rems(0.8))
            .when(mode == Level::Write, |b| b.text_color(warning()))
            .when(mode == Level::Bypass, |b| b.text_color(danger()))
            .child(glyph(I::ChevronDown, 12.))
            .accessibility_label(tf!("权限：{}", "Permission: {}", mode.name()))
            .tooltip(tf!("权限：{}", "Permission: {}", mode.explanation()));
        row()
            .gap_0p5()
            .flex_wrap()
            .justify_end()
            .children(self.profile_button(cx))
            .child(self.menu(Menu::Modes, level, cx))
            .when_some(self.effort_label(), |bar, name| {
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
        let usage = self.last_request_chars.map(|chars| {
            self.menu(
                Menu::Usage,
                icon_btn("agent-usage", I::ChartPie, self.usage_hint(chars)),
                cx,
            )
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
                    .when(self.can_follow(), |r| r.child(self.follow_button(cx)))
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
        Some(ai_input::completion_popup(&self.input, list, fills))
    }

    fn composer(&self, fills: bool, cx: &Context<Self>) -> Div {
        let textarea = self
            .reference_field(cx)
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
            .map(|r| {
                if fills {
                    r.flex_1()
                } else {
                    let lines = f32::from(self.models.preferences.message_editor_min_lines.get());
                    r.h(rems(1.6 + lines * 1.5))
                }
            })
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
            .when(!self.slash.is_open() && !self.picker.is_open(), |body| {
                self.with_preview_keys(body, cx)
            })
            .gap_1()
            .px_2()
            .pb_2()
            .pt_1()
            .min_h_0()
            .when(fills, |c| c.flex_1())
            .when(!fills, |c| c.border_t_1().border_color(line()))
            .children(
                self.problem
                    .clone()
                    .map(|text| status("agent-problem", I::TriangleAlert, danger(), text)),
            )
            .when(!self.models.preferences.enabled, |c| {
                c.child(caption_text(
                    "agent-disabled",
                    tr("AI 功能已关闭，可在 Agent 设置中重新启用。"),
                ))
            })
            .when(!self.profile_current(&self.models), |body| {
                body.child(status(
                    "agent-profile-stale",
                    I::TriangleAlert,
                    warning(),
                    agent_profiles::missing().to_owned(),
                ))
            })
            .when(fills, |c| c.children(self.progress(cx)))
            .when_some(self.guidance(&self.models).label(), |c, label| {
                let hint = tf!("将发送：{label}", "Sends: {label}");
                c.child(
                    row().child(
                        tool("agent-instructions", I::BookOpen, hint)
                            .tooltip(tr("管理常驻指令"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(Ask::OpenSettings(Section::Instructions))
                            })),
                    ),
                )
            })
            .children(self.work_bar(cx))
            .children(self.pending_messages(cx))
            .children(self.context_area(cx))
            .child(editor)
            .child(self.footer(cx))
    }
}

impl Render for Agent {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let card = self.card(cx);
        let editing = self.edit_bar(cx);
        let empty = self.entries.is_empty();
        let fills = !empty && self.thread.expanded && card.is_none();
        let owner = cx.entity();
        let body = self
            .with_dropped_files(column(), cx)
            .size_full()
            .overflow_hidden()
            .bg(paper())
            .text_color(ink())
            .child(self.header(cx))
            .when(!fills && card.is_none() && editing.is_none(), |page| {
                page.children(self.follow_bar(cx))
            })
            .children(editing)
            .when(empty && card.is_none(), |page| {
                page.children(self.welcome(cx))
                    .children(self.closed_plugins())
                    .child(self.suggestions(cx))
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
        let body = match self.models.preferences.content_width {
            ai::ContentWidth::Full => body,
            width => {
                let limit = if width == ai::ContentWidth::Standard {
                    54.
                } else {
                    70.
                };
                div()
                    .size_full()
                    .bg(paper())
                    .child(body.max_w(rems(limit)).mx_auto())
            }
        };
        let body = self.with_sidebar(body, w, cx);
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
    use gpui_kit::{Overflow, WhiteSpace, px, rems};

    use super::agent_markdown_style;

    #[test]
    fn test_should_scale_agent_markdown_headings_and_reserve_action_space() {
        let settled = agent_markdown_style(false);
        let arriving = agent_markdown_style(true);

        assert_eq!(settled.paragraph_gap, rems(0.5));
        assert_eq!(settled.code_block.overflow.x, Some(Overflow::Scroll));
        assert_eq!(
            settled.code_block.text.white_space,
            Some(WhiteSpace::Nowrap)
        );
        assert_eq!(settled.code_block.padding.top, Some(px(36.).into()));
        assert_eq!(arriving.code_block.padding.top, None);
        assert_eq!(settled.table.overflow.x, Some(Overflow::Scroll));

        let Some(resolve) = settled.heading_font_size.as_ref() else {
            panic!("heading_font_size should be set");
        };
        let base = px(14.);
        let (h1, h2, h3, h4, h5) = (
            resolve(1, base),
            resolve(2, base),
            resolve(3, base),
            resolve(4, base),
            resolve(5, base),
        );
        assert!(h1 > h2 && h2 > h3 && h3 > h4);
        assert_eq!(h4, base);
        assert_eq!(h5, base);
    }
}

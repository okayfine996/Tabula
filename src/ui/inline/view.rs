//! What the assistant beside an editor shows.
use super::*;

/// A line of small text that a screen reader announces.
fn status(id: &'static str, icon: I, color: Rgba, text: impl Into<SharedString>) -> AnyElement {
    let text = text.into();
    row()
        .id(id)
        .test_support()
        .role(Role::Status)
        .aria_label(text.clone())
        .gap_2()
        .text_size(px(12.))
        .text_color(color)
        .child(glyph(icon, 14.))
        .child(div().flex_1().min_w_0().child(text))
        .into_any_element()
}

fn full_text(id: &'static str, label: &'static str, text: &Entity<EditorState>) -> Stateful<Div> {
    div().id(id).h(rems(11.)).flex_shrink_0().child(
        Editor::new(text)
            .readonly(true)
            .h(relative(1.))
            .aria_label(label)
            .text_size(px(13.))
            .line_height(relative(1.6)),
    )
}

impl Focusable for Inline {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Inline {
    fn close_button(&self, cx: &Context<Self>) -> Button {
        icon_btn("inline-close", I::X, tr("关闭 AI 助手"))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::Close)))
    }

    /// The model that gets the request, and a choice if there are several.
    fn receiver(&self, cx: &Context<Self>) -> AnyElement {
        let Some(current) = self.profile() else {
            return tool("inline-add-model", I::Plus, tr("添加模型配置"))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::OpenSettings)))
                .into_any_element();
        };
        let title = |profile: &Profile| format!("{} · {}", profile.name, profile.host());
        let button = Button::new("inline-model")
            .ghost()
            .small()
            .text_size(px(12.))
            .label(title(current))
            .tooltip(tr("接收内容的模型"));
        let profiles = self.models.profiles();
        if profiles.len() < 2 {
            return button
                .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::OpenSettings)))
                .into_any_element();
        }
        let owner = cx.entity();
        let choices = profiles
            .iter()
            .map(|p| (p.id.clone(), title(p), p.id == current.id))
            .collect::<Vec<_>>();
        button
            .dropdown_menu(move |menu, _, _| {
                choices.iter().cloned().fold(menu, |menu, (id, title, on)| {
                    let owner = owner.clone();
                    let choose = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        owner.update(cx, |s, cx| {
                            s.model = Some(id.clone());
                            cx.notify();
                        });
                    };
                    menu.item(PopupMenuItem::new(title).checked(on).on_click(choose))
                })
            })
            .into_any_element()
    }

    /// The actions that come with the app and those of the user, the pinned ones first.
    fn action_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.entity();
        let actions = self
            .actions
            .names()
            .into_iter()
            .filter(|name| name != BuiltIn::Ask.name())
            .filter_map(|name| {
                let instruction = self.actions.instruction(&name).ok()?.to_owned();
                Some(if name == BuiltIn::Explain.name() {
                    Task::Explain
                } else {
                    Task::Action { name, instruction }
                })
            })
            .collect::<Vec<_>>();
        Button::new("inline-actions")
            .ghost()
            .small()
            .icon(glyph(I::Zap, 15.))
            .accessibility_label(tr("选择操作"))
            .tooltip(tr("选择操作"))
            .dropdown_menu(move |menu, _, _| {
                actions.iter().cloned().fold(menu, |menu, task| {
                    let owner = owner.clone();
                    let title = Actions::title(task.action()).to_owned();
                    menu.item(PopupMenuItem::new(title).on_click(move |_, w, cx| {
                        owner.update(cx, |s, cx| {
                            s.set_task(task.clone(), w, cx);
                            s.submit(w, cx);
                        });
                    }))
                })
            })
    }

    fn table_tags(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let fixed = self.setting.place == Place::Filter;
        let tag = |table: String| {
            let label = tf!("移除表 {table}", "Remove table {table}");
            let name = SharedString::from(format!("inline-table-{table}"));
            if fixed {
                return div().child(table).into_any_element();
            }
            chip(name)
                .test_support()
                .aria_label(label)
                .h(px(22.))
                .text_size(px(12.))
                .bg(hover())
                .child(table.clone())
                .child(glyph(I::X, 12.))
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.tables.edit(std::slice::from_ref(&table), false);
                    cx.notify();
                }))
                .into_any_element()
        };
        self.tables.tables().into_iter().map(tag).collect()
    }

    fn sent_kinds(&self) -> String {
        let mut kinds = vec![tr("要求").to_owned()];
        if let Some((first, last)) = self.scope.lines().filter(|_| self.scope.sql().is_some()) {
            kinds.push(if first == last {
                tf!("第 {first} 行的 SQL", "SQL on line {first}")
            } else {
                tf!("第 {first}–{last} 行的 SQL", "SQL on lines {first}–{last}")
            });
        }
        kinds.extend(
            self.task
                .material()
                .iter()
                .map(|part| part.source().to_string()),
        );
        if !self.history.is_empty() {
            kinds.push(tr("之前的回复").to_owned());
        }
        if !self.tables.tables().is_empty() {
            kinds.push(tr("表结构").to_owned());
        }
        kinds.join(tr("、"))
    }

    fn asking(&self, cx: &Context<Self>) -> Div {
        column()
            .gap_1()
            .child(
                row()
                    .gap_2()
                    .child(glyph(I::Sparkles, 16.).text_color(accent()))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.prompt)
                                .small()
                                .h(px(30.))
                                .aria_label(tr("AI 要求")),
                        ),
                    )
                    .when(self.setting.place == Place::Editor, |bar| {
                        bar.child(self.action_menu(cx))
                    })
                    .child(
                        action_btn("inline-send", I::ArrowUp, tr("生成"))
                            .on_click(cx.listener(|s, _, w, cx| s.submit(w, cx))),
                    )
                    .child(self.close_button(cx)),
            )
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .text_size(px(12.))
                    .text_color(muted())
                    .when(!self.task.needs_request(), |line| {
                        let name = Actions::title(self.task.action()).to_owned();
                        line.child(
                            div()
                                .id("inline-task")
                                .test_support()
                                .aria_label(name.clone())
                                .text_color(ink())
                                .child(name),
                        )
                    })
                    .child(self.receiver(cx))
                    .child(caption_text(
                        "inline-contents",
                        tf!("将发送：{}", "Sends: {}", self.sent_kinds()),
                    ))
                    .children(self.table_tags(cx))
                    .child(
                        tool("inline-full", I::Eye, tr("查看全文"))
                            .text_size(px(12.))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.preview_once = true;
                                s.submit(w, cx);
                            })),
                    ),
            )
    }

    fn consent(&self, consent: &Consent, cx: &Context<Self>) -> Div {
        let (connection, service) = (&self.setting.connection.1, &consent.service);
        let title = tf!(
            "允许将“{connection}”的结构发送到 {service}？",
            "Send the structure of “{connection}” to {service}?"
        );
        column()
            .gap_2()
            .child(status("inline-consent", I::ShieldCheck, ink(), title))
            .child(caption_text(
                "inline-terms",
                tr("每次请求会发送你的要求、当前 SQL \
                    和相关表的表名、列名、类型与键。修复和优化时还会发送错误信息或执行计划，\
                    其中可能包含数据值。不会发送查询结果，也不会执行 SQL。"),
            ))
            .child(
                row()
                    .gap_2()
                    .child(
                        action_btn("inline-agree", I::Check, tr("允许并继续"))
                            .on_click(cx.listener(|s, _, w, cx| s.agree(w, cx))),
                    )
                    .child(
                        tool("inline-refuse", I::X, tr("取消"))
                            .on_click(cx.listener(|s, _, w, cx| s.cancel(w, cx))),
                    ),
            )
    }

    fn preview(&self, request: &Request, text: &Entity<EditorState>, cx: &Context<Self>) -> Div {
        let receiver = request.receivers.iter().map(|receiver| {
            tf!(
                "发送到 {} · {} · {}",
                "To {} · {} · {}",
                receiver.name,
                receiver.target.endpoint.label(),
                receiver.target.model
            )
        });
        column()
            .gap_2()
            .children(receiver.map(|text| status("inline-receiver", I::Eye, subtext(), text)))
            .child(full_text("inline-preview", tr("将发送的全文"), text))
            .child(
                row()
                    .gap_2()
                    .child(
                        action_btn("inline-confirm", I::ArrowUp, tr("发送"))
                            .on_click(cx.listener(|s, _, w, cx| s.confirm(w, cx))),
                    )
                    .child(
                        tool("inline-back", I::X, tr("取消"))
                            .on_click(cx.listener(|s, _, w, cx| s.cancel(w, cx))),
                    ),
            )
    }

    fn busy(&self, answer: Option<&Answer>, cx: &Context<Self>) -> Div {
        let text = match answer.map(|answer| &answer.state) {
            None => tr("正在准备要发送的内容"),
            Some(AnswerState::Waiting) => tr("正在等待模型回复"),
            Some(AnswerState::Thinking) => tr("模型正在思考"),
            Some(_) => tr("正在生成"),
        };
        let reply = answer
            .map(|answer| answer.text.trim_start())
            .filter(|t| !t.is_empty());
        column()
            .gap_2()
            .child(
                row()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(status(
                        "inline-busy",
                        I::Loader,
                        muted(),
                        text,
                    )))
                    .child(
                        tool("inline-stop", I::Square, tr("停止"))
                            .on_click(cx.listener(|s, _, w, cx| s.cancel(w, cx))),
                    ),
            )
            .when_some(reply, |body, reply| {
                let skipped = reply.chars().count().saturating_sub(SHOWN_CHARS);
                let shown = reply.chars().skip(skipped).collect::<String>();
                // The end of the text stays in view.
                body.child(
                    column()
                        .id("inline-reply")
                        .test_support()
                        .aria_label(shown.clone())
                        .max_h(rems(9.))
                        .overflow_hidden()
                        .justify_end()
                        .text_size(px(13.))
                        .child(shown),
                )
            })
    }

    fn ended(&self, ending: &Ending, cx: &Context<Self>) -> Div {
        let filter = self.setting.place == Place::Filter;
        let stale = ending.proposal.is_some() && !filter && self.diff(cx).is_none();
        let ready = ending.proposal.is_some() && !stale;
        let explained = ending.proposal.is_none() && self.task.only_explains();
        let problem = ending.turn.answers.first().and_then(reply_problem);
        let failed = problem.is_some();
        let copied = ending
            .proposal
            .as_ref()
            .map_or_else(|| ending.note.clone(), |change| change.text.clone());
        column()
            .gap_2()
            .children(problem)
            .when(stale, |body| {
                body.child(status(
                    "inline-stale",
                    I::TriangleAlert,
                    warning(),
                    tr("原文已改动，建议没有应用。请重新生成。"),
                ))
            })
            .when(ending.reader.is_none() && !ending.note.is_empty(), |body| {
                body.child(
                    div()
                        .id("inline-note")
                        .test_support()
                        .role(Role::Paragraph)
                        .aria_label(ending.note.clone())
                        .max_h(rems(6.))
                        .overflow_y_scroll()
                        .text_size(px(13.))
                        .child(ending.note.clone()),
                )
            })
            .when_some(ending.reader.as_ref(), |body, reader| {
                body.child(full_text("inline-text", tr("助手的说明"), reader))
            })
            .when_some(
                ending.proposal.as_ref().filter(|_| filter),
                |body, change| {
                    body.child(
                        div()
                            .id("inline-condition")
                            .test_support()
                            .aria_label(change.text.clone())
                            .font_family(mono_font())
                            .text_size(px(13.))
                            .child(change.text.clone()),
                    )
                },
            )
            .when(ready && !filter, |body| {
                body.children(name_checks(&ending.turn, 0))
            })
            .child(
                row()
                    .gap_2()
                    .when(ready, |bar| {
                        let label = if filter {
                            tr("填入条件")
                        } else {
                            tr("接受")
                        };
                        bar.child(
                            action_btn("inline-accept", I::Check, label)
                                .on_click(cx.listener(|s, _, _, cx| s.accept(cx))),
                        )
                    })
                    .when(!failed && !stale && !explained, |bar| {
                        bar.child(
                            tool("inline-adjust", I::MessageSquare, tr("继续调整"))
                                .on_click(cx.listener(|s, _, w, cx| s.adjust(w, cx))),
                        )
                    })
                    .when(failed || stale, |bar| {
                        bar.child(
                            tool("inline-retry", I::RefreshCw, tr("重新生成"))
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::Renew))),
                        )
                    })
                    .when(!copied.is_empty(), |bar| {
                        bar.child(
                            tool("inline-copy", I::Copy, tr("复制")).on_click(cx.listener(
                                move |_, _, _, cx| cx.write_to_clipboard(copied.clone().into()),
                            )),
                        )
                    })
                    .child(
                        tool(
                            "inline-discard",
                            I::X,
                            if ready { tr("放弃") } else { tr("关闭") },
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::Close))),
                    )
                    .child(div().flex_1())
                    .when_some(
                        ending
                            .proposal
                            .as_ref()
                            .and_then(|c| c.diff.as_ref())
                            .filter(|_| ready),
                        |bar, diff| bar.child(caption_text("inline-changes", diff.2.clone())),
                    ),
            )
    }
}

/// Small text that a screen reader can read.
fn caption_text(id: &'static str, text: impl Into<SharedString>) -> AnyElement {
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Paragraph)
        .aria_label(text.clone())
        .text_size(px(12.))
        .text_color(muted())
        .child(text)
        .into_any_element()
}

impl Render for Inline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.state {
            State::Asking => self.asking(cx),
            State::Consent(consent) => self.consent(consent, cx),
            State::Preparing => self.busy(None, cx),
            State::Preview(request, text) => self.preview(request, text, cx),
            State::Receiving(turn) => self.busy(turn.answers.first(), cx),
            State::Ended(ending) => self.ended(ending, cx),
        };
        column()
            .id("inline-assistant")
            .test_support()
            .role(Role::Group)
            .aria_label(tr("AI 助手"))
            .track_focus(&self.focus)
            .on_action(cx.listener(|s, _: &StopQuery, w, cx| s.cancel(w, cx)))
            .on_action(cx.listener(|s, _: &ExecuteQuery, w, cx| s.proceed(w, cx)))
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap_2()
            .bg(panel())
            .border_b_1()
            .border_color(line())
            .children(
                self.problem
                    .clone()
                    .map(|text| status("inline-problem", I::TriangleAlert, danger(), text)),
            )
            .child(body)
    }
}

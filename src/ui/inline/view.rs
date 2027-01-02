//! What the assistant beside an editor shows.
use dbtools::assistant::review::Verdict;
use gpui_kit::component::tooltip::Tooltip;

use super::*;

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
            .disabled(!self.models.preferences.enabled)
            .icon(glyph(I::Zap, 15.))
            .accessibility_label(tr("选择操作"))
            .tooltip(tr("选择操作"))
            .dropdown_menu(move |menu, _, _| {
                let menu = actions.iter().cloned().fold(menu, |menu, task| {
                    let owner = owner.clone();
                    let title = Actions::title(task.action()).to_owned();
                    menu.item(PopupMenuItem::new(title).on_click(move |_, w, cx| {
                        owner.update(cx, |s, cx| {
                            s.run_action(task.clone(), w, cx);
                        });
                    }))
                });
                let owner = owner.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new(tr("管理操作…")).on_click(move |_, _, cx| {
                            owner.update(cx, |_, cx| {
                                cx.emit(Ask::OpenSettings(ai_settings::Section::Actions))
                            });
                        }),
                    )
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
                .text_size(rems(0.75))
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
        if let Some(label) = self
            .models
            .inline_guidance(&self.setting.connection)
            .label()
        {
            kinds.push(label.to_owned());
        }
        if self.scopes.len() > 1 {
            let count = self.scopes.len();
            kinds.push(tf!("{count} 个选区", "{count} selections"));
        } else if let Some((first, last)) = self
            .scopes
            .first
            .lines()
            .filter(|_| self.scopes.first.sql().is_some())
        {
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
                    .child(self.prompt_field(cx))
                    .child(
                        icon_btn("inline-context", I::AtSign, tr("添加上下文"))
                            .on_click(cx.listener(|s, _, w, cx| s.add_context(w, cx))),
                    )
                    .child(
                        icon_btn("inline-attach", I::Paperclip, tr("附加文件或图片…"))
                            .on_click(cx.listener(|s, _, _, cx| s.choose_files(cx))),
                    )
                    .when(self.setting.place == Place::Editor, |bar| {
                        bar.child(self.action_menu(cx))
                    })
                    .child(
                        action_btn("inline-send", I::ArrowUp, tr("生成"))
                            .disabled(self.reading_material() || !self.models.preferences.enabled)
                            .on_click(cx.listener(|s, _, w, cx| s.submit(w, cx))),
                    )
                    .child(self.close_button(cx)),
            )
            .children(self.context_area(cx))
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .text_size(rems(0.75))
                    .text_color(muted())
                    .when(self.previous.is_some(), |line| {
                        line.child(
                            tool(
                                "inline-back-to-review",
                                I::ArrowLeft,
                                by_locale("返回上一版", "Back to previous reply"),
                            )
                            .on_click(cx.listener(|s, _, w, cx| s.resume_review(w, cx))),
                        )
                    })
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
                    .children(self.compare_toggle(cx))
                    .child(caption_text(
                        "inline-contents",
                        tf!("将发送：{}", "Sends: {}", self.sent_kinds()),
                    ))
                    .children(self.table_tags(cx))
                    .child(
                        compact_tool("inline-full", I::Eye, tr("查看全文"), self.compact_actions)
                            .disabled(!self.models.preferences.enabled)
                            .text_size(rems(0.75))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.preview_once = true;
                                s.submit(w, cx);
                            })),
                    ),
            )
    }

    fn consent(&self, consent: &Consent, cx: &Context<Self>) -> Div {
        let (connection, service) = (&self.setting.connection.name, &consent.service);
        let title = tf!(
            "允许将“{connection}”的结构发送到 {service}？",
            "Send the structure of “{connection}” to {service}?"
        );
        column()
            .gap_2()
            .child(status("inline-consent", I::ShieldCheck, ink(), title))
            .child(caption_text(
                "inline-consent-contents",
                tf!("将发送：{}", "Sends: {}", self.sent_kinds()),
            ))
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

    fn compare_toggle(&self, cx: &Context<Self>) -> Option<Button> {
        if self.setting.place != Place::Editor || !self.history.is_empty() {
            return None;
        }
        let primary = self.profile()?;
        let names = self
            .models
            .inline_alternatives()
            .filter(|p| p.id != primary.id)
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>();
        if names.is_empty() {
            return None;
        }
        let count = names.len();
        let hint = names.join(tr("、"));
        let label = tf!("比较 +{count}", "Compare +{count}");
        Some(
            switched(
                Button::new("inline-compare")
                    .small()
                    .ghost()
                    .label(label)
                    .tooltip(hint),
                self.compare,
            )
            .on_click(cx.listener(|s, _, w, cx| {
                s.compare = !s.compare;
                s.refocus(w, cx);
                cx.notify();
            })),
        )
    }

    fn preview(&self, request: &Batch, text: &Entity<EditorState>, cx: &Context<Self>) -> Div {
        let receiver = request.recipients();
        column()
            .gap_2()
            .child(status("inline-receiver", I::Eye, subtext(), receiver))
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
                        I::LoaderCircle,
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
                        .text_size(rems(0.8125))
                        .child(shown),
                )
            })
    }

    fn generation(&self, group: &Generation, cx: &Context<Self>) -> Div {
        let Some(current) = group.current() else {
            return column();
        };
        let body = match &current.outcome {
            Outcome::Ready(ending) => self.ended(ending, cx),
            Outcome::Receiving { turns, pending } => {
                let answer = turns
                    .iter()
                    .find(|turn| turn.answer.is_running())
                    .or_else(|| turns.last());
                self.busy(answer.map(|turn| &turn.answer), cx)
                    .when(turns.len() > 1, |body| {
                        let total = turns.len();
                        let done = total.saturating_sub(*pending);
                        body.child(caption_text(
                            "inline-completed",
                            tf!(
                                "已完成 {done}/{total} 个选区",
                                "{done}/{total} selections complete"
                            ),
                        ))
                    })
            }
        };
        if group.candidates.len() == 1 {
            return body;
        }
        let choices = group.candidates.iter().map(|candidate| {
            let profile = &candidate.profile;
            let id = profile.id.clone();
            let label = profile.name.clone();
            let active = current.profile.id == id;
            let hint = format!("{} · {}", profile.model, profile.host());
            let icon = match &candidate.outcome {
                Outcome::Receiving { .. } => I::LoaderCircle,
                Outcome::Ready(ending)
                    if ending.turns.iter().any(|t| t.answer.problem().is_some()) =>
                {
                    I::TriangleAlert
                }
                Outcome::Ready(_) => I::CircleCheck,
            };
            switched(
                tool(
                    SharedString::from(format!("inline-candidate-{id}")),
                    icon,
                    label,
                )
                .tooltip(hint),
                active,
            )
            .on_click(cx.listener(move |s, _, w, cx| s.select_candidate(&id, w, cx)))
        });
        column()
            .gap_1()
            .child(
                row()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        icon_btn("inline-previous-model", I::ChevronLeft, tr("上一个模型"))
                            .on_click(cx.listener(|s, _, w, cx| s.cycle(false, w, cx))),
                    )
                    .children(choices)
                    .child(
                        icon_btn("inline-next-model", I::ChevronRight, tr("下一个模型"))
                            .on_click(cx.listener(|s, _, w, cx| s.cycle(true, w, cx))),
                    )
                    .when(group.busy() && group.ending().is_some(), |bar| {
                        bar.child(
                            tool("inline-stop", I::Square, tr("停止生成"))
                                .on_click(cx.listener(|s, _, w, cx| s.cancel(w, cx))),
                        )
                    }),
            )
            .child(body)
    }

    fn ended(&self, ending: &Ending, cx: &Context<Self>) -> Div {
        let filter = self.setting.place == Place::Filter;
        let stale = ending.proposal.is_some() && !filter && self.diff(cx).is_none();
        let ready = ending.proposal.is_some() && !stale;
        let local = ending.turns.is_empty();
        let busy = matches!(&self.state, State::Generating(group) if group.busy());
        let unchanged = ready
            && ending
                .proposal
                .as_ref()
                .and_then(|p| p.diff.as_ref())
                .is_some_and(|review| review.patch.is_empty());
        let partial = ending
            .proposal
            .as_ref()
            .and_then(|p| p.diff.as_ref())
            .is_some_and(|review| review.patch.edits().count() < review.patch.len());
        let problem = ending
            .turns
            .iter()
            .find_map(|turn| answer_problem(&turn.answer));
        let failed = problem.is_some();
        let copied = ending
            .proposal
            .as_ref()
            .map_or_else(|| ending.note.clone(), |change| change.text.clone());
        column()
            .gap_2()
            .children(problem)
            .when(unchanged, |body| {
                body.child(status(
                    "inline-unchanged",
                    I::Info,
                    muted(),
                    by_locale(
                        "建议与原文相同，SQL 没有改动。",
                        "The suggestion matches the original SQL. No changes to apply.",
                    ),
                ))
            })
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
                        .text_size(rems(0.8125))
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
                            .text_size(rems(0.8125))
                            .child(change.text.clone()),
                    )
                },
            )
            .children(
                ending
                    .proposal
                    .as_ref()
                    .filter(|_| ready)
                    .and_then(|c| c.diff.as_ref())
                    .and_then(name_checks),
            )
            .children(
                ending
                    .proposal
                    .as_ref()
                    .and_then(|c| c.diff.as_ref())
                    .filter(|_| ready)
                    .and_then(|review| review.bar(cx)),
            )
            .child(
                row()
                    .flex_wrap()
                    .gap_1()
                    .when(ready, |bar| {
                        let label = if unchanged {
                            tr("返回编辑器")
                        } else if filter {
                            tr("填入条件")
                        } else {
                            tr("接受")
                        };
                        bar.child(
                            action_btn("inline-accept", I::Check, label)
                                .disabled(self.acceptable(cx).is_none())
                                .on_click(cx.listener(|s, _, _, cx| s.accept(cx))),
                        )
                    })
                    .when(!stale && !local, |bar| {
                        bar.child(
                            compact_tool(
                                "inline-edit-prompt",
                                I::Pencil,
                                by_locale("修改要求", "Edit prompt"),
                                self.compact_actions,
                            )
                            .disabled(busy)
                            .on_click(
                                cx.listener(|s, _, w, cx| s.revise(Revision::EditPrompt, w, cx)),
                            ),
                        )
                    })
                    .when(!failed && !stale && !local, |bar| {
                        bar.child(
                            compact_tool(
                                "inline-adjust",
                                I::MessageSquare,
                                tr("继续调整"),
                                self.compact_actions,
                            )
                            .disabled(busy)
                            .on_click(
                                cx.listener(|s, _, w, cx| s.revise(Revision::FollowUp, w, cx)),
                            ),
                        )
                    })
                    .when(!local, |bar| {
                        bar.child(
                            compact_tool(
                                "inline-retry",
                                I::RefreshCw,
                                tr("重新生成"),
                                self.compact_actions,
                            )
                            .disabled(busy)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::Renew))),
                        )
                    })
                    .when(!filter && !local && !failed && !copied.is_empty(), |bar| {
                        bar.child(
                            icon_btn(
                                "inline-quote-reply",
                                I::Bot,
                                by_locale(
                                    "引用回复到新 Agent 对话",
                                    "Quote reply in a new Agent draft",
                                ),
                            )
                            .on_click(cx.listener(|s, _, _, cx| s.quote_reply(cx))),
                        )
                    })
                    .when(!copied.is_empty(), |bar| {
                        bar.child(
                            compact_tool(
                                "inline-copy",
                                I::Copy,
                                if partial {
                                    tr("复制完整建议")
                                } else {
                                    tr("复制")
                                },
                                self.compact_actions && !local,
                            )
                            .on_click(cx.listener(
                                move |_, _, _, cx| cx.write_to_clipboard(copied.clone().into()),
                            )),
                        )
                    })
                    .when(!unchanged, |bar| {
                        bar.child(
                            tool(
                                "inline-discard",
                                I::X,
                                if ready { tr("放弃") } else { tr("关闭") },
                            )
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::Close))),
                        )
                    })
                    .child(div().flex_1())
                    .when_some(
                        ending
                            .proposal
                            .as_ref()
                            .and_then(|c| c.diff.as_ref())
                            .filter(|_| ready && !unchanged),
                        |bar, diff| bar.child(caption_text("inline-changes", diff.summary.clone())),
                    ),
            )
    }
}

impl Render for Inline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.state {
            State::Asking => {
                self.with_preview_keys(self.with_dropped_files(self.asking(cx), cx), cx)
            }
            State::Consent(consent) => self.consent(consent, cx),
            State::Preparing => self.busy(None, cx),
            State::Preview(request, text) => self.preview(request, text, cx),
            State::Generating(group) => self.generation(group, cx),
            State::FromAgent(ending) => self.ended(ending, cx),
        };
        let frame = if self.is_reviewing(cx) {
            review_keys(column(), &cx.entity())
        } else {
            generation::with_keys(column(), &cx.entity(), false)
        };
        let owner = cx.weak_entity();
        let compact = self.compact_actions;
        frame
            .on_children_prepainted(move |bounds, w, cx| {
                if let Some(body) = bounds.last() {
                    let narrow = body.size.width < w.rem_size() * 45.;
                    if narrow != compact {
                        let owner = owner.clone();
                        w.defer(cx, move |_, cx| {
                            let _ = owner.update(cx, |s, cx| {
                                s.compact_actions = narrow;
                                cx.notify();
                            });
                        });
                    }
                }
            })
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
            // Between the lines of an editor, the band around the panel has the borders.
            .when(self.setting.place == Place::Filter, |body| {
                body.border_b_1().border_color(line())
            })
            .when(!self.models.preferences.enabled, |body| {
                body.child(caption_text(
                    "inline-disabled",
                    tr("AI 功能已关闭，可在 Agent 设置中重新启用。"),
                ))
            })
            .children(
                self.problem
                    .clone()
                    .map(|text| status("inline-problem", I::TriangleAlert, danger(), text)),
            )
            .child(body)
    }
}

/// Says why a reply is missing or incomplete.
fn answer_problem(answer: &Answer) -> Option<AnyElement> {
    let text = answer.problem()?;
    let color = match answer.state {
        AnswerState::Failed(_) => danger(),
        _ => warning(),
    };
    Some(
        row()
            .id("ai-problem")
            .test_support()
            .role(Role::Status)
            .aria_label(text.clone())
            .px_4()
            .py_1()
            .gap_2()
            .flex_shrink_0()
            .text_size(rems(0.75))
            .text_color(color)
            .child(glyph(I::TriangleAlert, 14.))
            .child(div().flex_1().min_w_0().child(text))
            .into_any_element(),
    )
}

/// Says whether the names in the SQL of a reply exist, with one line for each piece of SQL.
/// The wrong names come first, and a long list scrolls so that the reply keeps its room.
fn name_checks(review: &Review) -> Option<impl IntoElement> {
    let reviews = review.names.get()?;
    let many = reviews.len() > 1;
    let mut results = reviews
        .iter()
        .enumerate()
        .filter_map(|(index, (start, review))| {
            review.summary().map(|result| (*start, index, result))
        })
        .collect::<Vec<_>>();
    if results.is_empty() {
        return None;
    }
    results.sort_by_key(|(_, _, (verdict, _))| *verdict);
    let rows = results
        .into_iter()
        .map(|(start, index, (verdict, text))| {
            let text = if many {
                format!("SQL {} · {text}", index + 1)
            } else {
                text
            };
            let (icon, color) = match verdict {
                Verdict::Passed => (I::CircleCheck, muted()),
                Verdict::Unverified => (I::Info, muted()),
                Verdict::Missing => (I::TriangleAlert, warning()),
            };
            row()
                .id(("ai-names", start))
                .test_support()
                .role(Role::Status)
                .aria_label(text.clone())
                .tooltip(|w, cx| Tooltip::new(tr("只核对表名和列名，不表示 SQL 正确")).build(w, cx))
                .px_4()
                .py_1()
                .gap_2()
                .flex_shrink_0()
                .text_size(rems(0.75))
                .text_color(color)
                .child(glyph(icon, 14.))
                .child(div().flex_1().min_w_0().child(text))
        })
        .collect::<Vec<_>>();
    Some(
        div()
            .id("ai-name-checks")
            .flex()
            .flex_col()
            .flex_shrink_0()
            .max_h(rems(5.25))
            .overflow_y_scroll()
            .children(rows),
    )
}

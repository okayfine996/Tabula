use super::*;
use crate::i18n::{tf, tr};

impl Studio {
    /// The expression field with its apply and cancel buttons.
    fn debug_editor(&self, label: &'static str, cx: &Context<Self>) -> Option<Div> {
        let input = self.debugger.expression.as_ref()?;
        Some(
            row()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(input).small().aria_label(label)),
                )
                .child(
                    icon_btn("dbg-edit-apply", I::Check, tr("应用"))
                        .on_click(cx.listener(|s, _, _, cx| s.debug_apply(cx))),
                )
                .child(
                    icon_btn("dbg-edit-cancel", I::X, tr("取消")).on_click(cx.listener(
                        |s, _, w, cx| {
                            s.dismiss_debug_step(w, cx);
                        },
                    )),
                ),
        )
    }

    fn debug_watches(&self, cx: &Context<Self>) -> Div {
        let d = &self.debugger;
        let locked = d.live() && !d.ready();
        let mut list = column().gap_1().child(
            row()
                .child(heading(I::Eye, tr("监视")))
                .child(div().flex_1())
                .child(
                    icon_btn("dbg-add-watch", I::Plus, tr("添加监视表达式"))
                        .disabled(locked)
                        .on_click(cx.listener(|s, _, w, cx| s.debug_edit(Edit::Watch, w, cx))),
                ),
        );
        for (index, text) in d.watches.iter().enumerate() {
            let shown = d.stop.as_ref().and_then(|s| s.watches.get(index));
            let (value, color) = match shown.map(|w| &w.value) {
                None => (String::new(), muted()),
                Some(Ok(Some(value))) if value.is_empty() => ("''".to_owned(), accent()),
                Some(Ok(Some(value))) => (value.clone(), accent()),
                Some(Ok(None)) => ("NULL".to_owned(), muted()),
                Some(Err(error)) => (error.clone(), warning()),
            };
            let expression = text.clone();
            list = list.child(
                column()
                    .child(
                        row()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(mono_font())
                                    .child(text.clone()),
                            )
                            .child(
                                icon_btn(
                                    SharedString::from(format!("dbg-unwatch-{text}")),
                                    I::X,
                                    tr("移除监视"),
                                )
                                .disabled(locked)
                                .on_click(cx.listener(
                                    move |s, _, _, cx| {
                                        s.debug_command(Command::Watch(expression.clone()), cx)
                                    },
                                )),
                            ),
                    )
                    .when(!value.is_empty(), |r| {
                        r.child(
                            div()
                                .font_family(mono_font())
                                .text_color(color)
                                .child(value),
                        )
                    }),
            );
        }
        list.when(d.edit == Some(Edit::Watch), |r| {
            r.children(self.debug_editor(tr("监视表达式"), cx))
        })
    }

    fn debug_conditions(&self, cx: &Context<Self>) -> Option<Div> {
        let d = &self.debugger;
        let (breaks, conditions) = match &d.stop {
            Some(stop) => (stop.breakpoints.iter().copied().collect(), &stop.conditions),
            None => (d.breaks.clone(), &d.conditions),
        };
        if breaks.is_empty() {
            return None;
        }
        let mut list = column()
            .gap_1()
            .child(heading(I::CircleDot, tr("断点条件")));
        for line in breaks {
            let editing = d.edit == Some(Edit::Condition(line));
            let condition = conditions.get(&line).cloned();
            list = list.child(
                row()
                    .child(
                        caption(tf!("第 {line} 行", "Line {line}"))
                            .w(px(62.))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(condition.is_some(), |r| r.font_family(mono_font()))
                            .when(condition.is_none(), |r| r.text_color(muted()))
                            .child(condition.unwrap_or_else(|| tr("总是暂停").into())),
                    )
                    .child(
                        icon_btn(
                            ("dbg-condition", line as usize),
                            I::Pencil,
                            tr("修改断点条件"),
                        )
                        .disabled(editing || d.live() && !d.ready())
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.debug_edit(Edit::Condition(line), w, cx)
                        })),
                    ),
            );
            if editing {
                list = list
                    .children(self.debug_editor(tr("断点条件"), cx))
                    .child(caption(tr("结果为 true 时暂停。留空则总是暂停。")));
            }
        }
        Some(list)
    }

    fn debug_toolbar(&self, compact: bool, cx: &Context<Self>) -> Div {
        let d = &self.debugger;
        let busy = self.busy.is_some();
        let disabled = !d.ready();
        let half = self.half_width();
        let narrow = self.narrow_pane();
        let bar = toolbar();
        if d.live() {
            let status = if d.stopping {
                tr("正在中止").to_string()
            } else if d.waiting {
                tr("正在执行…").into()
            } else {
                tf!(
                    "暂停 · 第 {} 行",
                    "Paused · line {}",
                    d.stop.as_ref().map_or(0, |p| p.line)
                )
            };
            return bar
                .child(dot(if disabled { muted() } else { warning() }))
                .child(div().flex_1().truncate().font_medium().child(status))
                .child(
                    compact_tool("dbg-over", I::StepForward, tr("单步跳过"), half)
                        .disabled(disabled)
                        .on_click(cx.listener(|s, _, _, cx| s.debug_send(Command::StepOver, cx))),
                )
                .child(
                    compact_tool("dbg-into", I::CornerRightDown, tr("单步进入"), half)
                        .disabled(disabled)
                        .on_click(cx.listener(|s, _, _, cx| s.debug_send(Command::StepInto, cx))),
                )
                .child(
                    compact_tool("dbg-out", I::ArrowUp, tr("跳出"), half)
                        .disabled(disabled)
                        .on_click(cx.listener(|s, _, _, cx| s.debug_send(Command::StepOut, cx))),
                )
                .child(separator())
                .child(
                    action_btn("dbg-continue", I::Play, tr("继续"))
                        .disabled(disabled)
                        .on_click(cx.listener(|s, _, _, cx| s.debug_send(Command::Continue, cx))),
                )
                .child(
                    compact_tool("dbg-stop", I::Square, tr("停止"), half)
                        .disabled(d.stopping)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.debugger.stopping = true;
                            s.stop_debugger();
                            cx.notify()
                        })),
                );
        }
        let selected = d
            .plan
            .as_ref()
            .map(|p| p.routine.signature.clone())
            .unwrap_or_else(|| tr("选择函数或过程").into());
        let options = d
            .catalog
            .as_ref()
            .map(|c| c.routines.iter().map(|r| r.signature.clone()).collect())
            .unwrap_or_default();
        self.page_toolbar()
            .child(choice(
                "debug-routine",
                match (half, compact) {
                    // The signature takes the first line and the command goes below it.
                    _ if narrow => 340.,
                    (true, _) => 270.,
                    (_, true) => 302.,
                    _ => 421.,
                },
                selected,
                options,
                cx,
                |s, i, _, cx| s.debug_pick(i, cx),
            ))
            .child(
                icon_btn("dbg-reload", I::RefreshCw, tr("刷新函数列表和源码"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| s.init_debugger(cx))),
            )
            .when(!narrow, |bar| bar.child(div().flex_1()))
            .when_some(
                d.catalog
                    .as_ref()
                    .filter(|c| c.available && (narrow || !half)),
                |r, c| r.child(caption(c.status.clone()).truncate()),
            )
            .when(narrow, |bar| bar.child(div().flex_1()))
            .child(
                action_btn("dbg-start", I::Bug, tr("开始调试"))
                    .disabled(busy || d.plan.is_none() || d.reason(&self.active.config).is_some())
                    .on_click(cx.listener(|s, _, _, cx| s.debug_review(cx))),
            )
    }

    fn debug_inputs(&self, cx: &Context<Self>) -> Div {
        let d = &self.debugger;
        let mut args = column().p_3().gap_3();
        if let Some(result) = &d.result {
            let text = result.clone();
            args = args
                .child(
                    column()
                        .gap_2()
                        .child(
                            row()
                                .child(heading(I::CircleCheck, tr("返回结果")))
                                .child(div().flex_1())
                                .child(
                                    icon_btn("dbg-copy-result", I::Copy, tr("复制返回结果"))
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(text.clone().into())
                                        }),
                                ),
                        )
                        .child(div().text_size(px(13.)).font_family(mono_font()).child(
                            if result.is_empty() {
                                tr("（空）").to_owned()
                            } else {
                                result.clone()
                            },
                        ))
                        .child(caption(tr("执行完成 · 事务已回滚")).text_color(accent())),
                )
                .child(rule());
        }
        args = args.child(heading(I::Braces, tr("调用参数")));
        if d.args.is_empty() {
            args = args.child(caption(tr("此对象没有输入参数")));
        }
        for (index, arg) in d.args.iter().enumerate() {
            args = args.child(
                column()
                    .gap_1()
                    .child(
                        row()
                            .gap_2()
                            .child(div().font_medium().truncate().child(arg.name.clone()))
                            .child(caption(arg.ty.clone()).flex_1().truncate())
                            .child(switch(("dbg-null", index), "NULL", arg.null).on_click(
                                cx.listener(move |s, _, _, cx| {
                                    if let Some(arg) = s.debugger.args.get_mut(index) {
                                        arg.null = !arg.null;
                                    }
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(text_field(&arg.value).disabled(arg.null).aria_label(tf!(
                        "参数 {}",
                        "Parameter {}",
                        arg.name
                    ))),
            );
        }
        let reason = d.reason(&self.active.config);
        if let Some(reason) = reason {
            args = args
                .child(rule())
                .child(caption(reason).text_color(warning()))
                .children(self.debug_compile(cx));
        } else {
            args = args
                .child(rule())
                .child(
                    leading_switch("dbg-rw", tr("允许事务内写入"), d.allow_changes).on_click(
                        cx.listener(|s, _, _, cx| {
                            s.debugger.allow_changes = !s.debugger.allow_changes;
                            cx.notify()
                        }),
                    ),
                )
                .child(
                    caption(if d.allow_changes {
                        tr("结束后回滚。序列取号、外部调用等可能无法撤销。")
                    } else {
                        tr("默认使用只读事务，首次暂停在函数入口。")
                    })
                    .when(d.allow_changes, |x| x.text_color(warning())),
                );
        }
        args = args.child(rule()).child(self.debug_watches(cx)).children(
            self.debug_conditions(cx)
                .map(|list| column().gap_3().child(rule()).child(list)),
        );
        scroll_body(args)
    }

    /// The statement that adds debug information, to review and run in the query editor.
    fn debug_compile(&self, cx: &Context<Self>) -> Option<Div> {
        if self.active.config.read_only {
            return None;
        }
        let sql = self.debugger.plan.as_ref()?.compile.clone()?;
        Some(
            column()
                .gap_2()
                .child(
                    div()
                        .rounded_md()
                        .bg(panel())
                        .p_2()
                        .font_family(mono_font())
                        .text_size(px(12.))
                        .child(sql.clone()),
                )
                .child(caption(tr("在查询编辑器中执行后，回到此页刷新。")))
                .child(
                    tool("dbg-compile", I::SquareTerminal, tr("在查询中打开"))
                        .disabled(self.busy.is_some())
                        .on_click(
                            cx.listener(move |s, _, w, cx| s.to_editor(sql.clone(), false, w, cx)),
                        ),
                ),
        )
    }

    fn debug_stack(&self, p: &debug::Stop, cx: &Context<Self>) -> Div {
        let mut stack = column()
            .py_2()
            .gap_1()
            .child(heading(I::Layers, tr("调用栈")).px_3().py_1());
        for frame in &p.stack {
            let level = frame.depth;
            let current = level == p.selected;
            stack = stack.child(
                column()
                    .px_2()
                    .child(
                        choice_chip(("debug-frame", level as usize), current)
                            .w_full()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted())
                                    .child(format!("#{level}")),
                            )
                            .child(div().flex_1().truncate().child(frame.name.clone()))
                            .child(caption(format!("L{}", frame.line)))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.debug_send(Command::Frame(level), cx)
                            })),
                    )
                    .when(current && !frame.args.is_empty(), |r| {
                        r.child(caption(frame.args.clone()).mt_1().ml_2().truncate())
                    }),
            );
        }
        stack
    }

    fn debug_variables(&self, p: &debug::Stop, half: bool, cx: &Context<Self>) -> Div {
        let mut list = column().child(
            heading(
                I::Braces,
                tf!("变量 · {}", "Variables · {}", p.variables.len()),
            )
            .px_3()
            .py_2(),
        );
        for (index, v) in p.variables.iter().enumerate() {
            let open = self.debugger.expanded == Some(index);
            let value = v.value.clone().unwrap_or_else(|| "NULL".into());
            let null = v.value.is_none() || value == "NULL";
            let target = Edit::Assign {
                name: v.name.clone(),
                line: v.line,
            };
            let editing = self.debugger.edit.as_ref() == Some(&target);
            let meta = if v.line > 0 {
                tf!("声明于第 {} 行", "Declared at line {}", v.line)
            } else {
                tr("输入参数").to_owned()
            };
            let shown = if value.is_empty() {
                "''".to_owned()
            } else {
                value.clone()
            };
            let color = if null { muted() } else { accent() };
            // A collapsed value fits beside its name when the pane is wide and low.
            let inline = half && !open;
            list = list.child(
                column()
                    .px_3()
                    .gap_1()
                    .py_1()
                    .child(
                        // Room for the focus ring, with the text still in line with the rest.
                        div().mx(px(-4.)).child(
                            Button::new(("dbg-var", index))
                                .ghost()
                                .small()
                                .w_full()
                                .px_1()
                                .accessibility_label(format!("{} · {shown}", v.name))
                                .toggled(open)
                                .child(
                                    row()
                                        .w_full()
                                        .gap_1()
                                        .child(
                                            glyph(
                                                if open {
                                                    I::ChevronDown
                                                } else {
                                                    I::ChevronRight
                                                },
                                                12.,
                                            )
                                            .text_color(muted()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(ink())
                                                .font_family(mono_font())
                                                .child(v.name.clone()),
                                        )
                                        .when(inline, |r| {
                                            r.child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(mono_font())
                                                    .text_color(color)
                                                    .child(shown.clone()),
                                            )
                                        })
                                        .child(
                                            caption(v.data_type.clone())
                                                .truncate()
                                                .when(inline, |c| {
                                                    c.w(px(110.)).flex_shrink_0().text_right()
                                                }),
                                        ),
                                )
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.debugger.expanded = (!open).then_some(index);
                                    cx.notify()
                                })),
                        ),
                    )
                    .when(!inline, |r| {
                        r.child(
                            div()
                                .ml_4()
                                .font_family(mono_font())
                                .text_color(color)
                                .when(!open, |d| d.truncate())
                                .child(shown),
                        )
                    })
                    .when(open, |r| {
                        r.child(
                            row()
                                .pl_4()
                                .child(caption(if v.constant {
                                    tf!("{meta} · 常量", "{meta} · constant")
                                } else {
                                    meta
                                }))
                                .child(div().flex_1())
                                .when(!v.constant, |r| {
                                    let edit = target.clone();
                                    r.child(
                                        icon_btn(
                                            ("dbg-assign", index),
                                            I::Pencil,
                                            tr("修改变量值"),
                                        )
                                        .disabled(!self.debugger.ready())
                                        .on_click(
                                            cx.listener(move |s, _, w, cx| {
                                                s.debug_edit(edit.clone(), w, cx)
                                            }),
                                        ),
                                    )
                                })
                                .child(
                                    icon_btn(("dbg-copy", index), I::Copy, tr("复制变量值"))
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(value.clone().into())
                                        }),
                                ),
                        )
                        .when(editing, |r| {
                            r.children(self.debug_editor(tr("新的变量值"), cx))
                                .child(caption(tr("可输入 SQL 表达式，文本用单引号。")))
                        })
                    }),
            );
        }
        list
    }

    /// What is known while the routine is paused. The low pane beside a query starts with the
    /// variables, which change at every step.
    fn debug_state(&self, p: &debug::Stop, cx: &Context<Self>) -> Div {
        let half = self.half_width();
        let stack = self.debug_stack(p, cx);
        let watches = self.debug_watches(cx).px_3().py_1();
        let variables = self.debug_variables(p, half, cx);
        let conditions = self.debug_conditions(cx).map(|list| list.px_3().py_1());
        let parts: Vec<Div> = if half {
            [variables, watches, stack]
                .into_iter()
                .chain(conditions)
                .collect()
        } else {
            [stack, watches]
                .into_iter()
                .chain(conditions)
                .chain([variables])
                .collect()
        };
        scroll_body(
            column().children(
                parts
                    .into_iter()
                    .enumerate()
                    .map(|(i, part)| column().when(i > 0, |c| c.child(rule().mt_2())).child(part)),
            ),
        )
    }

    fn debug_confirm(&self, call: &debug::Invocation, cx: &Context<Self>) -> Div {
        let title = if call.allow_changes {
            tr("读写事务 · 结束后回滚")
        } else {
            tr("只读事务 · 结束后回滚")
        };
        let mut summary = column()
            .gap_3()
            .p_4()
            .child(heading(I::Bug, tr("确认调用")))
            .child(
                row().gap_2().child(caption(tr("对象"))).child(
                    cell(
                        0.,
                        format!(
                            "{}.{}",
                            call.plan.routine.schema, call.plan.routine.signature
                        ),
                    )
                    .font_medium(),
                ),
            )
            .child(
                div()
                    .rounded_md()
                    .bg(panel())
                    .p_3()
                    .font_family(mono_font())
                    .text_size(px(12.))
                    .child(call.plan.statement()),
            );
        for (i, (arg, value)) in call.plan.inputs().zip(&call.values).enumerate() {
            let text = match value {
                Some(s) if s.is_empty() => "''".into(),
                Some(s) => s.clone(),
                None => "NULL".into(),
            };
            summary = summary.child(
                row()
                    .gap_2()
                    .child(cell(32., format!("${}", i + 1)).text_color(muted()))
                    .child(
                        stacked(arg.name.clone(), arg.data_type.clone())
                            .flex_none()
                            .w(px(151.)),
                    )
                    .child(div().flex_1().font_family(mono_font()).child(text)),
            );
        }
        summary = summary
            .child(rule())
            .child(
                row()
                    .gap_2()
                    .child(glyph(I::Shield, 15.).text_color(accent()))
                    .child(title),
            )
            .child(
                caption(tr("此操作会实际执行函数或过程。\
                            外部请求等副作用可能无法撤销，请仅在可信开发库中调试。"))
                .text_color(warning()),
            )
            .when(call.plan.language == debug::Language::PlSql, |r| {
                r.child(
                    caption(tr(
                        "过程中的 COMMIT、DDL 和自治事务会真正提交，只读事务也拦不住。"
                    ))
                    .text_color(danger()),
                )
            })
            .when(call.allow_changes, |r| {
                r.child(caption(tr("已开启写入，事务回滚不会复原序列值。")).text_color(danger()))
            })
            .when(production(&self.active.config.environment), |r| {
                r.child(
                    div()
                        .text_color(danger())
                        .child(tr("当前连接标记为生产环境。")),
                )
            });
        column()
            .flex_1()
            .overflow_hidden()
            .child(scroll_body(summary))
            .child(
                footer()
                    .child(
                        tool("dbg-edit", I::ArrowLeft, tr("返回设置")).on_click(cx.listener(
                            |s, _, w, cx| {
                                s.dismiss_debug_step(w, cx);
                            },
                        )),
                    )
                    .child(div().flex_1())
                    .child(
                        action_btn("dbg-execute", I::Play, tr("确认调试"))
                            .on_click(cx.listener(|s, _, _, cx| s.debug_run(cx))),
                    ),
            )
    }

    pub(in crate::ui::studio) fn debugger_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        self.debugger.build_inputs(w, cx);
        let d = &self.debugger;
        if let Some(call) = &d.confirmation {
            return self.debug_confirm(call, cx);
        }
        let body = column()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(self.debug_toolbar(compact, cx));
        let Some(plan) = &d.plan else {
            let status = d
                .catalog
                .as_ref()
                .filter(|c| !c.available)
                .map(|c| c.status.as_str())
                .unwrap_or(tr("可在对象设计器中创建函数或存储过程。"));
            return body.child(blank(
                I::Bug,
                if self.busy.is_some() {
                    tr("正在读取对象")
                } else {
                    tr("当前 Schema 没有可调试的对象")
                },
                status,
            ));
        };
        let (title, current, breaks, source) = if let Some(p) = &d.stop {
            (
                p.stack
                    .iter()
                    .find(|x| x.depth == p.selected)
                    .map(|f| f.name.clone())
                    .unwrap_or_default(),
                p.line,
                p.breakpoints.iter().copied().collect::<BTreeSet<_>>(),
                p.source.clone(),
            )
        } else {
            (
                format!("{}.{}", plan.routine.schema, plan.routine.name),
                0,
                d.breaks.clone(),
                plan.source.clone(),
            )
        };
        let count = breaks.len();
        // Beside a query there is no room for two columns, so the values go below the source.
        let stacked = self.half_width();
        let code = column()
            .flex_1()
            .min_w_0()
            .map(|c| {
                if stacked {
                    c.w_full().min_h_0()
                } else {
                    c.h_full()
                }
            })
            .overflow_hidden()
            .child(
                table_header()
                    .h(px(39.))
                    .child(glyph(I::FileCode, 14.))
                    .child(cell(0., title).text_color(ink()).font_medium())
                    .when(!d.live(), |r| {
                        r.child(caption(plan.returns.clone()).max_w(px(115.)).truncate())
                    })
                    .child(
                        icon_btn("dbg-copy-source", I::Copy, tr("复制当前源码"))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(source.clone().into())),
                    ),
            )
            .child(d.view.display(breaks, current, d.live() && !d.ready(), cx));
        let inspector = column()
            .map(|c| {
                if stacked {
                    c.w_full().h(relative(0.48)).border_t_1()
                } else {
                    c.h_full()
                        .w(px(if compact { 241. } else { 300. }))
                        .border_l_1()
                }
            })
            .flex_shrink_0()
            .overflow_hidden()
            .border_color(line())
            .child(if let Some(p) = &d.stop {
                self.debug_state(p, cx)
            } else if d.live() {
                blank(I::Loader, tr("正在启动"), tr("等待函数入口断点"))
            } else {
                self.debug_inputs(cx)
            });
        body.child(
            if stacked { column() } else { row() }
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(code)
                .child(inspector),
        )
        .child(
            footer()
                .h(px(40.))
                .child(dot(danger()).size(px(8.)))
                .child(caption(tf!("{count} 个断点", "Breakpoints: {count}")))
                .when(!d.live() && count > 0, |r| {
                    r.child(tool("clear-breaks", I::X, tr("清空")).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.debugger.breaks.clear();
                            s.debugger.conditions.clear();
                            cx.notify()
                        },
                    )))
                })
                .child(div().flex_1())
                .child(
                    caption(if d.live() {
                        tr("点击行号设置断点 · 停止后回滚")
                    } else {
                        tr("点击可执行语句所在行，设置或取消断点")
                    })
                    .truncate(),
                ),
        )
    }
}

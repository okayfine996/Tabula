use super::*;

impl Studio {
    fn debug_toolbar(&self, compact: bool, cx: &Context<Self>) -> Div {
        let d = &self.debugger;
        let busy = self.busy.is_some();
        let disabled = !d.ready();
        let bar = toolbar();
        if d.live() {
            let status = if d.stopping {
                "正在中止".to_string()
            } else if d.waiting {
                "正在执行…".into()
            } else {
                format!("暂停 · 第 {} 行", d.stop.as_ref().map_or(0, |p| p.line))
            };
            return bar
                .child(dot(if disabled { muted() } else { warning() }))
                .child(div().flex_1().truncate().font_medium().child(status))
                .child(
                    tool("dbg-over", I::StepForward, "单步跳过")
                        .disabled(disabled)
                        .on_click(cx.listener(|s, _, _, cx| s.debug_send(Command::StepOver, cx))),
                )
                .child(
                    tool("dbg-into", I::CornerRightDown, "单步进入")
                        .disabled(disabled)
                        .on_click(cx.listener(|s, _, _, cx| s.debug_send(Command::StepInto, cx))),
                )
                .child(separator())
                .child(
                    action_btn("dbg-continue", I::Play, "继续")
                        .disabled(disabled)
                        .on_click(cx.listener(|s, _, _, cx| s.debug_send(Command::Continue, cx))),
                )
                .child(
                    tool("dbg-stop", I::Square, "停止")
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
            .unwrap_or_else(|| "选择函数或过程".into());
        let options = d
            .catalog
            .as_ref()
            .map(|c| c.routines.iter().map(|r| r.signature.clone()).collect())
            .unwrap_or_default();
        bar.child(choice(
            "debug-routine",
            if compact { 302. } else { 421. },
            selected,
            options,
            cx,
            |s, i, _, cx| s.debug_pick(i, cx),
        ))
        .child(
            icon_btn("dbg-reload", I::RefreshCw, "刷新函数列表和源码")
                .disabled(busy)
                .on_click(cx.listener(|s, _, _, cx| s.init_debugger(cx))),
        )
        .child(div().flex_1())
        .when_some(d.catalog.as_ref().filter(|c| c.available), |r, c| {
            r.child(caption(c.status.clone()).truncate())
        })
        .child(
            action_btn("dbg-start", I::Bug, "开始调试")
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
                                .child(heading(I::CircleCheck, "返回结果"))
                                .child(div().flex_1())
                                .child(
                                    icon_btn("dbg-copy-result", I::Copy, "复制返回结果").on_click(
                                        move |_, _, cx| cx.write_to_clipboard(text.clone().into()),
                                    ),
                                ),
                        )
                        .child(div().text_size(px(13.)).font_family(mono_font()).child(
                            if result.is_empty() {
                                "（空）".to_owned()
                            } else {
                                result.clone()
                            },
                        ))
                        .child(caption("执行完成 · 事务已回滚").text_color(accent())),
                )
                .child(rule());
        }
        args = args.child(heading(I::Braces, "调用参数"));
        if d.args.is_empty() {
            args = args.child(caption("此对象没有输入参数"));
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
                    .child(
                        Input::new(&arg.value)
                            .small()
                            .disabled(arg.null)
                            .aria_label(format!("参数 {}", arg.name)),
                    ),
            );
        }
        let reason = d.reason(&self.active.config);
        if let Some(reason) = reason {
            args = args
                .child(rule())
                .child(caption(reason).text_color(warning()));
        } else {
            args = args
                .child(rule())
                .child(
                    switch("dbg-rw", "允许事务内写入", d.allow_changes).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.debugger.allow_changes = !s.debugger.allow_changes;
                            cx.notify()
                        },
                    )),
                )
                .child(
                    caption(if d.allow_changes {
                        "结束后回滚。序列取号、外部调用等可能无法撤销。"
                    } else {
                        "默认使用只读事务，首次暂停在函数入口。"
                    })
                    .when(d.allow_changes, |x| x.text_color(warning())),
                );
        }
        scroll_body(args)
    }

    fn debug_state(&self, p: &debug::Stop, cx: &Context<Self>) -> Div {
        let mut stack = column()
            .py_2()
            .gap_1()
            .child(heading(I::Layers, "调用栈").px_3().py_1());
        for frame in &p.stack {
            let level = frame.depth;
            let current = level == p.selected;
            stack = stack.child(
                column()
                    .px_2()
                    .child(
                        chip(("debug-frame", level as usize))
                            .w_full()
                            .when(current, |r| r.bg(selected()).text_color(accent()))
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
        stack = stack.child(rule().mt_2()).child(
            heading(I::Braces, format!("变量 · {}", p.variables.len()))
                .px_3()
                .py_2(),
        );
        for (index, v) in p.variables.iter().enumerate() {
            let open = self.debugger.expanded == Some(index);
            let value = v.value.clone().unwrap_or_else(|| "NULL".into());
            let null = v.value.is_none() || value == "NULL";
            let meta = if v.line > 0 {
                format!("声明于第 {} 行", v.line)
            } else {
                "输入参数".to_owned()
            };
            stack = stack.child(
                column()
                    .px_3()
                    .gap_1()
                    .py_1()
                    .child(
                        row()
                            .id(("dbg-var", index))
                            .cursor_pointer()
                            .gap_1()
                            .hover(|b| b.bg(hover()))
                            .rounded(px(4.))
                            .h(px(26.))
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
                                    .truncate()
                                    .font_family(mono_font())
                                    .child(v.name.clone()),
                            )
                            .child(caption(v.data_type.clone()).truncate())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.debugger.expanded = (!open).then_some(index);
                                cx.notify()
                            })),
                    )
                    .child(
                        div()
                            .ml_4()
                            .font_family(mono_font())
                            .text_color(if null { muted() } else { accent() })
                            .when(!open, |d| d.truncate())
                            .child(if value.is_empty() {
                                "''".to_owned()
                            } else {
                                value.clone()
                            }),
                    )
                    .when(open, |r| {
                        r.child(
                            row()
                                .pl_4()
                                .child(caption(if v.constant {
                                    format!("{meta} · 常量")
                                } else {
                                    meta
                                }))
                                .child(div().flex_1())
                                .child(
                                    icon_btn(("dbg-copy", index), I::Copy, "复制变量值").on_click(
                                        move |_, _, cx| cx.write_to_clipboard(value.clone().into()),
                                    ),
                                ),
                        )
                    }),
            );
        }
        scroll_body(stack)
    }

    fn debug_confirm(&self, call: &debug::Invocation, cx: &Context<Self>) -> Div {
        let title = if call.allow_changes {
            "读写事务 · 结束后回滚"
        } else {
            "只读事务 · 结束后回滚"
        };
        let mut summary = column()
            .gap_3()
            .p_4()
            .child(heading(I::Bug, "确认调用"))
            .child(
                row().gap_2().child(caption("对象")).child(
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
                    .child(cell(151., format!("{} · {}", arg.name, arg.data_type)))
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
                caption(
                    "此操作会实际执行函数或过程。外部请求等副作用可能无法撤销，\
                     请仅在可信开发库中调试。",
                )
                .text_color(warning()),
            )
            .when(call.allow_changes, |r| {
                r.child(caption("已开启写入，事务回滚不会复原序列值。").text_color(danger()))
            })
            .when(production(&self.active.config.environment), |r| {
                r.child(div().text_color(danger()).child("当前连接标记为生产环境。"))
            });
        column()
            .flex_1()
            .overflow_hidden()
            .child(scroll_body(summary))
            .child(
                footer()
                    .child(
                        tool("dbg-edit", I::ArrowLeft, "返回设置").on_click(cx.listener(
                            |s, _, _, cx| {
                                s.debugger.confirmation = None;
                                cx.notify()
                            },
                        )),
                    )
                    .child(div().flex_1())
                    .child(
                        action_btn("dbg-execute", I::Play, "确认调试")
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
                .unwrap_or("可在对象设计器中创建 PL/pgSQL 函数或存储过程。");
            return body.child(blank(
                I::Bug,
                if self.busy.is_some() {
                    "正在读取对象"
                } else {
                    "当前 Schema 没有可调试的对象"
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
        let code = column()
            .flex_1()
            .min_w_0()
            .h_full()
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
                        icon_btn("dbg-copy-source", I::Copy, "复制当前源码")
                            .on_click(move |_, _, cx| cx.write_to_clipboard(source.clone().into())),
                    ),
            )
            .child(d.view.display(breaks, current, d.live() && !d.ready(), cx));
        let inspector = column()
            .h_full()
            .w(px(if compact { 241. } else { 300. }))
            .flex_shrink_0()
            .overflow_hidden()
            .border_l_1()
            .border_color(line())
            .child(if let Some(p) = &d.stop {
                self.debug_state(p, cx)
            } else if d.live() {
                blank(I::Loader, "正在启动", "等待函数入口断点")
            } else {
                self.debug_inputs(cx)
            });
        body.child(
            row()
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
                .child(caption(format!("{count} 个断点")))
                .when(!d.live() && count > 0, |r| {
                    r.child(tool("clear-breaks", I::X, "清空").on_click(cx.listener(
                        |s, _, _, cx| {
                            s.debugger.breaks.clear();
                            cx.notify()
                        },
                    )))
                })
                .child(div().flex_1())
                .child(
                    caption(if d.live() {
                        "点击行号设置断点 · 停止后回滚"
                    } else {
                        "点击可执行语句所在行，设置或取消断点"
                    })
                    .truncate(),
                ),
        )
    }
}

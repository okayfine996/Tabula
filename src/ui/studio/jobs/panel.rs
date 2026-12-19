use super::*;

impl Studio {
    pub(in crate::ui::studio) fn jobs_body(
        &self,
        compact: bool,
        _w: &mut Window,
        cx: &Context<Self>,
    ) -> Div {
        let jobs = &self.jobs;
        let Some(job) = &jobs.current else {
            return column()
                .flex_1()
                .child(blank(
                    I::Clock,
                    "本地任务",
                    "任务保存在本机，可将多个连接上的操作按顺序运行。",
                ))
                .child(
                    footer().child(div().flex_1()).child(
                        tool("job-retry", I::RefreshCw, "重新载入")
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, w, cx| s.init_jobs(w, cx))),
                    ),
                );
        };
        let index = jobs
            .library
            .as_ref()
            .and_then(|l| l.data.iter().position(|j| j.id == job.id));
        let status = jobs.hub.status(&job.id);
        match jobs.screen {
            Screen::Step => return self.job_step_body(cx),
            Screen::Delete | Screen::Start(_) | Screen::Discard(_) => {
                return self.confirm_job(job, cx);
            }
            _ => (),
        }
        let history = jobs.screen == Screen::History;
        let busy = self.busy.is_some();
        let blocked = status.active || busy;
        let names = jobs
            .library
            .as_ref()
            .map(|l| {
                l.data
                    .iter()
                    .map(|j| {
                        if jobs.hub.is_active(&j.id) {
                            format!("{} · 已启用", j.name)
                        } else {
                            j.name.clone()
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let title = index
            .and_then(|i| names.get(i).cloned())
            .unwrap_or_else(|| "未保存的任务".into());
        let bar = toolbar()
            .child(choice(
                "job-select",
                if compact { 186. } else { 248. },
                title,
                names,
                cx,
                |s, i, w, cx| {
                    if s.busy.is_none() {
                        s.change_job(Some(i), w, cx)
                    }
                },
            ))
            .child(
                tool("job-new", I::Plus, "新建")
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| s.change_job(None, w, cx))),
            )
            .child(
                icon_btn("job-copy", I::Copy, "复制当前任务")
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        let draft = s.jobs.snapshot(cx).and_then(|job| {
                            let fresh = s.jobs.fresh()?;
                            Ok(Job {
                                id: fresh.id,
                                name: format!("{} 副本", job.name),
                                ..job
                            })
                        });
                        match draft {
                            Ok(job) => {
                                s.jobs.replace(job, w, cx);
                                s.message = Some("副本尚未保存".into());
                                s.error = None;
                            }
                            Err(e) => s.error = Some(format!("{e:#}")),
                        }
                        cx.notify()
                    })),
            )
            .child(
                icon_btn("job-delete", I::Trash, "删除任务")
                    .disabled(blocked || index.is_none())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.jobs.screen = Screen::Delete;
                        cx.notify()
                    })),
            )
            .child(div().flex_1())
            .child(switch("job-log", "运行记录", history).on_click(cx.listener(
                move |s, _, _, cx| {
                    s.jobs.screen = if history {
                        Screen::Setup
                    } else {
                        Screen::History
                    };
                    s.error = None;
                    s.message = None;
                    cx.notify()
                },
            )))
            .child(
                tool("job-save", I::Save, "保存")
                    .disabled(blocked || job.steps.is_empty() || history)
                    .on_click(cx.listener(|s, _, w, cx| s.save_job(false, None, w, cx))),
            );
        let mut panel = column().flex_1().overflow_hidden().child(bar);
        if history {
            return panel.child(self.job_log(job, &status, cx));
        }
        let labels = ["手动", "间隔分钟", "每天", "工作日"];
        let name = if blocked {
            cell(0., job.name.clone()).font_medium()
        } else {
            field(&jobs.name, "任务名称", 0.)
        };
        let mut first = row()
            .gap_2()
            .child(caption("名称"))
            .child(name)
            .child(caption("计划"));
        if blocked {
            first = first.child(caption(job.schedule.label()).text_color(accent()));
        } else {
            first = first.child(choice(
                "job-timing",
                132.,
                labels[jobs.mode],
                labels.iter().map(|n| n.to_string()).collect(),
                cx,
                |s, i, w, cx| {
                    if s.jobs.mode != i {
                        let old = s.jobs.mode;
                        s.jobs.mode = i;
                        if i == 1 {
                            set(&s.jobs.time, "60", w, cx)
                        } else if i >= 2 && old < 2 {
                            set(&s.jobs.time, "08:30", w, cx)
                        }
                        cx.notify()
                    }
                },
            ));
            if jobs.mode > 0 {
                first = first.child(field(
                    &jobs.time,
                    if jobs.mode == 1 {
                        "间隔分钟数"
                    } else {
                        "本地时间"
                    },
                    93.,
                ));
            }
        }
        let folder = if blocked {
            cell(0., job.output.to_string_lossy().into_owned()).text_color(muted())
        } else {
            field(&jobs.folder, "输出目录", 0.)
        };
        let output = row().gap_2().child(caption("输出")).child(folder).child(
            tool("job-dir", I::FolderOpen, "浏览")
                .disabled(blocked)
                .on_click(
                    cx.listener(|s, _, w, cx| s.job_path(true, s.jobs.folder.clone(), w, cx)),
                ),
        );
        let settings = section().child(first).child(output).child(
            row()
                .gap_2()
                .child(
                    switch("job-continue", "失败后继续其他步骤", job.keep_going).on_click(
                        cx.listener(move |s, _, _, cx| {
                            if !blocked && let Some(j) = &mut s.jobs.current {
                                j.keep_going = !j.keep_going;
                                cx.notify()
                            }
                        }),
                    ),
                )
                .child(div().flex_1())
                .child(
                    caption(if status.active {
                        status.progress.clone()
                    } else if jobs.mode > 0 {
                        "仅本次打开应用期间定时运行".into()
                    } else {
                        "每次运行会建立独立子目录".into()
                    })
                    .truncate(),
                ),
        );
        panel = panel.child(settings);
        let header = table_header()
            .child(cell(33., "#"))
            .child(cell(122., "操作"))
            .child(cell(if compact { 138. } else { 190. }, "连接"))
            .child(cell(0., "内容"))
            .child(cell(124., "顺序与编辑"));
        panel = panel.child(header);
        if job.steps.is_empty() {
            panel = panel.child(blank(
                I::ListChecks,
                "添加第一个步骤",
                "可按顺序备份数据库、传输表、导出查询或生成报表。",
            ));
        } else {
            let mut list = column();
            for (i, step) in job.steps.iter().enumerate() {
                let mut actions = row().gap_1().w(px(124.)).flex_shrink_0();
                for (ix, icon, tip, disabled) in [
                    (0, I::ArrowUp, "上移", i == 0),
                    (1, I::ArrowDown, "下移", i + 1 == job.steps.len()),
                    (2, I::Pencil, "编辑", false),
                    (3, I::Trash, "移除", false),
                ] {
                    actions = actions.child(
                        icon_btn(("job-action", i * 4 + ix), icon, tip)
                            .disabled(disabled || blocked)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if s.jobs.is_active() || s.busy.is_some() {
                                    return;
                                }
                                if ix == 2 {
                                    s.edit_job_step(Some(i), w, cx);
                                    return;
                                }
                                if let Some(j) = &mut s.jobs.current
                                    && i < j.steps.len()
                                {
                                    match ix {
                                        0 if i > 0 => j.steps.swap(i, i - 1),
                                        1 if i + 1 < j.steps.len() => j.steps.swap(i, i + 1),
                                        3 => {
                                            j.steps.remove(i);
                                        }
                                        _ => (),
                                    }
                                    cx.notify();
                                }
                            })),
                    );
                }
                list = list.child(
                    table_row()
                        .child(cell(33., (i + 1).to_string()).text_color(muted()))
                        .child(
                            cell(122., step.action.title())
                                .font_medium()
                                .when(step.action.writes(), |c| c.text_color(warning())),
                        )
                        .child(
                            cell(if compact { 138. } else { 190. }, step.source.label.clone())
                                .text_color(subtext()),
                        )
                        .child(cell(0., step.action.description()).text_color(muted()))
                        .child(actions),
                );
            }
            panel = panel.child(scroll_body(list))
        }
        panel.child(
            footer()
                .child(
                    tool("job-add-step", I::Plus, "添加步骤")
                        .disabled(blocked || job.steps.len() >= 64)
                        .on_click(cx.listener(|s, _, w, cx| s.edit_job_step(None, w, cx))),
                )
                .child(caption(format!("共 {} 步", job.steps.len())))
                .child(div().flex_1())
                .when(status.active, |r| r.child(self.stop_button(&job.id, cx)))
                .when(!status.active, |r| {
                    r.when(jobs.mode != 0, |b| {
                        b.child(
                            tool("arm-job", I::Clock, "启用定时")
                                .disabled(blocked || job.steps.is_empty())
                                .on_click(cx.listener(|s, _, _, cx| s.start_review(true, cx))),
                        )
                    })
                    .child(
                        action_btn("run-job", I::Play, "立即运行")
                            .disabled(blocked || job.steps.is_empty())
                            .on_click(cx.listener(|s, _, _, cx| s.start_review(false, cx))),
                    )
                }),
        )
    }

    fn confirm_job(&self, job: &Job, cx: &Context<Self>) -> Div {
        let running = matches!(self.jobs.screen, Screen::Start(_));
        let write = running && job.writes();
        let (heading_text, tip, button) = match self.jobs.screen {
            Screen::Delete => (
                "删除任务",
                "本地任务配置将被移除，已导出的文件不受影响。",
                "删除任务",
            ),
            Screen::Discard(_) => (
                "放弃未保存的修改",
                "当前任务尚有未保存的更改，切换后这些修改将丢失。",
                "放弃修改",
            ),
            Screen::Start(true) => (
                "核对定时任务",
                "应用退出即停止。步骤失败时暂停计划，不自动重复执行已提交的写入。",
                "保存并启用",
            ),
            _ => (
                "核对运行步骤",
                "任务将按顺序执行。每个步骤独立提交，停止或失败不会撤销之前已完成的步骤。",
                "保存并运行",
            ),
        };
        let job_name = if running {
            value(&self.jobs.name, cx)
        } else {
            job.name.clone()
        };
        let mut content = column().child(
            section()
                .child(heading(I::ListChecks, job_name))
                .child(caption(tip)),
        );
        if running {
            let when = if self.jobs.screen == Screen::Start(true) {
                self.jobs
                    .snapshot(cx)
                    .map(|j| j.schedule.label())
                    .unwrap_or_default()
            } else {
                "立即运行一次".into()
            };
            content = content.child(
                section()
                    .child(caption(format!("{when} · 本地时间")))
                    .child(caption(value(&self.jobs.folder, cx))),
            );
            for (n, step) in job.steps.iter().enumerate() {
                let mut row = section().child(heading(
                    if step.action.writes() {
                        I::Pencil
                    } else {
                        I::Check
                    },
                    format!("{}. {} · {}", n + 1, step.action.title(), step.source.label),
                ));
                let detail = match &step.action {
                    Action::Query { sql, .. } => sql.to_owned(),
                    Action::Transfer { options, .. } => format!(
                        "{}\n{}\n新增 {} · 更新 {} · 每表上限 {} 行",
                        step.action.description(),
                        options.tables.join("、"),
                        if options.insert { "开" } else { "关" },
                        if options.update { "开" } else { "关" },
                        options.limit
                    ),
                    _ => step.action.description(),
                };
                row = row
                    .child(caption(detail).when(step.action.writes(), |e| e.text_color(warning())));
                content = content.child(row)
            }
        }
        column()
            .flex_1()
            .overflow_hidden()
            .child(toolbar().child(heading(I::ListChecks, heading_text)))
            .child(scroll_body(content))
            .when(write, |p| {
                p.child(
                    section().child(
                        row().child(
                            switch(
                                "job-consent",
                                "我已核对目标，允许执行上述数据库写入",
                                self.jobs.acknowledged,
                            )
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.jobs.acknowledged = !s.jobs.acknowledged;
                                cx.notify()
                            })),
                        ),
                    ),
                )
            })
            .child(
                footer()
                    .child(div().flex_1())
                    .child(
                        tool("abort-job-action", I::X, "取消")
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.jobs.screen = Screen::Setup;
                                s.error = None;
                                cx.notify()
                            })),
                    )
                    .child(
                        action_btn(
                            "submit-job",
                            if running { I::Play } else { I::Check },
                            button,
                        )
                        .disabled(self.busy.is_some() || (write && !self.jobs.acknowledged))
                        .on_click(cx.listener(|s, _, w, cx| match s.jobs.screen {
                            Screen::Discard(index) => s.load_job_at(index, w, cx),
                            Screen::Delete => s.save_job(true, None, w, cx),
                            Screen::Start(armed) => s.save_job(false, Some(armed), w, cx),
                            _ => (),
                        })),
                    ),
            )
    }
}

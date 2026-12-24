use super::*;
use crate::i18n::{tf, tr};
impl Studio {
    pub(super) fn stop_button(&self, id: &str, cx: &Context<Self>) -> Button {
        let id = id.to_owned();
        tool("stop-batch", I::CircleStop, tr("停止任务")).on_click(cx.listener(
            move |s, _, _, cx| {
                s.jobs.hub.stop(&id);
                cx.notify();
            },
        ))
    }
    pub(super) fn job_log(&self, job: &Job, status: &Status, cx: &Context<Self>) -> Div {
        let mut body = column().flex_1().overflow_hidden();
        if status.active {
            body = body.child(
                toolbar()
                    .child(glyph(I::Clock, 15.).text_color(accent()))
                    .when_some(status.schedule.clone(), |b, s| b.child(caption(s)))
                    .child(cell(0., status.progress.clone()).font_medium())
                    .child(self.stop_button(&job.id, cx)),
            );
        }
        if let Some(e) = status.error.clone() {
            body = body.child(section().child(caption(e).text_color(danger())));
        }
        let pos = self
            .jobs
            .history_index
            .min(status.history.len().saturating_sub(1));
        let mut foot = footer()
            .child(
                tool("back-job", I::ArrowLeft, tr("任务设置")).on_click(cx.listener(
                    |s, _, _, cx| {
                        s.jobs.screen = Screen::Setup;
                        cx.notify()
                    },
                )),
            )
            .child(div().flex_1());
        if let Some(run) = status.history.get(pos) {
            let dir = run.directory.clone();
            let mut list = column();
            for event in &run.events {
                let color = if event.ok { accent() } else { danger() };
                list = list.child(
                    section()
                        .child(
                            row()
                                .gap_2()
                                .child(
                                    glyph(
                                        if event.ok {
                                            I::CircleCheck
                                        } else {
                                            I::CircleAlert
                                        },
                                        15.,
                                    )
                                    .text_color(color),
                                )
                                .child(
                                    cell(0., format!("{}. {}", event.step, event.title))
                                        .font_medium(),
                                )
                                .child(caption(format!("{} ms", event.elapsed_ms))),
                        )
                        .child(
                            caption(event.note.clone()).when(!event.ok, |v| v.text_color(danger())),
                        ),
                );
            }
            body = body
                .child(
                    toolbar()
                        .child(choice(
                            "run-select",
                            216.,
                            run.at.clone(),
                            status.history.iter().map(|r| r.at.clone()).collect(),
                            cx,
                            |s, i, _, cx| {
                                s.jobs.history_index = i;
                                cx.notify()
                            },
                        ))
                        .child(cell(0., run.label()).text_color(if run.ok {
                            accent()
                        } else {
                            danger()
                        })),
                )
                .when_some(run.notice.clone(), |b, notice| {
                    b.child(section().child(caption(notice)))
                })
                .child(scroll_body(list));
            foot = foot
                .child(
                    caption(
                        run.directory
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    )
                    .truncate(),
                )
                .child(
                    tool("show-run", I::FolderOpen, tr("显示文件"))
                        .on_click(move |_, _, cx| cx.reveal_path(&dir)),
                );
        } else {
            body = body.child(blank(
                I::Clock,
                if status.active {
                    tr("等待本次运行完成")
                } else {
                    tr("本次会话暂无运行记录")
                },
                tr("最近 40 次记录保留在本次会话中，每次运行的摘要会保存到对应输出目录。"),
            ))
        }
        body.child(foot)
    }
}

impl Workspace {
    pub(in crate::ui) fn active_jobs(&self, bar: Div, cx: &Context<Self>) -> Div {
        let count = self.job_hub.active();
        bar.when(count > 0, |bar| {
            bar.child(
                chip("active-local-jobs")
                    .h(px(22.))
                    .text_color(accent())
                    .child(glyph(I::Clock, 13.))
                    .child(tf!("任务 {count}", "Jobs {count}"))
                    .on_click(cx.listener(|s, _, w, cx| s.show_tool(Page::Jobs, None, w, cx))),
            )
        })
    }
}

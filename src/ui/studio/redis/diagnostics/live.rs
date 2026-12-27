//! Render a rolling window of command metadata. Selection, tab switches and
//! a dropped studio cannot leave a MONITOR connection running unattended.
use std::{collections::VecDeque, time::Duration};

use reports::{Capture, MAX_SECONDS, TraceEvent};

use super::*;
use crate::i18n::{tf, tr};

const VISIBLE: usize = 200;

#[derive(Default)]
pub(super) struct Trace {
    cancel: Option<CancellationToken>,
    generation: u64,
    nodes: usize,
    received: u64,
    skipped: u64,
    rows: VecDeque<Capture>,
}
impl Trace {
    pub(super) fn stop(&mut self) {
        if let Some(token) = self.cancel.take() {
            token.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
        self.nodes = 0;
    }
    fn push(&mut self, event: TraceEvent) {
        match event {
            TraceEvent::Ready(n) => self.nodes = n,
            TraceEvent::Command(record, lost) => {
                self.received = self.received.saturating_add(1);
                self.skipped = lost;
                self.rows.push_front(record);
                self.rows.truncate(VISIBLE);
            }
        }
    }
}
impl Drop for Trace {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Studio {
    fn trace_commands(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::RedisDiagnostics
            || self.busy.is_some()
            || self.redis.diagnostics.tab != Tab::Live
        {
            return;
        }
        let db = self.source();
        let trace = &mut self.redis.diagnostics.stream;
        if trace.cancel.is_some() {
            return;
        }
        trace.stop();
        let generation = trace.generation;
        trace.received = 0;
        trace.skipped = 0;
        trace.rows.clear();
        let token = CancellationToken::new();
        trace.cancel = Some(token.clone());
        self.error = None;
        self.message = None;
        let (tx, rx) = async_channel::bounded(256);
        let job = self.runtime.spawn(reports::trace(db, tx, token));
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                let alive = this
                    .update(cx, |s, cx| {
                        let trace = &mut s.redis.diagnostics.stream;
                        if trace.generation != generation {
                            return false;
                        }
                        trace.push(first);
                        for _ in 1..128 {
                            let Ok(event) = rx.try_recv() else {
                                break;
                            };
                            trace.push(event);
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
            }
            drop(rx);
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                let trace = &mut s.redis.diagnostics.stream;
                if trace.generation != generation {
                    return;
                }
                trace.stop();
                match result {
                    Ok(Ok(lost)) => {
                        trace.skipped = lost;
                        s.message = Some(tf!(
                            "已达到 {MAX_SECONDS} 秒上限，实时监听已停止",
                            "The limit of {MAX_SECONDS} seconds was reached. Live monitoring \
                             stopped"
                        ));
                    }
                    Ok(Err(e)) => s.error = Some(error_text(&e)),
                    Err(_) => s.error = Some(tr("监听任务中断，请重新启动").into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn trace_toolbar(&self, cx: &Context<Self>) -> Div {
        let t = &self.redis.diagnostics.stream;
        let active = t.cancel.is_some();
        let state = if !active {
            tr("已停止").into()
        } else if t.nodes == 0 {
            tr("正在连接…").into()
        } else {
            tf!(
                "监听中 · {} 个主节点",
                "Monitoring · primaries: {}",
                t.nodes
            )
        };
        toolbar()
            .child(
                glyph(if active { I::CircleDot } else { I::Circle }, 14.).text_color(if active {
                    accent()
                } else {
                    muted()
                }),
            )
            .child(cell(0., state).font_medium())
            .child(
                compact_tool(
                    "redis-trace-clear",
                    I::Trash,
                    tr("清空列表"),
                    self.narrow_pane(),
                )
                .disabled(t.rows.is_empty())
                .on_click(cx.listener(|s, _, _, cx| {
                    s.redis.diagnostics.stream.rows.clear();
                    cx.notify();
                })),
            )
            .child(
                action_btn(
                    "redis-trace",
                    if active { I::CircleStop } else { I::Play },
                    if active {
                        tr("停止监听")
                    } else {
                        tr("开始监听")
                    },
                )
                .when(active, |b| b.danger())
                .on_click(cx.listener(|s, _, _, cx| {
                    if s.redis.diagnostics.stream.cancel.is_some() {
                        s.redis.diagnostics.stop();
                        cx.notify();
                    } else {
                        s.trace_commands(cx);
                    }
                })),
            )
    }

    pub(super) fn command_feed(&self, compact: bool, cx: &Context<Self>) -> Div {
        let d = &self.redis.diagnostics;
        let t = &d.stream;
        let filter = value(&d.filter, cx).to_ascii_uppercase();
        let mut out = column().flex_1().min_h_0().child(self.trace_toolbar(cx));
        let rows = t
            .rows
            .iter()
            .filter(|r| r.command.contains(&filter))
            .collect::<Vec<_>>();
        if rows.is_empty() {
            let (title, tip) = if !t.rows.is_empty() {
                (tr("没有匹配的命令"), tr("清除命令筛选后可查看其他记录。"))
            } else if t.cancel.is_some() {
                (
                    tr("等待新的命令"),
                    tr("监听所有逻辑库。离开页面将自动停止。"),
                )
            } else {
                (
                    tr("实时查看命令"),
                    tr("MONITOR 会增加服务器负载。请短时使用，离开页面即停止。"),
                )
            };
            out = out.child(blank(I::Activity, title, tip));
        } else {
            let source = if self.narrow_pane() {
                118.
            } else if compact {
                147.
            } else {
                215.
            };
            let narrow = self.narrow_pane();
            let head = table_header()
                .when(!narrow, |head| {
                    head.child(cell(154., tr("本地时间")))
                        .child(cell(55., tr("主节点")))
                        .child(cell(51., tr("库")))
                })
                .child(cell(0., tr("命令")))
                .child(cell(source, tr("来源")));
            let body = column().children(rows.iter().map(|item| {
                let row = if narrow {
                    let facts = format!(
                        "{} · {} {} · DB {}",
                        item.at,
                        tr("主节点"),
                        item.primary,
                        item.database
                    );
                    table_row()
                        .h(STACKED_ROW)
                        .child(stacked(item.command.clone(), facts))
                } else {
                    table_row()
                        .h_8()
                        .child(cell(154., item.at.clone()).text_color(muted()))
                        .child(cell(55., item.primary.to_string()))
                        .child(cell(51., item.database.to_string()))
                        .child(cell(0., item.command.clone()).font_medium())
                };
                row.child(cell(source, item.source.clone()).text_color(subtext()))
            }));
            out = out.child(head).child(scroll_body(body));
        }
        out.child(
            table_header()
                .child(cell(
                    0.,
                    tf!(
                        "限 {MAX_SECONDS} 秒 · 最近 {VISIBLE} 条 · 隐藏参数，不写入历史",
                        "{MAX_SECONDS} seconds at most · last {VISIBLE} · arguments are hidden \
                         and not written to history"
                    ),
                ))
                .child(
                    caption(tf!(
                        "接收 {}  ·  跳过 {}",
                        "Received {}  ·  skipped {}",
                        t.received,
                        t.skipped
                    ))
                    .when(t.skipped > 0, |d| d.text_color(warning())),
                ),
        )
    }
}

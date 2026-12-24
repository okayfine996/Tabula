use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use dbtools::monitor::{self, Report, Topic};

use super::*;
use crate::i18n::{tf, tr};

const LIMIT: usize = 50;
const SPARKLINE_LIMIT: usize = 40;
pub(super) struct Monitor {
    filter: Entity<InputState>,
    topic: Topic,
    report: Option<Report>,
    history: VecDeque<f64>,
    offset: usize,
    sort: Option<(usize, bool)>,
    selected: Option<usize>,
    interval: u64,
    timer: Option<Task<()>>,
}
impl Monitor {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let filter = text_input(tr("筛选监控结果"), "", w, cx);
        cx.subscribe(&filter, |s, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                s.monitor.offset = 0;
                s.monitor.selected = None;
                cx.notify()
            }
        })
        .detach();
        Self {
            filter,
            topic: Topic::Summary,
            report: None,
            history: VecDeque::new(),
            offset: 0,
            sort: None,
            selected: None,
            interval: 0,
            timer: None,
        }
    }
    pub fn stop(&mut self) {
        self.interval = 0;
        self.timer = None
    }
    fn matches(&self, r: &Report, cx: &App) -> Vec<usize> {
        let needle = self.filter.read(cx).value().to_lowercase();
        let mut indexes = (0..r.rows.len())
            .filter(|&i| {
                needle.is_empty() || r.rows[i].iter().any(|s| s.to_lowercase().contains(&needle))
            })
            .collect::<Vec<_>>();
        if let Some((column, desc)) = self.sort {
            indexes.sort_by(|a, b| {
                let value = |i: usize| r.rows[i].get(column).map_or("", String::as_str);
                let a = value(*a);
                let b = value(*b);
                let order = match (a.parse::<f64>(), b.parse::<f64>()) {
                    (Ok(a), Ok(b)) => a.total_cmp(&b),
                    (Ok(_), _) => std::cmp::Ordering::Less,
                    (_, Ok(_)) => std::cmp::Ordering::Greater,
                    _ => a.cmp(b),
                };
                if desc { order.reverse() } else { order }
            })
        }
        indexes
    }
}
impl Studio {
    pub(super) fn init_monitor(&mut self, cx: &mut Context<Self>) {
        if let Some(first) = Topic::available(self.kind()).first()
            && !Topic::available(self.kind()).contains(&self.monitor.topic)
        {
            self.monitor.topic = *first;
        }
        if self.monitor.report.is_none() {
            self.monitor_load(cx);
        }
    }
    fn monitor_load(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let db = self.source();
        let topic = self.monitor.topic;
        self.monitor.selected = None;
        if topic == Topic::Commands {
            let start = Instant::now();
            let entries = self
                .state
                .recent_raw_log(200)
                .into_iter()
                .filter(|e| e.connection == self.active.config.name)
                .map(|e| {
                    vec![
                        e.status,
                        e.elapsed_ms.to_string(),
                        e.rows.to_string(),
                        e.sql,
                        e.detail.unwrap_or_default(),
                    ]
                })
                .collect();
            self.monitor.report = Some(Report::new(
                [
                    tr("状态"),
                    tr("耗时 ms"),
                    tr("记录数"),
                    tr("命令"),
                    tr("错误详情"),
                ]
                .map(str::to_owned)
                .to_vec(),
                entries,
                start,
            ));
            self.error = None;
            self.message = None;
            cx.notify();
            return;
        }
        self.run(
            tr("读取服务器指标"),
            move |cancel| async move {
                let report = monitor::read(&db, topic).await?;
                dbtools::check_cancel(&cancel)?;
                Ok(report)
            },
            |s, r, _| {
                let sample = r
                    .rows
                    .iter()
                    .find_map(|row| row.get(1).and_then(|v| v.trim().parse::<f64>().ok()))
                    .unwrap_or(r.rows.len() as f64);
                if sample.is_finite() {
                    if s.monitor.history.len() >= SPARKLINE_LIMIT {
                        s.monitor.history.pop_front();
                    }
                    s.monitor.history.push_back(sample);
                }
                s.monitor.report = Some(r);
            },
            cx,
        )
    }
    fn monitor_interval(&mut self, seconds: u64, cx: &mut Context<Self>) {
        self.monitor.stop();
        if seconds == 0 {
            return;
        }
        self.monitor.interval = seconds;
        self.monitor.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(seconds))
                    .await;
                let stop = this
                    .update(cx, |s, cx| {
                        if s.page != Page::Monitor || s.monitor.interval != seconds {
                            return true;
                        }
                        if s.error.is_some() {
                            s.monitor.interval = 0;
                            cx.notify();
                            return true;
                        }
                        if s.monitor.selected.is_none() {
                            s.monitor_load(cx)
                        }
                        false
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        }))
    }

    fn monitor_row(&self, r: &Report, i: usize, cx: &Context<Self>) -> Div {
        let mut body = column();
        let mut all = String::new();
        for (j, (field, value)) in r.fields.iter().zip(&r.rows[i]).enumerate() {
            let copy = value.clone();
            all.push_str(&format!("{field}\t{value}\n"));
            body = body.child(
                row()
                    .w_full()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(hairline())
                    .child(div().w(px(162.)).text_color(muted()).child(field.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(mono_font())
                            .child(value.clone()),
                    )
                    .child(
                        icon_btn(("copy-field-value", j), I::Copy, tr("复制字段值")).on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(copy.clone().into())
                            }),
                        ),
                    ),
            );
        }
        let can_end =
            self.monitor.topic == Topic::Sessions && r.statement(self.kind(), i, true).is_ok();
        let can_cancel =
            self.monitor.topic == Topic::Sessions && r.statement(self.kind(), i, false).is_ok();
        let back = table_header()
            .h(px(42.))
            .child(
                tool("all-monitor-rows", I::ArrowLeft, tr("返回")).on_click(cx.listener(
                    |s, _, _, cx| {
                        s.monitor.selected = None;
                        cx.notify()
                    },
                )),
            )
            .child(caption(tf!(
                "记录 {} · 已暂停刷新",
                "Record {} · refresh paused",
                i + 1
            )))
            .child(div().flex_1())
            .when(can_cancel, |bar| {
                bar.child(
                    tool("session-cancel", I::CircleStop, tr("取消查询 SQL"))
                        .disabled(self.active.config.read_only)
                        .on_click(cx.listener(move |s, _, w, cx| s.session_sql(i, false, w, cx))),
                )
            })
            .when(can_end, |bar| {
                bar.child(
                    tool("session-kill", I::Unplug, tr("断开会话 SQL"))
                        .disabled(self.active.config.read_only)
                        .on_click(cx.listener(move |s, _, w, cx| s.session_sql(i, true, w, cx))),
                )
            })
            .child(
                icon_btn("copy-row-detail", I::Copy, tr("复制整行")).on_click(
                    cx.listener(move |_, _, _, cx| cx.write_to_clipboard(all.clone().into())),
                ),
            );
        column()
            .flex_1()
            .overflow_hidden()
            .child(back)
            .child(scroll_body(body))
    }
    fn session_sql(&self, i: usize, execute: bool, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(report) = self.monitor.report.as_ref()
            && let Ok(sql) = report.statement(self.kind(), i, execute)
        {
            self.to_editor(
                tf!(
                    "-- 核对当前会话编号。编号可能已被服务器重新分配。\n{sql}",
                    "-- Check the session id first. The server may have reused it.\n{sql}"
                ),
                false,
                w,
                cx,
            );
        }
    }

    pub(super) fn monitor_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let m = &self.monitor;
        let topics = Topic::available(self.kind());
        let busy = self.busy.is_some();
        let seconds = [0u64, 5, 15, 30, 60, 120];
        let rate = |n| {
            if n == 0 {
                tr("手动刷新").into()
            } else {
                tf!("{n} 秒", "{n} seconds")
            }
        };
        let top = toolbar()
            .child(choice(
                "monitor-topic",
                if compact { 130. } else { 160. },
                m.topic.title(),
                topics.iter().map(|v| v.title().to_string()).collect(),
                cx,
                move |s, i, w, cx| {
                    let m = &mut s.monitor;
                    m.filter.update(cx, |t, cx| t.set_value("", w, cx));
                    m.topic = topics[i];
                    m.offset = 0;
                    m.report = None;
                    m.history.clear();
                    m.sort = None;
                    s.monitor_load(cx);
                },
            ))
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&m.filter).small().aria_label(tr("筛选监控结果"))),
            )
            .child(choice(
                "monitor-rate",
                107.,
                rate(m.interval),
                seconds.into_iter().map(rate).collect(),
                cx,
                move |s, i, _, cx| s.monitor_interval(seconds[i], cx),
            ))
            .child(
                icon_btn("monitor-refresh", I::RefreshCw, tr("刷新"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| s.monitor_load(cx))),
            )
            .when_some(m.topic.query(self.kind()), |b, sql| {
                b.child(
                    icon_btn("monitor-query", I::SquareTerminal, tr("在查询中查看命令"))
                        .disabled(busy)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.to_editor(sql.to_owned(), false, w, cx)
                        })),
                )
            })
            .child(
                tool("monitor-export", I::Download, "CSV")
                    .disabled(busy || m.report.is_none())
                    .tooltip(tr("导出全部监控结果"))
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(r) = &s.monitor.report {
                            match r.csv() {
                                Ok(text) => s.save_text("monitor.csv", text, cx),
                                Err(e) => {
                                    s.error = Some(e.to_string());
                                    cx.notify()
                                }
                            }
                        }
                    })),
            );
        let root = column().flex_1().overflow_hidden().child(top);
        let Some(r) = &m.report else {
            return root.child(blank(
                I::Activity,
                if busy {
                    tr("正在查询")
                } else {
                    tr("无法读取监控数据")
                },
                tr("部分系统视图需要额外权限，其他监控项仍可单独使用。"),
            ));
        };
        if let Some(i) = m.selected.filter(|i| *i < r.rows.len()) {
            return root.child(self.monitor_row(r, i, cx));
        }
        if let Some(note) = r.note {
            return root.child(blank(I::Activity, tr("没有可显示的记录"), note));
        }
        let hits = m.matches(r, cx);
        let offset = m.offset.min(hits.len().saturating_sub(1) / LIMIT * LIMIT);
        let count = hits.len();
        let take = r.fields.len().min(if compact { 4 } else { 6 });
        let mut head = table_header();
        for (j, name) in r.fields.iter().enumerate().take(take) {
            let sort = m.sort.filter(|(i, _)| *i == j).map(|(_, d)| d);
            head = head.child(
                row()
                    .id(("monitor-column", j))
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .gap_1()
                    .hover(|r| r.text_color(accent()))
                    .child(cell(0., name.clone()))
                    .when_some(sort, |r, d| {
                        r.child(glyph(if d { I::ArrowDown } else { I::ArrowUp }, 13.))
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.monitor.sort = match sort {
                            None => Some((j, false)),
                            Some(false) => Some((j, true)),
                            Some(true) => None,
                        };
                        s.monitor.offset = 0;
                        cx.notify()
                    })),
            );
        }
        head = head.child(cell(22., ""));
        let mut body = column();
        for &i in hits.iter().skip(offset).take(LIMIT) {
            let mut line = table_row()
                .id(("monitor-line", i))
                .cursor_pointer()
                .hover(|r| r.bg(hover()))
                .on_click(cx.listener(move |s, _, _, cx| {
                    if s.busy.is_none() {
                        s.monitor.selected = Some(i);
                        cx.notify()
                    }
                }));
            for (j, value) in r.rows[i].iter().enumerate().take(take) {
                line = line.child(
                    cell(0., value.clone())
                        .when(j == 0, |c| c.font_medium())
                        .when(j > 0, |c| c.text_color(subtext())),
                );
            }
            body = body.child(line.child(glyph(I::ChevronRight, 14.).text_color(muted()).mr_2()));
        }
        let status = if r.fields.len() > take {
            tf!(
                " · 共 {} 列，点击行查看全部",
                " · {} columns in total. Click a row to see all",
                r.fields.len()
            )
        } else {
            String::new()
        };
        let footer = footer()
            .h(px(44.))
            .child(
                caption(tf!(
                    "{} · {} ms · {count} / {} 行{status}",
                    "{} · {} ms · {count} / {} rows{status}",
                    r.when,
                    r.elapsed,
                    r.rows.len()
                ))
                .truncate(),
            )
            .child(div().flex_1())
            .when(count > LIMIT, |r| {
                r.child(
                    icon_btn("monitor-prev", I::ChevronLeft, tr("上页"))
                        .disabled(offset == 0)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.monitor.offset = offset.saturating_sub(LIMIT);
                            cx.notify()
                        })),
                )
                .child(caption(format!(
                    "{} / {}",
                    offset / LIMIT + 1,
                    count.div_ceil(LIMIT)
                )))
                .child(
                    icon_btn("monitor-next", I::ChevronRight, tr("下页"))
                        .disabled(offset + LIMIT >= count)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.monitor.offset = offset + LIMIT;
                            cx.notify()
                        })),
                )
            });
        let mut root = root;
        if m.history.len() >= 2 {
            let min = m.history.iter().copied().fold(f64::INFINITY, f64::min);
            let max = m.history.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let span = (max - min).max(1.0);
            let latest = m.history.back().copied().unwrap_or(0.0);
            let bars = m.history.iter().enumerate().map(|(idx, &val)| {
                let frac = ((val - min) / span).clamp(0.15, 1.0) as f32;
                div()
                    .id(("spark-bar", idx))
                    .w(px(6.))
                    .h(px(20. * frac))
                    .rounded(px(2.))
                    .bg(accent())
            });
            root = root.child(
                row()
                    .h(px(32.))
                    .px_4()
                    .gap_2()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(hairline())
                    .child(caption(tf!(
                        "趋势 ({} 次采样)",
                        "Trend ({} samples)",
                        m.history.len()
                    )))
                    .child(row().items_end().gap(px(2.)).h(px(22.)).children(bars))
                    .child(div().flex_1())
                    .child(caption(tf!(
                        "最小 {min:.0} · 当前 {latest:.0} · 最大 {max:.0}",
                        "Min {min:.0} · now {latest:.0} · max {max:.0}"
                    ))),
            );
        }
        root.child(head)
            .child(if hits.is_empty() {
                blank(
                    I::Activity,
                    tr("没有匹配的记录"),
                    tr("可以更换指标、清除筛选或稍后刷新。"),
                )
            } else {
                scroll_body(body)
            })
            .child(footer)
    }
}

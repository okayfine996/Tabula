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
            .filter(|&i| needle.is_empty() || found(r, i, &needle))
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
/// What a metric name in bytes ends with. The name keeps it in a copy or a CSV file.
const BYTE_UNIT: &str = " / B";

/// Whether the server reports a number of this name in bytes.
fn in_bytes(name: &str) -> bool {
    let name = name.to_lowercase();
    let mut words = name.split('_');
    name.ends_with(&BYTE_UNIT.to_lowercase())
        || words.any(|word| matches!(word, "bytes" | "maxbytes")) && !name.contains("per_")
        || matches!(
            name.as_str(),
            "data_length" | "index_length" | "data_free" | "memory_usage" | "peak_memory"
        )
}

/// How a cell reads better than the server wrote it, if it does. Sorting, copies and files use the
/// original.
fn shown(report: &Report, row: usize, column: usize) -> Option<String> {
    let cells = report.rows.get(row)?;
    let value = cells.get(column)?;
    // In a list of metrics the first cell names what the second holds.
    let metrics = report.fields.len() == 2;
    if metrics && column == 0 {
        return value.strip_suffix(BYTE_UNIT).map(ToOwned::to_owned);
    }
    let name = if metrics {
        cells.first()?
    } else {
        report.fields.get(column)?
    };
    in_bytes(name).then(|| value.parse().ok().map(byte_label))?
}

/// The column with the text of a statement. A server may also have a `COMMAND` column that only
/// says what kind of work a session does, so that name counts last.
fn statement_column(fields: &[String]) -> Option<usize> {
    const NAMES: [&str; 8] = [
        "info",
        "query",
        "trx_query",
        "statement",
        "sql_text",
        "digest_text",
        "command",
        "cmd",
    ];
    NAMES
        .iter()
        .find_map(|name| fields.iter().position(|f| f.eq_ignore_ascii_case(name)))
        // In the list of commands that this app has run.
        .or_else(|| fields.iter().position(|f| f == tr("命令")))
}

/// The shares of the width that the listed columns get, from their longest texts. The lengths are
/// in steps, so that a refresh seldom moves a column.
fn shares(report: &Report, rows: &[usize], listed: &[usize]) -> Vec<f32> {
    const STEP: usize = 4;
    const GAP: usize = 2;
    let statement = statement_column(&report.fields);
    listed
        .iter()
        .map(|&column| {
            // A statement may be very long, and would leave no room for the others.
            let most = if statement == Some(column) { 40 } else { 24 };
            let name = report.fields.get(column).map_or(0, |f| f.chars().count());
            let longest = rows
                .iter()
                .filter_map(|&row| {
                    let value = report.rows.get(row)?.get(column)?;
                    let text = shown(report, row, column);
                    Some(text.as_ref().unwrap_or(value).chars().take(most).count())
                })
                .fold(name, usize::max)
                .saturating_add(GAP)
                .clamp(8, most);
            f32::from(u16::try_from(longest.next_multiple_of(STEP)).unwrap_or(u16::MAX))
        })
        .collect()
}

/// The columns of the list. The statement is what a user looks for, so it takes the last place
/// where it would not fit otherwise.
fn listed_columns(fields: &[String], most: usize) -> Vec<usize> {
    let mut columns = (0..fields.len().min(most)).collect::<Vec<_>>();
    if let Some(statement) = statement_column(fields)
        && !columns.contains(&statement)
        && let Some(last) = columns.last_mut()
    {
        *last = statement;
    }
    columns
}

/// Whether a row holds the lowercase text, either as the server wrote it or as the list shows it.
fn found(report: &Report, row: usize, needle: &str) -> bool {
    let holds = |text: &str| text.to_lowercase().contains(needle);
    report.rows.get(row).is_some_and(|cells| {
        cells.iter().enumerate().any(|(column, value)| {
            holds(value) || shown(report, row, column).is_some_and(|text| holds(&text))
        })
    })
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
                        match e.status.as_str() {
                            "success" => tr("成功"),
                            "cancelled" => tr("已取消"),
                            _ => tr("失败"),
                        }
                        .to_owned(),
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

    /// Goes back from one row to the list. Says whether a row was open.
    pub(super) fn close_monitor_row(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.monitor.selected.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    fn monitor_row(&self, r: &Report, i: usize, cx: &Context<Self>) -> Div {
        // Brings a line of text to the middle of the button beside it.
        const TEXT_TOP: f32 = 3.5;
        let statement = statement_column(&r.fields);
        let mut body = column();
        let mut all = String::new();
        for (j, (field, value)) in r.fields.iter().zip(&r.rows[i]).enumerate() {
            let copy = value.clone();
            let sql = value.clone();
            let has_sql = statement == Some(j)
                && self.kind().is_sql()
                && !value.trim().is_empty()
                && value != "NULL";
            // The name of a metric needs no second form beside it.
            let short = shown(r, i, j).filter(|_| in_bytes(field) || j > 0);
            all.push_str(&format!("{field}\t{value}\n"));
            body = body.child(
                row()
                    .w_full()
                    .items_start()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(hairline())
                    .child(
                        div()
                            .w(px(162.))
                            .flex_shrink_0()
                            .pt(px(TEXT_TOP))
                            .text_color(muted())
                            .child(field.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pt(px(TEXT_TOP))
                            .font_family(mono_font())
                            .child(value.clone()),
                    )
                    .when_some(short, |line, short| {
                        line.child(caption(short).pt(px(TEXT_TOP)).flex_shrink_0())
                    })
                    .when(has_sql, |line| {
                        line.child(
                            icon_btn("open-monitor-sql", I::SquareTerminal, tr("打开到编辑器"))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.to_editor(sql.clone(), false, w, cx)
                                })),
                        )
                    })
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
                        s.close_monitor_row(cx);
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
        // In a narrow pane the filter gets a line of its own.
        let narrow = self.narrow_pane();
        let filter = || text_field(&m.filter).aria_label(tr("筛选监控结果"));
        let top = if narrow {
            wrapping_toolbar()
        } else {
            toolbar()
        };
        let top = top
            .child(choice(
                "monitor-topic",
                if self.half_width() {
                    130.
                } else {
                    by_locale(150., 204.)
                },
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
            .when(!narrow, |bar| {
                bar.child(div().flex_1().min_w_0().child(filter()))
            })
            .child(choice(
                "monitor-rate",
                107.,
                rate(m.interval),
                seconds.into_iter().map(rate).collect(),
                cx,
                move |s, i, _, cx| s.monitor_interval(seconds[i], cx),
            ))
            .when(narrow, |bar| bar.child(div().flex_1()))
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
                compact_tool("monitor-export", I::Download, "CSV", self.half_width())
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
            )
            .when(narrow, |bar| bar.child(div().w_full().child(filter())));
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
        let listed = listed_columns(&r.fields, if compact { 4 } else { 6 });
        let page = hits
            .iter()
            .skip(offset)
            .take(LIMIT)
            .copied()
            .collect::<Vec<_>>();
        let shares = shares(r, &page, &listed);
        let mut head = table_header();
        for (&j, &share) in listed.iter().zip(&shares) {
            let Some(name) = r.fields.get(j) else {
                continue;
            };
            let sort = m.sort.filter(|(i, _)| *i == j).map(|(_, d)| d);
            head = head.child(
                row()
                    .id(("monitor-column", j))
                    .map(pressable)
                    .flex_1()
                    .flex_grow(share)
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
        for &i in &page {
            let mut line = table_row()
                .id(("monitor-line", i))
                .map(pressable)
                .cursor_pointer()
                .hover(|r| r.bg(hover()))
                .on_click(cx.listener(move |s, _, _, cx| {
                    if s.busy.is_none() {
                        s.monitor.selected = Some(i);
                        cx.notify()
                    }
                }));
            for (&j, &share) in listed.iter().zip(&shares) {
                let Some(value) = r.rows[i].get(j) else {
                    continue;
                };
                line = line.child(
                    cell(0., shown(r, i, j).unwrap_or_else(|| value.clone()))
                        .flex_grow(share)
                        .when(j == 0, |c| c.font_medium())
                        .when(j > 0, |c| c.text_color(subtext())),
                );
            }
            body = body.child(line.child(glyph(I::ChevronRight, 14.).text_color(muted()).mr_2()));
        }
        let status = if count > 0 && r.fields.len() > listed.len() {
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
            .child(footer_note(tf!(
                "{} · {} · {count} / {} 行{status}",
                "{} · {} · {count} / {} rows{status}",
                r.when,
                duration_label(r.elapsed),
                r.rows.len()
            )))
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
            .child(if r.rows.is_empty() {
                blank(
                    I::Activity,
                    tr("没有可显示的记录"),
                    tr("服务器目前没有这类记录，可以稍后刷新。"),
                )
            } else if hits.is_empty() {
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

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::{Report, found, listed_columns, shares, shown};

    fn report(fields: &[&str], row: &[&str]) -> Report {
        let owned = |cells: &[&str]| cells.iter().map(ToString::to_string).collect::<Vec<_>>();
        Report::new(owned(fields), vec![owned(row)], Instant::now())
    }

    #[test]
    fn test_should_write_byte_counts_in_a_readable_unit() {
        let metrics = report(&["Metric", "Value"], &["Database size / B", "135168"]);
        assert_eq!(shown(&metrics, 0, 0).as_deref(), Some("Database size"));
        assert_eq!(shown(&metrics, 0, 1).as_deref(), Some("132.0 KiB"));

        for (needle, hit) in [("132.0 kib", true), ("135168", true), ("133", false)] {
            assert_eq!(found(&metrics, 0, needle), hit, "{needle}");
        }

        let tables = report(
            &["TABLE_NAME", "DATA_LENGTH", "TABLE_ROWS", "read_bytes"],
            &["orders", "2097152", "4096", ""],
        );
        assert_eq!(shown(&tables, 0, 1).as_deref(), Some("2.0 MiB"));
        for column in [0, 2, 3, 9] {
            assert_eq!(shown(&tables, 0, column), None, "{column}");
        }
    }

    #[test]
    fn test_should_list_the_statement_of_a_session() {
        let listed = |fields: &str, most| {
            let fields = fields.split(' ').map(ToOwned::to_owned).collect::<Vec<_>>();
            listed_columns(&fields, most)
        };
        let mysql = "ID USER DB COMMAND TIME STATE HOST INFO";
        assert_eq!(listed(mysql, 6), [0, 1, 2, 3, 4, 7]);
        assert_eq!(listed(mysql, 4), [0, 1, 2, 7]);
        let mongodb = "opid op ns secs_running active client appName command";
        assert_eq!(listed(mongodb, 6), [0, 1, 2, 3, 4, 7]);
        // Already among the first columns, or not there at all.
        assert_eq!(listed("query calls total_ms avg_ms", 3), [0, 1, 2]);
        assert_eq!(listed("Metric Value", 6), [0, 1]);
        assert!(listed_columns(&[], 6).is_empty());
    }

    #[test]
    fn test_should_share_the_width_by_the_longest_text() {
        let long = "select ".repeat(50);
        let sessions = report(&["ID", "USER", "INFO"], &["5", "event_scheduler", &long]);
        assert_eq!(shares(&sessions, &[0], &[0, 1, 2]), [8., 20., 40.]);
        // Without rows only the names count.
        assert_eq!(shares(&sessions, &[], &[0, 2]), [8., 8.]);
        let locks = report(&["trx_mysql_thread_id"], &[&long]);
        assert_eq!(shares(&locks, &[0], &[0]), [24.]);
    }
}

//! Explore a bounded sample by field. Narrow docks use a field chooser
//! so the distribution chart and statistics keep their full width.
use data::{Picker, bar, ratio};
use dbtools::{
    decimal,
    profile::{ColumnStats, Summary, summarize},
};
use gpui_kit::component::Selectable as _;

use super::*;
use crate::i18n::{count_text, tf, tr};

#[derive(Default)]
pub(super) struct Profile {
    pub report: Option<Summary>,
    picker: Picker,
    index: usize,
    frequency: bool,
}

fn stat(title: &str, value: String) -> Div {
    column()
        .flex_1()
        .gap_1()
        .child(caption(title.to_owned()))
        .child(
            div()
                .truncate()
                .text_size(px(16.))
                .font_semibold()
                .child(value),
        )
}

/// The numbers of a column. Text lengths say nothing about a column of dates.
fn statistics(c: &ColumnStats, rows: usize, slim: bool) -> Div {
    let line = || row().pt_2().gap_3();
    let body = column().gap_2().child(
        line()
            .child(stat(tr("非空行"), count_text(rows.saturating_sub(c.nulls))))
            .child(stat(tr("空值率"), ratio(c.nulls, rows)))
            .child(stat(tr("重复值"), count_text(c.duplicates)))
            .child(stat(tr("不同值"), count_text(c.distinct))),
    );
    if let Some(n) = &c.numeric {
        body.child(
            line()
                .child(stat(tr("最小值"), decimal(n.min)))
                .child(stat(tr("中位数"), decimal(n.median)))
                .child(stat(tr("平均值"), decimal(n.mean)))
                .child(stat(tr("最大值"), decimal(n.max))),
        )
        .child(
            line()
                .child(stat(tr("总和"), decimal(n.sum)))
                .child(stat(tr("标准差"), decimal(n.stddev)))
                .child(stat("Q1", decimal(n.q1)))
                .child(stat("Q3", decimal(n.q3))),
        )
    } else if let Some(dates) = &c.dates {
        // Up to the day in a narrow place, up to the second elsewhere.
        let room = if slim { 10 } else { 19 };
        let shown = |text: &str| text.chars().take(room).collect::<String>();
        body.child(
            line()
                .child(stat(tr("最早"), shown(&dates.earliest)))
                .child(stat(tr("最晚"), shown(&dates.latest)))
                .child(stat(tr("跨度（天）"), count_text(dates.days))),
        )
    } else if let Some(t) = &c.text {
        body.child(
            line()
                .child(stat(tr("最短长度"), count_text(t.min_len)))
                .child(stat(tr("平均长度"), format!("{:.1}", t.avg_len)))
                .child(stat(tr("最长长度"), count_text(t.max_len)))
                .child(stat(
                    tr("空白文本"),
                    count_text(t.whitespace_only.saturating_add(c.empty)),
                )),
        )
    } else {
        body
    }
}

impl Studio {
    pub(super) fn analyze(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let req = self.profile.picker.request(self);
        self.profile.report = None;
        self.run(
            tr("正在分析数据"),
            move |cancel| async move {
                let sample = req.load().await?;
                dbtools::check_cancel(&cancel)?;
                tokio::task::spawn_blocking(move || summarize(&sample, &cancel)).await?
            },
            |s, report, _| {
                s.profile.index = s.profile.index.min(report.columns.len().saturating_sub(1));
                s.profile.report = Some(report);
            },
            cx,
        )
    }

    pub(super) fn profile_body(&self, compact: bool, width: f32, cx: &Context<Self>) -> Div {
        let p = &self.profile;
        let slim = width
            < if self.place == host::Place::Tab {
                728.
            } else {
                878.
            };
        let controls = p
            .picker
            .controls(self, compact, slim, cx, |s, picker, cx| {
                s.profile.picker = picker;
                s.profile.index = 0;
                s.profile.frequency = false;
                s.analyze(cx);
            })
            .child(div().flex_1())
            .child(
                (if slim {
                    icon_btn("reload-profile", I::RefreshCw, tr("重新分析"))
                } else {
                    tool("reload-profile", I::RefreshCw, tr("重新分析"))
                })
                .disabled(self.busy.is_some())
                .on_click(cx.listener(|s, _, _, cx| s.analyze(cx))),
            );
        let root = column().flex_1().overflow_hidden().child(controls);
        let Some(report) = &p.report else {
            return root.child(blank(
                I::ScanLine,
                if self.busy.is_some() {
                    tr("正在统计字段")
                } else {
                    tr("请选择数据源")
                },
                tr("可分析数据表、视图或当前结果。"),
            ));
        };
        let Some(c) = report.columns.get(p.index) else {
            return root;
        };
        let mut detail = column().child(
            section()
                .child(
                    row()
                        .gap_2()
                        .when(!slim, |r| r.child(heading(I::ChartColumn, c.name.clone())))
                        .when(slim, |r| {
                            r.child(caption(tr("字段"))).child(choice(
                                "profile-field",
                                186.,
                                c.name.clone(),
                                report
                                    .columns
                                    .iter()
                                    .map(|field| field.name.clone())
                                    .collect(),
                                cx,
                                |s, index, _, cx| s.select_profile_column(index, cx),
                            ))
                        })
                        .child(div().flex_1())
                        .child(caption(if c.numeric.is_some() {
                            tr("数值")
                        } else if c.dates.is_some() {
                            tr("日期")
                        } else {
                            tr("分类")
                        })),
                )
                .child(statistics(c, report.rows, slim)),
        );
        let histogram = c.numeric.is_some() && !p.frequency;
        // Bars of one row each would only repeat that nothing repeats.
        let unique = !histogram && c.duplicates == 0 && c.distinct > 1;
        let mut chart = section().border_b_0().child(
            row()
                .gap_2()
                .child(heading(
                    I::ChartColumn,
                    if histogram {
                        tr("数值分布")
                    } else if unique {
                        tr("没有重复值，仅列出示例")
                    } else {
                        tr("最常见的值")
                    },
                ))
                .child(div().flex_1())
                .when(c.numeric.is_some(), |r| {
                    r.child(
                        tool(
                            "freq",
                            I::ArrowLeftRight,
                            if histogram {
                                tr("按频次")
                            } else {
                                tr("按区间")
                            },
                        )
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.profile.frequency = !s.profile.frequency;
                            cx.notify()
                        })),
                    )
                }),
        );
        let items = if let Some(n) = &c.numeric
            && histogram
        {
            n.histogram
                .iter()
                .map(|(low, high, count)| {
                    (
                        if low == high {
                            decimal(*low)
                        } else {
                            format!("{} – {}", decimal(*low), decimal(*high))
                        },
                        *count,
                    )
                })
                .collect::<Vec<_>>()
        } else {
            c.top.clone()
        };
        if items.is_empty() {
            chart = chart.child(caption(tr("没有非空值")));
        }
        let items = if unique {
            for (label, _) in items {
                let sample = cell(0., label).text_size(px(12.)).text_color(subtext());
                chart = chart.child(row().h(px(25.)).child(sample));
            }
            vec![]
        } else {
            items
        };
        let max = items.iter().map(|i| i.1).max().unwrap_or_default().max(1);
        for (label, n) in items {
            chart = chart.child(
                row()
                    .h(px(25.))
                    .gap_3()
                    .child(
                        cell(
                            if slim {
                                112.
                            } else if compact {
                                138.
                            } else {
                                185.
                            },
                            label,
                        )
                        .text_size(px(12.))
                        .text_color(subtext()),
                    )
                    .child(bar(
                        n as f32 / max as f32,
                        if histogram { accent() } else { info() },
                    ))
                    .child(cell(45., n.to_string()).text_right().font_medium())
                    .child(
                        cell(55., ratio(n, report.rows))
                            .text_right()
                            .text_color(muted())
                            .text_size(px(12.)),
                    ),
            );
        }
        detail = detail.child(chart);
        root.child(
            row()
                .flex_1()
                .overflow_hidden()
                .when(!slim, |r| r.child(self.profile_fields(report, compact, cx)))
                .child(
                    column()
                        .flex_1()
                        .h_full()
                        .overflow_hidden()
                        .child(scroll_body(detail)),
                ),
        )
        .child(
            footer()
                .child(footer_note(tf!(
                    "{} · {}{} 行 · 频率按全部样本行计算",
                    "{} · {}{} rows · frequency is computed over all sampled rows",
                    report.label,
                    if report.partial {
                        tr("仅读取前 ")
                    } else {
                        tr("共 ")
                    },
                    count_text(report.rows)
                )))
                .child(
                    (if slim {
                        icon_btn("save-profile-csv", I::FileSpreadsheet, tr("导出 CSV"))
                    } else {
                        tool("save-profile-csv", I::FileSpreadsheet, tr("导出 CSV"))
                    })
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(report) = &s.profile.report {
                            s.save_text("profile.csv", report.to_csv(), cx)
                        }
                    })),
                )
                .child(
                    (if slim {
                        icon_btn("save-profile", I::FileDown, tr("导出统计 JSON"))
                    } else {
                        tool("save-profile", I::FileDown, tr("导出统计 JSON"))
                    })
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(report) = &s.profile.report {
                            match serde_json::to_string_pretty(report) {
                                Ok(json) => s.save_text("profile.json", json, cx),
                                Err(e) => {
                                    s.error = Some(e.to_string());
                                    cx.notify()
                                }
                            }
                        }
                    })),
                ),
        )
    }

    fn select_profile_column(&mut self, index: usize, cx: &mut Context<Self>) {
        if self
            .profile
            .report
            .as_ref()
            .is_some_and(|r| index < r.columns.len())
        {
            self.profile.index = index;
            self.profile.frequency = false;
            cx.notify()
        }
    }

    fn profile_fields(&self, report: &Summary, compact: bool, cx: &Context<Self>) -> Div {
        let mut fields = column().p_1().gap_1();
        for (index, c) in report.columns.iter().enumerate() {
            let current = index == self.profile.index;
            let type_icon = if c.numeric.is_some() {
                I::Hash
            } else if c.dates.is_some() {
                I::CalendarDays
            } else {
                I::Type
            };
            let item = column()
                .w_full()
                .gap_1()
                .child(
                    row()
                        .gap_2()
                        .child(glyph(type_icon, 14.))
                        .child(cell(0., c.name.clone()).font_medium()),
                )
                .child(
                    row()
                        .gap_2()
                        .child(caption(tf!(
                            "{} 个不同值",
                            "Distinct: {}",
                            count_text(c.distinct)
                        )))
                        .child(div().flex_1())
                        .child(
                            caption(tf!("空值 {}", "Null {}", ratio(c.nulls, report.rows)))
                                .when(c.nulls > 0, |r| r.text_color(warning())),
                        ),
                );
            fields = fields.child(
                Button::new(SharedString::from(format!(
                    "profile-col-{}-{index}",
                    c.name
                )))
                .ghost()
                .small()
                .w_full()
                .h(rems(3.65))
                .px_2()
                .flex_shrink_0()
                .selected(current)
                .toggled(current)
                .accessibility_label(c.name.clone())
                .tooltip(c.name.clone())
                .when(current, |b| b.bg(selected()).text_color(accent()))
                .child(item)
                .on_click(cx.listener(move |s, _, _, cx| s.select_profile_column(index, cx))),
            );
        }
        column()
            .w(px(if compact { 198. } else { 238. }))
            .h_full()
            .bg(panel())
            .border_r_1()
            .border_color(line())
            .child(table_header().child(tf!("字段  {}", "Columns  {}", report.columns.len())))
            .child(side_list(fields, panel()))
    }
}

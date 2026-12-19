use data::{Picker, bar, ratio};
use dbtools::{
    decimal,
    profile::{Summary, summarize},
};

use super::*;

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

impl Studio {
    pub(super) fn analyze(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let req = self.profile.picker.request(self);
        self.profile.report = None;
        self.run(
            "正在分析数据",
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

    pub(super) fn profile_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let p = &self.profile;
        let controls = p
            .picker
            .controls(self, compact, cx, |s, picker, cx| {
                s.profile.picker = picker;
                s.profile.index = 0;
                s.profile.frequency = false;
                s.analyze(cx);
            })
            .child(div().flex_1())
            .child(
                tool("reload-profile", I::RefreshCw, "重新分析")
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, _, cx| s.analyze(cx))),
            );
        let root = column().flex_1().overflow_hidden().child(controls);
        let Some(report) = &p.report else {
            return root.child(blank(
                I::ScanLine,
                if self.busy.is_some() {
                    "正在统计字段"
                } else {
                    "请选择数据源"
                },
                "可分析数据表、视图或当前结果。",
            ));
        };
        let mut fields = column();
        for (index, c) in report.columns.iter().enumerate() {
            let current = index == p.index;
            fields = fields.child(
                column()
                    .id(("profile-col", index))
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(hairline())
                    .cursor_pointer()
                    .when(current, |r| r.bg(selected()).text_color(accent()))
                    .when(!current, |r| r.hover(|el| el.bg(hover())))
                    .child(
                        row()
                            .gap_2()
                            .child(glyph(
                                if c.numeric.is_some() {
                                    I::Sigma
                                } else {
                                    I::Type
                                },
                                14.,
                            ))
                            .child(cell(0., c.name.clone()).font_medium()),
                    )
                    .child(
                        row()
                            .gap_2()
                            .child(caption(format!("{} 个值", c.distinct)))
                            .child(div().flex_1())
                            .child(
                                caption(format!("空值 {}", ratio(c.nulls, report.rows)))
                                    .when(c.nulls > 0, |r| r.text_color(warning())),
                            ),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.profile.index = index;
                        s.profile.frequency = false;
                        cx.notify()
                    })),
            );
        }
        let Some(c) = report.columns.get(p.index) else {
            return root;
        };
        let mut detail = column().child(
            section()
                .child(
                    row()
                        .gap_2()
                        .child(heading(I::ChartColumn, c.name.clone()))
                        .child(div().flex_1())
                        .child(caption(if c.numeric.is_some() {
                            "数值"
                        } else {
                            "分类"
                        })),
                )
                .child(
                    row()
                        .pt_2()
                        .gap_3()
                        .child(stat("非空行", (report.rows - c.nulls).to_string()))
                        .child(stat("空值率", ratio(c.nulls, report.rows)))
                        .child(stat("空字符串", c.empty.to_string()))
                        .child(stat("不同值", c.distinct.to_string())),
                )
                .when_some(c.numeric.as_ref(), |body, n| {
                    body.child(
                        row()
                            .pt_2()
                            .gap_3()
                            .child(stat("最小值", decimal(n.min)))
                            .child(stat("中位数", decimal(n.median)))
                            .child(stat("平均值", decimal(n.mean)))
                            .child(stat("最大值", decimal(n.max))),
                    )
                }),
        );
        let histogram = c.numeric.is_some() && !p.frequency;
        let mut chart = section().border_b_0().child(
            row()
                .gap_2()
                .child(heading(
                    I::ChartColumn,
                    if histogram {
                        "数值分布"
                    } else {
                        "最常见的值"
                    },
                ))
                .child(div().flex_1())
                .when(c.numeric.is_some(), |r| {
                    r.child(
                        tool(
                            "freq",
                            I::ArrowLeftRight,
                            if histogram { "按频次" } else { "按区间" },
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
                .enumerate()
                .map(|(i, (low, high, count))| {
                    let end = if i + 1 == n.histogram.len() { "]" } else { ")" };
                    (
                        if low == high {
                            decimal(*low)
                        } else {
                            format!("[{}, {}{end}", decimal(*low), decimal(*high))
                        },
                        *count,
                    )
                })
                .collect::<Vec<_>>()
        } else {
            c.top.clone()
        };
        if items.is_empty() {
            chart = chart.child(caption("没有非空值"));
        }
        let max = items.iter().map(|i| i.1).max().unwrap_or_default().max(1);
        for (label, n) in items {
            chart = chart.child(
                row()
                    .h(px(25.))
                    .gap_3()
                    .child(
                        cell(if compact { 138. } else { 185. }, label)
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
                .child(
                    column()
                        .w(px(if compact { 198. } else { 238. }))
                        .h_full()
                        .bg(panel())
                        .border_r_1()
                        .border_color(line())
                        .child(table_header().child(format!("字段  {}", report.columns.len())))
                        .child(scroll_body(fields)),
                )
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
                .child(
                    caption(format!(
                        "{} · {}{} 行 · 频率按全部样本行计算",
                        report.label,
                        if report.partial {
                            "仅读取前 "
                        } else {
                            "共 "
                        },
                        report.rows
                    ))
                    .flex_1()
                    .truncate(),
                )
                .child(
                    tool("save-profile", I::FileDown, "导出统计 JSON").on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(report) = &s.profile.report {
                                match serde_json::to_string_pretty(report) {
                                    Ok(json) => s.save_text("profile.json", json, cx),
                                    Err(e) => {
                                        s.error = Some(e.to_string());
                                        cx.notify()
                                    }
                                }
                            }
                        },
                    )),
                ),
        )
    }
}

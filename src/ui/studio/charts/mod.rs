use data::Picker;
use dbtools::{
    Sample,
    charts::{Bucket, Graph, Kind, Metric, Order, Spec, board::Board},
    decimal,
    library::{Library, Snapshot},
};

use super::*;
mod board;
mod controls;
use controls::Controls;
mod plot;
pub(super) struct Charts {
    picker: Picker,
    sample: Option<Sample>,
    spec: Option<Spec>,
    graph: Option<Graph>,
    title: Entity<InputState>,
    filter: Entity<InputState>,
    edited: bool,
    data_only: bool,
    board: Option<Snapshot<Board>>,
    controls: Controls,
    page: usize,
    page_name: Entity<InputState>,
    adding: bool,
    zoom: Option<usize>,
    deleting: Option<usize>,
    presenting: bool,
    interval: u64,
    timer: Option<Task<()>>,
}
impl Charts {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let title = text_input("图表标题（可选）", "", w, cx);
        let filter = text_input("筛选分组值", "", w, cx);
        for input in [&filter, &title] {
            cx.subscribe(input, |s, _, e: &InputEvent, cx| match e {
                InputEvent::PressEnter { .. } if s.page == Page::Charts => s.draw_graph(cx),
                InputEvent::Change if s.page == Page::Charts => {
                    s.charts.edited = true;
                    cx.notify()
                }
                _ => {}
            })
            .detach();
        }
        Self {
            picker: Picker::default(),
            sample: None,
            spec: None,
            graph: None,
            filter,
            title,
            edited: false,
            data_only: false,
            board: None,
            controls: Controls::default(),
            page: 0,
            page_name: text_input("输入看板名称", "", w, cx),
            adding: false,
            zoom: None,
            deleting: None,
            presenting: false,
            interval: 0,
            timer: None,
        }
    }
}
impl Studio {
    pub(super) fn init_charts(&mut self, cx: &mut Context<Self>) {
        if self.charts.sample.is_none() {
            self.load_chart(cx)
        }
    }
    fn load_chart(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let req = self.charts.picker.request(self);
        let saved = self.charts.spec.take();
        let previous = self.charts.sample.take();
        self.charts.graph = None;
        self.charts.adding = false;
        self.run(
            "读取图表数据",
            move |cancel| async move {
                let sample = req.load().await?;
                dbtools::check_cancel(&cancel)?;
                anyhow::ensure!(!sample.set.columns.is_empty(), "数据源没有字段");
                let keep = previous.is_some_and(|s| {
                    s.label == sample.label
                        && s.set.columns.iter().map(|c| &c.name).eq(sample
                            .set
                            .columns
                            .iter()
                            .map(|c| &c.name))
                });
                let spec = saved
                    .filter(|_| keep)
                    .unwrap_or_else(|| Spec::suggest(&sample));
                Ok((spec, sample))
            },
            |s, (spec, sample), cx| {
                s.charts.spec = Some(spec);
                s.charts.sample = Some(sample);
                s.draw_graph(cx)
            },
            cx,
        )
    }
    fn draw_graph(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let table = self.charts.picker.table(self);
        let c = &mut self.charts;
        let (Some(sample), Some(spec)) = (c.sample.clone(), c.spec.as_mut()) else {
            return;
        };
        spec.filter = c.filter.read(cx).value().to_string();
        let spec = spec.clone();
        let title = c.title.read(cx).value().to_string();
        let limit = c.picker.cap();
        c.graph = None;
        c.edited = false;
        c.adding = false;
        self.run(
            "汇总分组",
            move |cancel| async move {
                let graph = tokio::task::spawn_blocking(move || {
                    spec.plot(&sample, (!table.is_empty()).then_some(table), limit, &title)
                })
                .await??;
                dbtools::check_cancel(&cancel)?;
                Ok(graph)
            },
            |s, g, _| s.charts.graph = Some(g),
            cx,
        )
    }
    fn update_graph(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Spec)) {
        if self.busy.is_some() {
            return;
        }
        if let Some(spec) = &mut self.charts.spec {
            edit(spec);
            self.draw_graph(cx);
        }
    }
    fn chart_controls(
        &self,
        spec: &Spec,
        sample: &Sample,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let c = &self.charts;
        let fields = sample
            .set
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>();
        let width = if compact { 130. } else { 175. };
        let by = toolbar()
            .h(px(46.))
            .child(choice(
                "chart-kind",
                110.,
                spec.kind.label(),
                Kind::labels(),
                cx,
                |s, i, _, cx| {
                    s.update_graph(cx, |p| {
                        p.kind = Kind::ALL[i];
                        if p.kind == Kind::Pareto {
                            p.order = Order::Desc
                        }
                    })
                },
            ))
            .child(caption("分组"))
            .child(choice(
                "chart-dim",
                width,
                fields[spec.group].clone(),
                fields.clone(),
                cx,
                |s, i, _, cx| {
                    s.update_graph(cx, |p| {
                        p.group = i;
                        p.bucket = Bucket::Category;
                    })
                },
            ))
            .child(choice(
                "chart-bucket",
                92.,
                spec.bucket.label(),
                Bucket::labels(),
                cx,
                |s, i, _, cx| {
                    s.update_graph(cx, |p| {
                        p.bucket = Bucket::ALL[i];
                        if p.bucket != Bucket::Category && p.kind != Kind::Pareto {
                            p.order = Order::Label
                        }
                    })
                },
            ))
            .when(!compact, |r| r.child(separator()).child(caption("指标")))
            .child(choice(
                "chart-agg",
                108.,
                spec.metric.label(),
                Metric::labels(),
                cx,
                |s, i, _, cx| s.update_graph(cx, |p| p.metric = Metric::ALL[i]),
            ))
            .when(spec.metric != Metric::Count, |r| {
                r.child(choice(
                    "chart-value",
                    width,
                    fields[spec.measure].clone(),
                    fields,
                    cx,
                    |s, i, _, cx| s.update_graph(cx, |p| p.measure = i),
                ))
            });
        const LIMITS: [usize; 7] = [3, 5, 10, 12, 20, 50, 100];
        let busy = self.busy.is_some();
        let sort = toolbar()
            .h(px(46.))
            .child(choice(
                "chart-order",
                110.,
                spec.order.label(),
                if spec.kind == Kind::Pareto {
                    Vec::new()
                } else {
                    Order::labels()
                },
                cx,
                |s, i, _, cx| s.update_graph(cx, |p| p.order = Order::ALL[i]),
            ))
            .child(choice(
                "chart-n",
                92.,
                format!("前 {} 组", spec.limit),
                LIMITS.iter().map(|n| format!("前 {n} 组")).collect(),
                cx,
                |s, i, _, cx| s.update_graph(cx, |p| p.limit = LIMITS[i]),
            ))
            .child(
                switch("chart-null", "忽略空组", spec.exclude_null).on_click(cx.listener(
                    |s, _, _, cx| s.update_graph(cx, |p| p.exclude_null = !p.exclude_null),
                )),
            )
            .child(
                div().flex_1().child(
                    Input::new(&c.filter)
                        .small()
                        .disabled(busy)
                        .aria_label("筛选分组值"),
                ),
            )
            .child(
                div().flex_1().child(
                    Input::new(&c.title)
                        .small()
                        .disabled(busy)
                        .aria_label("图表标题"),
                ),
            )
            .child(
                tool("update-chart", I::Check, "更新")
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| s.draw_graph(cx))),
            );
        column().flex_shrink_0().child(by).child(sort)
    }

    pub(super) fn charts_body(&self, compact: bool, height: f32, cx: &Context<Self>) -> Div {
        let c = &self.charts;
        let busy = self.busy.is_some();
        let controls = c
            .picker
            .controls(self, compact, cx, |s, pick, cx| {
                s.charts.picker = pick;
                s.load_chart(cx)
            })
            .child(div().flex_1())
            .child(
                switch("chart-data", "汇总表", c.data_only).on_click(cx.listener(|s, _, _, cx| {
                    s.charts.data_only = !s.charts.data_only;
                    cx.notify()
                })),
            )
            .child(
                tool("chart-refresh", I::RefreshCw, "重读")
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| s.load_chart(cx))),
            );
        let mut root = column().flex_1().overflow_hidden().child(controls);
        if let (Some(sample), Some(spec)) = (&c.sample, &c.spec) {
            root = root.child(self.chart_controls(spec, sample, compact, cx));
        }
        let Some(g) = &c.graph else {
            return root.child(blank(
                I::ChartColumn,
                if busy {
                    "正在绘制图表"
                } else {
                    "等待可用数据"
                },
                "请选择数据源、分组字段和统计方式。",
            ));
        };
        let mut body = column().pb_2();
        if !c.data_only && g.spec.kind != Kind::Table {
            body = body.child(
                column()
                    .p_4()
                    .flex_shrink_0()
                    .items_center()
                    .child(
                        row()
                            .w_full()
                            .gap_2()
                            .child(heading(I::ChartColumn, g.title.clone()).truncate())
                            .child(div().flex_1())
                            .child(caption(g.annotation()).truncate()),
                    )
                    .child(
                        div()
                            .w_full()
                            .max_w(px(((height - 306.) * 640. / 300.).clamp(390., 760.)))
                            .child(plot::plot(g)),
                    ),
            );
        }
        body = body.child(plot::data_table(g));
        let footer = if c.adding {
            self.add_chart_controls(compact, cx)
        } else {
            footer()
                .child(
                    tool("chart-svg", I::Download, "SVG")
                        .disabled(busy || c.edited)
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(g) = &s.charts.graph {
                                s.save_text("chart.svg", g.svg(), cx)
                            }
                        })),
                )
                .child(
                    tool("chart-csv", I::FileSpreadsheet, "CSV")
                        .disabled(busy || c.edited)
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(g) = &s.charts.graph {
                                s.chart_csv(g.csv(), cx)
                            }
                        })),
                )
                .child(div().flex_1())
                .child(caption(if c.edited {
                    "调整后请更新图表"
                } else if g.table.is_none() {
                    "当前结果保存为快照"
                } else {
                    "表数据可刷新"
                }))
                .child(
                    action_btn("add-chart", I::Plus, "加入看板")
                        .disabled(busy || c.edited)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.charts.adding = true;
                            s.init_dashboard(cx);
                            cx.notify()
                        })),
                )
        };
        root.child(scroll_body(body)).child(footer)
    }
    fn chart_csv(&mut self, data: anyhow::Result<String>, cx: &mut Context<Self>) {
        match data {
            Ok(data) => self.save_text("chart.csv", data, cx),
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify()
            }
        }
    }
}

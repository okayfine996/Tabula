use data::Picker;
use dbtools::{
    Sample,
    charts::{Bucket, Graph, Kind, Metric, Order, Origin, Spec, board::Board, scene::MATRIX_ROWS},
    library::{Library, Snapshot},
};

use super::*;
use crate::i18n::{by_locale, tr};
mod board;
mod controls;
use controls::Controls;
mod formula;
mod note;
mod options;
mod output;
use output::Output;
mod plot;
pub(in crate::ui) use plot::plot as chart_plot;
mod query;
mod slicer;
pub(super) struct Charts {
    picker: Picker,
    sample: Option<Sample>,
    /// The columns that the first chart is made for.
    started: Option<Sample>,
    spec: Option<Spec>,
    graph: Option<Graph>,
    title: Entity<InputState>,
    filter: Entity<InputState>,
    formula: Option<formula::Draft>,
    /// The open editor of the custom query.
    query: Option<query::Draft>,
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
        let title = text_input(tr("图表标题（可选）"), "", w, cx);
        let filter = text_input(tr("筛选分组值"), "", w, cx);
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
            started: None,
            spec: None,
            graph: None,
            filter,
            formula: None,
            query: None,
            title,
            edited: false,
            data_only: false,
            board: None,
            controls: Controls::default(),
            page: 0,
            page_name: text_input(tr("输入看板名称"), "", w, cx),
            adding: false,
            zoom: None,
            deleting: None,
            presenting: false,
            interval: 0,
            timer: None,
        }
    }

    /// Starts with a chart instead of a suggestion. The columns stand in for the rows until the
    /// query has run. If it returns other columns then, the tool makes a suggestion.
    pub(super) fn start_with(
        &mut self,
        chart: ChartQuery,
        w: &mut Window,
        cx: &mut Context<Studio>,
    ) {
        let columns = chart
            .fields
            .into_iter()
            .map(|name| crate::db::Column { name });
        let set = QueryResultSet {
            columns: columns.collect(),
            rows: Arc::default(),
            affected_rows: 0,
        };
        self.started = Some(Sample::new(tr("自定义查询").into(), set, 0));
        self.picker = Picker::query(chart.sql, 1_000);
        self.spec = Some(chart.spec);
        self.title
            .update(cx, |input, cx| input.set_value(chart.title, w, cx));
    }
}
#[cfg(test)]
impl Studio {
    pub(in crate::ui) fn drawn_chart(&self) -> Option<&Graph> {
        self.charts.graph.as_ref()
    }
}

impl Studio {
    pub(in crate::ui::studio) fn dismiss_chart_editor(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.page == Page::Charts && self.charts.formula.is_some() {
            self.leave_formula(w, cx);
            return true;
        }
        if self.page == Page::Charts && self.charts.query.is_some() {
            self.leave_chart_query(w, cx);
            return true;
        }
        if self.page == Page::Dashboard && self.charts.controls.note.is_some() {
            self.close_board_note(w, cx);
            return true;
        }
        false
    }

    pub(super) fn init_charts(&mut self, cx: &mut Context<Self>) {
        if self.charts.sample.is_none() {
            self.load_chart(cx)
        }
    }
    fn load_chart(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.charts.formula = None;
        let req = self.charts.picker.request(self);
        let saved = self.charts.spec.take();
        let previous = self.charts.sample.take().or(self.charts.started.take());
        self.charts.graph = None;
        self.charts.adding = false;
        self.run(
            tr("读取图表数据"),
            move |cancel| async move {
                let sample = req.load().await?;
                dbtools::check_cancel(&cancel)?;
                anyhow::ensure!(!sample.set.columns.is_empty(), tr("数据源没有字段"));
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
        let origin = self.charts.picker.origin(self);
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
            tr("汇总分组"),
            move |cancel| async move {
                let graph =
                    tokio::task::spawn_blocking(move || spec.plot(&sample, origin, limit, &title))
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
    pub(super) fn charts_body(&self, compact: bool, height: f32, cx: &Context<Self>) -> Div {
        let c = &self.charts;
        let busy = self.busy.is_some();
        let narrow = self.narrow_pane();
        let refresh = || {
            icon_btn("chart-refresh", I::RefreshCw, tr("重读"))
                .disabled(busy)
                .on_click(cx.listener(|s, _, _, cx| s.load_chart(cx)))
        };
        let controls = c
            .picker
            .controls(self, compact, compact, cx, |s, pick, cx| {
                s.charts.picker = pick;
                s.load_chart(cx)
            })
            .child(self.chart_query_button(compact, cx))
            .child(div().flex_1())
            // The formula and the table continue on a second line.
            .when(narrow, |bar| {
                bar.h_auto().py_2().flex_wrap().child(refresh())
            })
            .child(self.formula_button(compact, cx))
            .child(
                switch("chart-data", tr("汇总表"), c.data_only).on_click(cx.listener(
                    |s, _, _, cx| {
                        s.charts.data_only = !s.charts.data_only;
                        cx.notify()
                    },
                )),
            )
            .when(!narrow, |bar| bar.child(refresh()));
        let mut root = column()
            .flex_1()
            .overflow_hidden()
            .child(controls)
            .children(c.query.as_ref().map(|d| self.chart_query_editor(d, cx)));
        if let (Some(sample), Some(spec)) = (&c.sample, &c.spec) {
            root = if let Some(draft) = &c.formula {
                root.child(self.formula_controls(draft, spec, cx))
            } else {
                root.child(self.chart_controls(spec, sample, compact, cx))
            };
        }
        let Some(g) = &c.graph else {
            let (title, hint) = if busy {
                (tr("正在绘制图表"), tr("请选择数据源、分组字段和统计方式。"))
            } else if self.error.is_some() {
                (tr("无法绘制图表"), tr("请按上方提示调整字段或图表类型。"))
            } else {
                (tr("等待可用数据"), tr("请选择数据源、分组字段和统计方式。"))
            };
            return root.child(blank(I::ChartColumn, title, hint));
        };
        let mut body = column().pb_2();
        if !c.data_only && !matches!(g.spec.kind, Kind::Table | Kind::Pivot) {
            // Reserve the actual control rows, title and footer before sizing the canvas.
            let extra = if g.spec.kind.uses_series()
                || matches!(g.spec.kind, Kind::DualAxis | Kind::Candlestick)
            {
                44.
            } else {
                0.
            };
            // English pickers continue on a second line of both rows when the page is narrow.
            // In a narrow pane they do so in every language, and so does the first toolbar.
            let wrapped = if narrow {
                114.
            } else if compact {
                by_locale(0., 76.)
            } else {
                0.
            };
            let room = height - 308. - extra - wrapped;
            // The table below shows at least its header and one row, or the plot takes the space.
            let tallest = if room < 378. + 58. { room } else { 378. };
            let plot_height = tallest.max(170. - extra);
            // A heatmap prints a value in every row, so its rows stay taller than the text. The
            // page scrolls instead.
            let plot_height = if g.spec.kind == Kind::Matrix {
                plot_height.max(g.points.len().min(MATRIX_ROWS) as f32 * 19.5)
            } else {
                plot_height
            };
            body = body.child(
                column()
                    .p_4()
                    .flex_shrink_0()
                    .items_center()
                    .child(
                        row()
                            .w_full()
                            .gap_2()
                            .child(
                                heading(I::ChartColumn, g.title.clone())
                                    .flex_shrink_0()
                                    .max_w(relative(0.6))
                                    .truncate(),
                            )
                            .child(div().flex_1())
                            .child(caption(g.annotation()).truncate()),
                    )
                    .child(
                        row()
                            .w_full()
                            .max_w(rems(54.))
                            .justify_center()
                            .child(plot::plot(g, Some(plot_height))),
                    ),
            );
        }
        body = body.child(plot::data_table(g));
        let footer = if c.adding {
            self.add_chart_controls(compact, cx)
        } else {
            footer()
                .child(Output::Editor.menu(self, cx))
                .child(
                    footer_note(if c.edited {
                        tr("调整后请更新图表")
                    } else if g.live() {
                        tr("图表会从数据库刷新")
                    } else {
                        tr("当前结果保存为快照")
                    })
                    .text_right(),
                )
                .child(
                    action_btn("add-chart", I::Plus, tr("加入看板"))
                        .disabled(busy || c.edited || c.formula.is_some())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.charts.adding = true;
                            s.init_dashboard(cx);
                            cx.notify()
                        })),
                )
        };
        root.child(scroll_body(body)).child(footer)
    }
}

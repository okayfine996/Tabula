//! The chart of a step.
use dbtools::agent::Chart;

use super::{
    super::{
        ai_parts::{caption_text, status},
        studio::{chart_plot, chart_table},
    },
    *,
};

const HEIGHT: f32 = 240.;

impl Agent {
    pub(super) fn chart(
        &self,
        id: usize,
        chart: &Chart,
        sql: Option<&str>,
        shows_data: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let graph = &chart.graph;
        // The chart tool reads the rows again with this query.
        let query =
            sql.filter(|sql| dbtools::single_query(&self.access.config().kind, sql).is_ok());
        let name = if shows_data {
            tr("显示图表")
        } else {
            tr("查看数据")
        };
        let body = if shows_data {
            div()
                .id(("agent-chart-data", id))
                .test_support()
                .max_h(rems(18.))
                .overflow_y_scroll()
                .child(chart_table(graph))
                .into_any_element()
        } else {
            div()
                .w_full()
                .max_w(rems(44.))
                .child(chart_plot(graph, Some(HEIGHT)))
                .into_any_element()
        };
        let open = query.map(|sql| {
            let ask = (sql.to_owned(), graph.spec.clone(), graph.title.clone());
            let fields = graph.fields.clone();
            tool(
                ("agent-chart-open", id),
                I::ChartColumn,
                tr("在图表工具中打开"),
            )
            .on_click(cx.listener(move |_, _, _, cx| {
                let (sql, spec, title) = ask.clone();
                cx.emit(Ask::OpenChart(ChartQuery {
                    sql,
                    spec,
                    title,
                    fields: fields.clone(),
                }));
            }))
        });
        column()
            .id(("agent-chart", id))
            .test_support()
            .role(Role::Group)
            .aria_label(tf!("图表：{}", "Chart: {}", graph.title))
            .gap_2()
            .my_1()
            .p_3()
            .rounded(px(8.))
            .border_1()
            .border_color(line())
            .child(div().font_medium().child(graph.title.clone()))
            .child(body)
            .child(caption_text("agent-chart-note", graph.annotation()))
            .when(chart.partial, |card| {
                card.child(status(
                    "agent-chart-partial",
                    I::TriangleAlert,
                    warning(),
                    tf!(
                        "只用了前 {} 行，还有更多行没有画出",
                        "Only the first {} rows are in this chart. There are more",
                        graph.used
                    ),
                ))
            })
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        tool(("agent-chart-table", id), I::Table2, name).on_click(cx.listener(
                            move |s, _, _, cx| {
                                s.toggle_chart_data(id, cx);
                            },
                        )),
                    )
                    .children(open),
            )
            .into_any_element()
    }
}

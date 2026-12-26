//! The chart of a step.
use dbtools::agent::Chart;

use super::{
    super::{
        ai_parts::{caption_text, status},
        studio::chart_plot,
    },
    *,
};

const HEIGHT: f32 = 240.;

/// The rows as the database wrote them. The numbers in the drawing are rounded.
fn table(id: usize, chart: &Chart) -> Div {
    const LINE: f32 = 1.75;
    let line = |cells: &[String]| {
        let cells = cells.iter().map(|cell| {
            div()
                .flex_1()
                .min_w_0()
                .px_2()
                .truncate()
                .child(cell.clone())
        });
        row()
            .w_full()
            .h(rems(LINE))
            .border_b_1()
            .border_color(hairline())
            .text_size(px(12.))
            .children(cells)
    };
    let rows = Arc::new(chart.rows.clone());
    let shown = u16::try_from(rows.len().min(10)).unwrap_or_default();
    let list = uniform_list(("agent-chart-rows", id), rows.len(), move |range, _, _| {
        let rows = rows.get(range).unwrap_or_default();
        rows.iter().map(|cells| line(cells)).collect::<Vec<_>>()
    });
    column()
        .w_full()
        .child(line(&chart.columns).font_medium().bg(panel()))
        .child(list.h(rems(LINE * f32::from(shown))))
}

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
                .child(table(id, chart))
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
                        chart.rows.len()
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

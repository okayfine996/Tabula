//! Preserve driver result indices for copy and export. Only responses with
//! columns get grids. All responses remain accessible in the batch report.
use results::result_switch;

use super::*;
use crate::{
    db::sql_tools::without_leading_comments,
    i18n::{count_text, tf, tr},
};

struct Step {
    preview: SharedString,
    table: Option<usize>,
    rows: u64,
}

pub(super) struct BatchReport {
    steps: Vec<Step>,
    tables: Vec<usize>,
    summary: SharedString,
    scroll: UniformListScrollHandle,
}

fn preview(sql: &str) -> String {
    let mut chars = without_leading_comments(sql).chars();
    let mut label = chars
        .by_ref()
        .take(160)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>();
    if chars.next().is_some() {
        label.push('…');
    }
    label
}

impl BatchReport {
    pub(super) fn new(statements: &[String], results: &[QueryResultSet]) -> Option<Self> {
        if results.len() < 2 {
            return None;
        }
        // Stored procedures can return several responses per statement.
        // Do not associate records with the wrong SQL in that case.
        let matched = statements.len() == results.len();
        let mut tables = Vec::new();
        let mut affected = 0u64;
        let mut returned = 0u64;
        let mut steps = Vec::with_capacity(results.len());
        for (i, result) in results.iter().enumerate() {
            let rows = result.reported_rows();
            let table = if result.columns.is_empty() {
                affected += rows;
                None
            } else {
                returned += rows;
                tables.push(i);
                Some(tables.len())
            };
            steps.push(Step {
                preview: if matched {
                    preview(&statements[i]).into()
                } else {
                    tf!("返回项 {}", "Returned item {}", i + 1).into()
                },
                table,
                rows,
            });
        }
        let mut summary = if matched {
            tf!("已执行 {} 条语句", "Statements run: {}", steps.len())
        } else {
            tf!("已接收 {} 项结果", "Received {} results", steps.len())
        };
        if !tables.is_empty() {
            summary.push_str(&tf!(
                " · 返回 {} 行",
                " · {} rows returned",
                count_text(returned)
            ));
        }
        if tables.len() < steps.len() {
            summary.push_str(&tf!(
                " · 影响 {} 行",
                " · {} rows affected",
                count_text(affected)
            ));
        }
        Some(Self {
            steps,
            tables,
            summary: summary.into(),
            scroll: UniformListScrollHandle::new(),
        })
    }

    pub(super) fn first_table(&self) -> Option<usize> {
        self.tables.first().copied()
    }

    pub(super) fn switches(
        &self,
        selected_index: usize,
        messages: bool,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Div {
        let count = self.tables.len();
        let current = self
            .tables
            .binary_search(&selected_index)
            .unwrap_or_default();
        let condensed = count > 1 && width < 364. + count as f32 * 144.;
        let arrows = condensed && width >= 342.;
        let compact = width < 468.;
        let mut tabs = row().h_full().flex_1().gap_1().overflow_hidden();
        if arrows {
            tabs = tabs.child(
                icon_btn("previous-result", I::ChevronLeft, tr("上一个结果"))
                    .disabled(current == 0)
                    .when(current > 0, |b| {
                        let index = self.tables[current - 1];
                        b.on_click(cx.listener(move |s, _, _, cx| s.select_result(index, cx)))
                    }),
            );
        }
        let visible = if condensed {
            current..current + 1
        } else {
            0..count
        };
        for number in visible {
            let index = self.tables[number];
            let title = if compact && condensed {
                format!("{}/{}", number + 1, count)
            } else if condensed {
                tf!("结果 {} / {count}", "Result {} / {count}", number + 1)
            } else if count > 1 {
                tf!("结果 {}", "Result {}", number + 1)
            } else {
                tr("结果").into()
            };
            let active = !messages && selected_index == index;
            if compact {
                tabs = tabs.child(
                    result_switch(("result", index), active, I::Table2, title, window, cx)
                        .on_click(cx.listener(move |s, _, _, cx| s.select_result(index, cx))),
                );
            } else {
                tabs = tabs.child(Workspace::result_tab(
                    index,
                    title,
                    self.steps[index].rows,
                    active,
                    window,
                    cx,
                ));
            }
        }
        if arrows {
            tabs = tabs.child(
                icon_btn("next-result", I::ChevronRight, tr("下一个结果"))
                    .disabled(current + 1 >= count)
                    .when_some(self.tables.get(current + 1).copied(), |b, index| {
                        b.on_click(cx.listener(move |s, _, _, cx| s.select_result(index, cx)))
                    }),
            );
        }
        if compact && count > 0 {
            tabs.child(
                switched(
                    icon_btn("batch-report", I::ListChecks, tr("执行记录")),
                    messages,
                )
                .on_click(cx.listener(|s, _, _, cx| s.open_messages(cx))),
            )
        } else {
            tabs.child(
                result_switch(
                    "batch-report",
                    messages,
                    I::ListChecks,
                    tr("执行记录"),
                    window,
                    cx,
                )
                .on_click(cx.listener(|s, _, _, cx| s.open_messages(cx))),
            )
        }
    }

    pub(super) fn render(self: &Rc<Self>, cx: &mut Context<Workspace>) -> Div {
        let batch = self.clone();
        let owner = cx.entity();
        let list = uniform_list("batch-steps", self.steps.len(), move |range, _, _| {
            range
                .map(|index| {
                    let step = &batch.steps[index];
                    let owner = owner.clone();
                    row()
                        .id(("batch-line", index))
                        .w_full()
                        .h(px(32.))
                        .px_3()
                        .gap(px(12.))
                        .text_size(px(12.))
                        .border_b_1()
                        .border_color(line())
                        .child(
                            div()
                                .w(px(42.))
                                .text_right()
                                .flex_shrink_0()
                                .text_color(muted())
                                .child((index + 1).to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono_font())
                                .text_color(subtext())
                                .child(step.preview.clone()),
                        )
                        .when_some(step.table, |r, n| {
                            r.cursor_pointer()
                                .map(pressable)
                                .hover(|s| s.bg(hover()))
                                .child(
                                    row()
                                        .gap_1()
                                        .flex_shrink_0()
                                        .text_color(accent())
                                        .child(glyph(I::Table2, 14.))
                                        .child(tf!(
                                            "结果 {n} · {} 行",
                                            "Result {n} · Rows: {}",
                                            count_text(step.rows)
                                        ))
                                        .child(glyph(I::ChevronRight, 14.)),
                                )
                                .on_click(move |_, _, app| {
                                    owner.update(app, |s, cx| s.select_result(index, cx))
                                })
                        })
                        .when(step.table.is_none(), |r| {
                            r.child(div().text_color(muted()).flex_shrink_0().child(tf!(
                                "影响 {} 行",
                                "Rows affected: {}",
                                count_text(step.rows)
                            )))
                        })
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.scroll)
        .size_full();
        column()
            .flex_1()
            .overflow_hidden()
            .child(
                row()
                    .h(px(36.))
                    .flex_shrink_0()
                    .px_4()
                    .gap_2()
                    .text_size(px(13.))
                    .bg(panel())
                    .border_b_1()
                    .border_color(line())
                    .child(glyph(I::CircleCheck, 16.).text_color(good()))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_color(ink())
                            .child(self.summary.clone()),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{BatchReport, DbValue, QueryResultSet, preview};
    use crate::db::Column;

    fn response(rows: u64, table: bool) -> QueryResultSet {
        QueryResultSet {
            columns: if table {
                vec![Column { name: "id".into() }]
            } else {
                vec![]
            },
            rows: if table {
                Arc::new(vec![vec![DbValue::Int(1)]; rows as usize])
            } else {
                Arc::default()
            },
            affected_rows: rows,
        }
    }

    #[test]
    fn only_row_sets_get_tabs_in_script_order_including_empty_selects() {
        let sql = [
            "BEGIN",
            "UPDATE t SET x=1",
            "SELECT id FROM t WHERE 0",
            "COMMIT",
            "SELECT id FROM t",
        ]
        .map(String::from);
        let results = [
            response(0, false),
            response(2, false),
            response(0, true),
            response(0, false),
            response(4, true),
        ];
        let batch = BatchReport::new(&sql, &results).unwrap();
        assert_eq!(batch.tables, [2, 4]);
        assert_eq!(batch.first_table(), Some(2));
        assert_eq!(batch.steps[4].table, Some(2));
        assert_eq!(&*batch.summary, "已执行 5 条语句 · 返回 4 行 · 影响 2 行");
        assert!(BatchReport::new(&sql[..1], &results[..1]).is_none());
    }

    #[test]
    fn hundreds_of_ddl_responses_need_only_the_report() {
        let sql = vec!["CREATE TABLE t(x)".to_owned(); 500];
        let results = vec![response(0, false); 500];
        let batch = BatchReport::new(&sql, &results).unwrap();
        assert_eq!(batch.steps.len(), 500);
        assert_eq!(batch.first_table(), None);
        assert_eq!(&*batch.steps[499].preview, "CREATE TABLE t(x)");
        let unmatched = BatchReport::new(&sql[..1], &results[..2]).unwrap();
        assert_eq!(&*unmatched.steps[1].preview, "返回项 2");
        assert_eq!(preview("\nSELECT\tid\nFROM t"), "SELECT id FROM t");
        assert_eq!(preview("-- Note\n/* more */ SELECT 1"), "SELECT 1");
        assert_eq!(preview("/*+ hint */ SELECT 1"), "/*+ hint */ SELECT 1");
        assert_eq!(preview("SELECT 1 -- end"), "SELECT 1 -- end");
        assert_eq!(preview("-- only a note"), "-- only a note");
        assert_eq!(preview(&"表".repeat(161)).chars().last(), Some('…'));
    }
}

//! A custom query as the data source of a chart.
use gpui_kit::component::Selectable as _;

use super::*;
use crate::i18n::tr;

pub(super) struct Draft {
    input: Entity<TextareaState>,
    previous: Option<FocusHandle>,
}

impl Studio {
    fn edit_chart_query(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if self.charts.query.is_some() {
            self.leave_chart_query(w, cx);
            return;
        }
        let text = self.charts.picker.sql().unwrap_or_default().to_owned();
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .placeholder("SELECT city, SUM(amount) FROM orders GROUP BY city")
                .default_value(text)
        });
        let previous = w.focused(cx);
        w.focus(input.read(cx).presentation().focus_handle(), cx);
        self.charts.query = Some(Draft { input, previous });
        self.charts.adding = false;
        self.error = None;
        cx.notify();
    }

    pub(super) fn leave_chart_query(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.charts.query.take() {
            w.focus(draft.previous.as_ref().unwrap_or(&self.focus), cx);
            self.error = None;
            cx.notify();
        }
    }

    fn apply_chart_query(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.charts.query.as_ref().filter(|_| self.busy.is_none()) else {
            return;
        };
        let sql = draft.input.read(cx).value().to_string();
        match dbtools::single_query(self.kind(), &sql) {
            Ok(sql) => {
                self.charts.picker = Picker::query(sql, self.charts.picker.cap());
                self.leave_chart_query(w, cx);
                self.load_chart(cx);
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
            }
        }
    }

    pub(super) fn chart_query_button(&self, compact: bool, cx: &Context<Self>) -> Button {
        let active = self.charts.query.is_some() || self.charts.picker.sql().is_some();
        Button::new("chart-query")
            .small()
            .ghost()
            .toggled(active)
            .selected(active)
            .label(if compact {
                "SQL"
            } else {
                tr("自定义查询")
            })
            .accessibility_label(tr("编辑图表的自定义查询"))
            .when(active, |b| b.text_color(accent()).bg(selected()))
            .tooltip(tr("用一条 SELECT 作为数据源，刷新看板时会重新执行"))
            .disabled(self.busy.is_some())
            .on_click(cx.listener(|s, _, w, cx| s.edit_chart_query(w, cx)))
    }

    pub(super) fn chart_query_editor(&self, draft: &Draft, cx: &Context<Self>) -> Div {
        let busy = self.busy.is_some();
        column()
            .flex_shrink_0()
            .border_b_1()
            .border_color(line())
            .px_4()
            .py_2()
            .gap_2()
            .child(
                Textarea::new(&draft.input)
                    .h(px(96.))
                    .font_family(mono_font())
                    .aria_label(tr("自定义查询")),
            )
            .child(
                row()
                    .gap_2()
                    .child(caption(tr("SQL 会随看板保存在本机。")).truncate())
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel-chart-query")
                            .small()
                            .ghost()
                            .label(tr("取消"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, w, cx| s.leave_chart_query(w, cx))),
                    )
                    .child(
                        action_btn("apply-chart-query", I::Play, tr("运行查询"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, w, cx| s.apply_chart_query(w, cx))),
                    ),
            )
    }
}

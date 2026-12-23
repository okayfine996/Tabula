//! Formula drafts are separate from the last successfully applied chart.
use gpui_kit::component::Selectable as _;

use super::*;
use crate::i18n::tr;

pub(super) struct Draft {
    input: Entity<InputState>,
    previous: Option<FocusHandle>,
}

impl Studio {
    pub(super) fn edit_formula(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if self.charts.formula.is_some() {
            self.leave_formula(w, cx);
            return;
        }
        let Some(spec) = &self.charts.spec else {
            return;
        };
        let input = text_input(
            tr("如 (amount - cost) / amount * 100"),
            &spec.formula,
            w,
            cx,
        );
        cx.subscribe_in(&input, w, |s, _, e, w, cx| {
            if s.page == Page::Charts && matches!(e, InputEvent::PressEnter { .. }) {
                s.apply_formula(false, w, cx);
            }
        })
        .detach();
        let previous = w.focused(cx);
        w.focus(input.read(cx).presentation().focus_handle(), cx);
        self.charts.formula = Some(Draft { input, previous });
        self.charts.adding = false;
        self.error = None;
        cx.notify();
    }

    pub(super) fn leave_formula(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.charts.formula.take() {
            w.focus(draft.previous.as_ref().unwrap_or(&self.focus), cx);
            self.error = None;
            cx.notify();
        }
    }

    fn apply_formula(&mut self, clear: bool, w: &mut Window, cx: &mut Context<Self>) {
        let c = &self.charts;
        let (Some(draft), Some(spec), Some(sample)) = (&c.formula, &c.spec, &c.sample) else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        let text = if clear {
            String::new()
        } else {
            draft.input.read(cx).value().trim().to_owned()
        };
        if !clear && text.is_empty() {
            self.error = Some(tr("请填写公式或选择「移除」").to_owned());
            cx.notify();
            return;
        }
        let fields = sample
            .set
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>();
        match spec.with_formula(text, &fields) {
            Ok(updated) => {
                self.leave_formula(w, cx);
                self.charts.spec = Some(updated);
                self.draw_graph(cx);
            }
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                w.focus(draft.input.read(cx).presentation().focus_handle(), cx);
                cx.notify();
            }
        }
    }

    pub(super) fn formula_button(&self, compact: bool, cx: &Context<Self>) -> Button {
        let c = &self.charts;
        let active =
            c.formula.is_some() || c.spec.as_ref().is_some_and(|spec| !spec.formula.is_empty());
        Button::new("chart-formula")
            .small()
            .ghost()
            .toggled(active)
            .selected(active)
            .label(if compact {
                "ƒx"
            } else {
                tr("ƒx  计算字段")
            })
            .accessibility_label(tr("编辑图表计算字段"))
            .when(active, |b| b.text_color(accent()).bg(selected()))
            .tooltip(
                c.spec
                    .as_ref()
                    .filter(|s| !s.formula.is_empty())
                    .map(|s| s.formula.clone())
                    .unwrap_or_else(|| tr("计算字段 · 按行计算后再汇总").to_owned()),
            )
            .disabled(
                self.busy.is_some() || c.spec.as_ref().is_none_or(|s| s.kind == Kind::Candlestick),
            )
            .on_click(cx.listener(|s, _, w, cx| s.edit_formula(w, cx)))
    }

    pub(super) fn formula_controls(&self, draft: &Draft, spec: &Spec, cx: &Context<Self>) -> Div {
        let busy = self.busy.is_some();
        column()
            .flex_shrink_0()
            .border_b_1()
            .border_color(line())
            .px_4()
            .py_2()
            .gap_1()
            .child(
                row()
                    .gap_2()
                    .child(caption(tr("计算字段")))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&draft.input)
                                .small()
                                .disabled(busy)
                                .aria_label(tr("计算公式")),
                        ),
                    )
                    .when(!spec.formula.is_empty(), |r| {
                        r.child(
                            tool("remove-formula", I::Trash, tr("移除"))
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, w, cx| s.apply_formula(true, w, cx))),
                        )
                    })
                    .child(
                        Button::new("cancel-formula")
                            .small()
                            .ghost()
                            .label(tr("取消"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, w, cx| s.leave_formula(w, cx))),
                    )
                    .child(
                        action_btn("apply-formula", I::Check, tr("应用"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, w, cx| s.apply_formula(false, w, cx))),
                    ),
            )
            .child(
                caption(tr("每行先算再汇总 · 除以零视为 NULL · 支持 + - * / \
                            %、ABS、ROUND、COALESCE 和 NULLIF"))
                .truncate(),
            )
    }
}

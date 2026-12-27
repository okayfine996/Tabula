use super::*;
use crate::i18n::{by_locale, tr};

impl Studio {
    fn add_criterion(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let m = &mut self.mongo;
        let cond = Criterion {
            path: value(&m.path, cx).trim().into(),
            op: OPERATORS[m.op].0.into(),
            value: value(&m.arg, cx),
            text: m.text,
        };
        match cond.bson() {
            Ok(_) => {
                self.error = None;
                m.q.criteria.push(cond);
                m.path.update(cx, |i, cx| i.set_value("", w, cx));
                m.arg.update(cx, |i, cx| i.set_value("", w, cx));
            }
            Err(e) => self.error = Some(error_text(&e)),
        }
        cx.notify()
    }
    pub(super) fn find_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let m = &self.mongo;
        let q = &m.q;
        let mut conditions = section().gap_2().flex_shrink_0().child(
            row()
                .gap_2()
                .child(heading(I::ListFilter, tr("匹配条件")))
                .child(div().flex_1())
                .child(choice(
                    "mongo-and",
                    by_locale(130., 174.),
                    if q.any {
                        tr("满足任一条件")
                    } else {
                        tr("满足所有条件")
                    },
                    vec![tr("满足所有条件").into(), tr("满足任一条件").into()],
                    cx,
                    |s, i, _, _| s.mongo.q.any = i == 1,
                )),
        );
        for (i, cond) in q.criteria.iter().enumerate() {
            let op = OPERATORS
                .iter()
                .find(|(op, _)| *op == cond.op)
                .map_or("?", |v| v.1);
            conditions = conditions.child(
                row()
                    .gap_2()
                    .bg(panel())
                    .px_2()
                    .rounded_md()
                    .h(px(34.))
                    .child(cell(0., cond.path.clone()))
                    .child(cell(90., op))
                    .child(cell(
                        0.,
                        if cond.text {
                            format!("“{}”", cond.value)
                        } else {
                            cond.value.clone()
                        },
                    ))
                    .child(
                        icon_btn(("del-filter", i), I::Trash, tr("移除条件")).on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.mongo.q.criteria.remove(i);
                                cx.notify()
                            }),
                        ),
                    ),
            );
        }
        let arg = value(&m.path, cx);
        // Both inputs have to show what is typed, so in a narrow pane the value goes below.
        let input_width = if self.narrow_pane() { 150. } else { 0. };
        conditions = conditions
            .child(
                row()
                    .gap_2()
                    .when(self.narrow_pane(), |line| line.flex_wrap())
                    .child(field(&m.path, tr("字段路径"), 0.).min_w(px(input_width)))
                    .child(choice(
                        "mongo-operator",
                        if compact { 101. } else { 118. },
                        tr(OPERATORS[m.op].1),
                        OPERATORS.iter().map(|op| tr(op.1).into()).collect(),
                        cx,
                        |s, i, _, _| {
                            s.mongo.op = i;
                            match OPERATORS[i].0 {
                                "$in" | "$nin" | "$exists" | "$size" | "$all" | "$gt" | "$gte"
                                | "$lt" | "$lte" => s.mongo.text = false,
                                "$regex" | "$type" => s.mongo.text = true,
                                _ => (),
                            }
                        },
                    ))
                    .child(choice(
                        "mongo-type",
                        88.,
                        if m.text { tr("文本") } else { "JSON" },
                        vec![tr("文本").into(), "JSON".into()],
                        cx,
                        |s, i, _, _| s.mongo.text = i == 0,
                    ))
                    .child(field(&m.arg, tr("比较值"), 0.).min_w(px(input_width)))
                    .child(
                        tool("add-condition", I::Plus, tr("添加"))
                            .disabled(arg.trim().is_empty())
                            .on_click(cx.listener(|s, _, w, cx| s.add_criterion(w, cx))),
                    ),
            )
            .child(caption(if m.text {
                tr("文本按原样匹配。数字、数组、布尔或 ObjectId 可切换到 JSON。")
            } else {
                tr(r#"输入 JSON 值，如 120、true、["杭州","南京"] 或 {"$oid":"…"}。"#)
            }));
        let mut advanced = section()
            .gap_3()
            .flex_shrink_0()
            .child(heading(I::Braces, tr("查询选项")));
        for (label, input, hint) in [
            (tr("筛选"), &m.filter, "filter"),
            (by_locale(tr("字段"), "Fields"), &m.fields, "projection"),
            (tr("排序"), &m.sort, "sort"),
        ] {
            advanced = advanced.child(
                row()
                    .gap_2()
                    .child(cell(44., label))
                    .child(field(input, label, 0.))
                    .child(cell(78., hint).text_xs().text_color(muted())),
            )
        }
        scroll_body(column().child(conditions).child(advanced))
    }
}

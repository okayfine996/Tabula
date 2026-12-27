use dbtools::synthesis::{self as engine, Rule, Setting};

use super::*;
use crate::i18n::{tf, tr};

pub(super) struct Synthesis {
    schema: Option<TableSchema>,
    fields: Vec<Setting>,
    args: Vec<Entity<InputState>>,
    mask: bool,
    overwrite: bool,
    count: Entity<InputState>,
    seed: Entity<InputState>,
    name: Entity<InputState>,
}
impl Synthesis {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            schema: None,
            fields: vec![],
            args: vec![],
            mask: false,
            overwrite: false,
            count: text_input(tr("行数"), "100", w, cx),
            seed: text_input(tr("种子"), "42", w, cx),
            name: text_input(tr("副本表名"), "", w, cx),
        }
    }
    fn reset(&mut self, kind: &DatabaseKind) {
        self.overwrite = false;
        self.args.clear();
        self.fields = self
            .schema
            .as_ref()
            .map(|s| engine::defaults(s, kind, self.mask))
            .unwrap_or_default()
    }
}

/// What a rule does with a column, in full under the pointer where the pane cuts it off.
fn explained(note: &str, room: f32, column: &str) -> AnyElement {
    let line = caption(note.to_owned()).flex_1().min_w_0().truncate();
    readable(line, ("rule-note", column.to_owned()), note, room)
}

impl Studio {
    pub(super) fn init_synthesis(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.synthesis.schema.is_some() {
            return;
        }
        let table = if self.views.contains(&self.table) || self.table.is_empty() {
            self.objects
                .iter()
                .find(|t| !self.views.contains(*t))
                .cloned()
                .unwrap_or_default()
        } else {
            self.table.clone()
        };
        if !table.is_empty() {
            self.load_synthesis(table, w, cx);
        }
    }
    fn load_synthesis(&mut self, table: String, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.synthesis
            .name
            .update(cx, |i, cx| i.set_value(format!("{table}_masked"), w, cx));
        let db = self.source();
        self.synthesis.schema = None;
        self.synthesis.fields.clear();
        self.synthesis.args.clear();
        self.run(
            tr("读取表结构"),
            move |token| async move {
                let schema = db.schema(&table).await?;
                dbtools::check_cancel(&token)?;
                Ok(schema)
            },
            |s, schema, _| {
                s.synthesis.schema = Some(schema);
                s.synthesis.reset(&s.active.config.kind);
            },
            cx,
        );
    }
    pub(super) fn ensure_rule_inputs(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let syn = &mut self.synthesis;
        if syn.args.len() != syn.fields.len() {
            syn.args = syn
                .fields
                .iter()
                .map(|field| text_input(field.rule.hint(), &field.arg, w, cx))
                .collect();
        }
    }
    fn build_synthesis(&mut self, cx: &mut Context<Self>) {
        let t = &self.synthesis;
        let Some(schema) = &t.schema else { return };
        let name = schema.name.clone();
        let mut fields = t.fields.clone();
        for (field, input) in fields.iter_mut().zip(&t.args) {
            field.arg = input.read(cx).value().to_string();
        }
        let target = self.active_destination();
        if t.mask {
            let new = (!t.overwrite).then(|| t.name.read(cx).value().trim().to_string());
            self.run(
                tr("正在准备脱敏预览"),
                move |token| async move { engine::mask(target, &name, fields, new, &token).await },
                |s, plan, _| s.review_plan(plan),
                cx,
            )
        } else {
            let (Ok(count), Ok(seed)) = (
                t.count.read(cx).value().trim().parse::<usize>(),
                t.seed.read(cx).value().trim().parse::<u64>(),
            ) else {
                self.error = Some(tr("请填写正整数行数和非负整数种子").into());
                cx.notify();
                return;
            };
            self.run(
                tr("正在生成数据"),
                move |token| async move {
                    engine::generate(target, &name, fields, count, seed, &token).await
                },
                |s, plan, _| s.review_plan(plan),
                cx,
            )
        }
    }
    pub(super) fn synthesis_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let t = &self.synthesis;
        let tables = self
            .objects
            .iter()
            .filter(|name| !self.views.contains(*name))
            .cloned()
            .collect::<Vec<_>>();
        let title = t
            .schema
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| tr("选择数据表").into());
        let mut bar = wrapping_toolbar()
            .child(choice(
                "data-generator-table",
                match (self.half_width(), compact) {
                    (true, _) => 140.,
                    (_, true) => 174.,
                    _ => 248.,
                },
                title,
                tables.clone(),
                cx,
                move |s, i, w, cx| s.load_synthesis(tables[i].clone(), w, cx),
            ))
            .child(separator());
        for (i, label) in [tr("生成测试数据"), tr("数据脱敏")].into_iter().enumerate() {
            let mask = i == 1;
            bar = bar.child(
                choice_chip(("generate-mode", i), mask == t.mask)
                    .child(label)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.busy.is_none() && s.synthesis.mask != mask {
                            s.synthesis.mask = mask;
                            s.synthesis.reset(&s.active.config.kind);
                            s.error = None;
                            s.message = None;
                            cx.notify()
                        }
                    })),
            );
        }
        bar = bar.child(div().flex_1()).child(
            compact_tool(
                "reset-rules",
                I::RotateCcw,
                tr("重置规则"),
                self.half_width(),
            )
            .disabled(self.busy.is_some())
            .on_click(cx.listener(|s, _, _, cx| {
                s.synthesis.reset(&s.active.config.kind);
                cx.notify()
            })),
        );
        let mut root = column().flex_1().overflow_hidden().child(bar);
        let Some(schema) = &t.schema else {
            return root.child(blank(
                I::Table2,
                tr("请选择数据表"),
                tr("将按字段类型推荐规则。"),
            ));
        };
        // The notes have at least this much room.
        let (field_w, rule_w, note_w, number_width) = if self.narrow_pane() {
            (110., 132., 100., 72.)
        } else if compact {
            (168., 172., 110., 108.)
        } else {
            (218., 172., 240., 108.)
        };
        if t.mask {
            root = root.child(
                section()
                    .child(
                        row()
                            .gap_3()
                            .child(
                                danger_switch("overwrite-mask", tr("直接覆盖原表"), t.overwrite)
                                    .ml_neg_2()
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        if s.busy.is_none() {
                                            s.synthesis.overwrite = !s.synthesis.overwrite;
                                            cx.notify()
                                        }
                                    })),
                            )
                            .when(!t.overwrite, |r| {
                                r.child(caption(tr("新表"))).child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .max_w(px(206.))
                                        .child(text_field(&t.name).aria_label(tr("脱敏副本表名"))),
                                )
                            })
                            .when(t.overwrite, |r| {
                                r.child(
                                    caption(tr("原值将被覆盖，请先做好备份。"))
                                        .flex_1()
                                        .min_w_0()
                                        .text_color(danger()),
                                )
                            }),
                    )
                    .child(caption(tr("请逐列复核规则，未选择的字段保留原数据。\
                                       随机代号只在本次处理的同一列内保持一致。"))),
            );
        } else {
            root = root.child(
                wrapping_toolbar()
                    .child(caption(tr("生成行数")))
                    .child(
                        div()
                            .w(px(number_width))
                            .child(text_field(&t.count).aria_label(tr("行数"))),
                    )
                    .child(caption(tr("随机种子")))
                    .child(
                        div()
                            .w(px(number_width))
                            .child(text_field(&t.seed).aria_label(tr("随机种子"))),
                    )
                    .child(caption(tr("最多 10,000 行"))),
            );
        }
        let options = Rule::options(t.mask);
        let labels = options
            .iter()
            .map(|r| r.label().to_owned())
            .collect::<Vec<_>>();
        let mut list = column();
        for (i, (setting, input)) in t.fields.iter().zip(&t.args).enumerate() {
            let col = &schema.columns[i];
            let locked = if t.mask {
                col.primary_key
                    || t.overwrite
                        && (import::is_non_importable_column(self.kind(), col)
                            || schema.foreign_keys.iter().any(|f| f.column == col.name))
            } else {
                import::is_non_importable_column(self.kind(), col)
            };
            let current = setting.rule;
            let note = match current {
                Rule::Next => tr("从现有最大值加一开始"),
                Rule::Reference => tr("从关联表的前 1,000 个键值中选择"),
                Rule::Omit => tr("由数据库填充"),
                Rule::Alias => tr("生成随机代号"),
                Rule::MaskedEmail | Rule::Email => tr("使用 example.invalid 域名"),
                Rule::Keep => tr("保留字段内容"),
                Rule::Edges => tr("保留首尾字符，中间替换为 ***"),
                Rule::Null => tr("写入数据库空值"),
                _ => "",
            };
            let mut r = table_row().h(px(54.)).child(
                column()
                    .w(px(field_w))
                    .flex_shrink_0()
                    .child(
                        row()
                            .gap_1()
                            .when(col.primary_key, |b| {
                                b.child(glyph(I::KeyRound, 13.).text_color(warning()))
                            })
                            .child(cell(0., col.name.clone()).font_medium()),
                    )
                    .child(caption(col.data_type.clone()).truncate()),
            );
            if locked {
                let note = if t.mask {
                    tr("保留主键、外键或系统字段")
                } else {
                    tr("由数据库生成")
                };
                r = r.child(explained(note, note_w + rule_w, &col.name));
            } else {
                r = r.child(choice(
                    ("rule", i),
                    rule_w,
                    current.label(),
                    labels.clone(),
                    cx,
                    move |s, j, w, cx| {
                        let rule = options[j];
                        s.synthesis.fields[i].rule = rule;
                        let initial = match rule {
                            Rule::Sequence => "1",
                            Rule::Decimal | Rule::Numbers => "1..100",
                            Rule::Choice => "A|B|C",
                            Rule::Word => "test-",
                            _ => "",
                        };
                        s.synthesis.args[i] = text_input(rule.hint(), initial, w, cx);
                    },
                ));
                if !current.hint().is_empty() {
                    r = r.child(div().flex_1().child(text_field(input).aria_label(tf!(
                        "{} 规则参数",
                        "{} rule parameters",
                        col.name
                    ))));
                } else {
                    r = r.child(explained(note, note_w, &col.name));
                }
            }
            list = list.child(r);
        }
        root.child(
            table_header()
                .child(cell(field_w, tr("字段")))
                .child(cell(rule_w, tr("规则")))
                .child(cell(0., tr("参数或说明"))),
        )
        .child(scroll_body(list))
        .child(
            footer()
                .child(footer_note(if t.mask {
                    tr("单表上限 50,000 行 · 预览后可导出副本数据")
                } else {
                    tr("先预览生成值，再选择导出或写入。")
                }))
                .child(
                    tool("job-synthesis", I::Clock, tr("加入批处理"))
                        .disabled(self.busy.is_some() || (t.mask && t.overwrite))
                        .on_click(cx.listener(|s, _, w, cx| {
                            let t = &s.synthesis;
                            let Some(schema) = &t.schema else { return };
                            let table = schema.name.clone();
                            let mut settings = t.fields.clone();
                            for (field, input) in settings.iter_mut().zip(&t.args) {
                                field.arg = input.read(cx).value().to_string();
                            }
                            let action = if t.mask {
                                dbtools::jobs::Action::Mask {
                                    table,
                                    settings,
                                    copy: t.name.read(cx).value().trim().into(),
                                }
                            } else {
                                let (Ok(count), Ok(seed)) = (
                                    t.count.read(cx).value().trim().parse(),
                                    t.seed.read(cx).value().trim().parse(),
                                ) else {
                                    s.error = Some(tr("请核对行数与随机种子").into());
                                    cx.notify();
                                    return;
                                };
                                dbtools::jobs::Action::Generate {
                                    table,
                                    settings,
                                    count,
                                    seed,
                                }
                            };
                            s.add_job_action(action, w, cx)
                        })),
                )
                .child(
                    action_btn("plan-generate", I::ListChecks, tr("生成预览"))
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|s, _, _, cx| s.build_synthesis(cx))),
                ),
        )
    }
}

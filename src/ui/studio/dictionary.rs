use dbtools::dictionary::{Dictionary as Snapshot, attributes, related};

use super::*;

pub(super) struct Dictionary {
    pub report: Option<Snapshot>,
    filter: Entity<InputState>,
    index: usize,
    ddl: bool,
    failures: bool,
}

impl Dictionary {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            report: None,
            filter: text_input("筛选表或字段", "", w, cx),
            index: 0,
            ddl: false,
            failures: false,
        }
    }
}

impl Studio {
    pub(super) fn load_dictionary(&mut self, cx: &mut Context<Self>) {
        let source = self.source();
        let label = format!(
            "{} / {}",
            self.active.config.name,
            database_name(&self.active.config)
        );
        let table = self.table.clone();
        self.run(
            "正在读取数据字典",
            move |cancel| async move {
                let mut names = source.driver.list_tables(&source.namespace).await?;
                let views: BTreeSet<_> = source
                    .driver
                    .list_views(&source.namespace)
                    .await?
                    .into_iter()
                    .collect();
                names.extend(views.iter().cloned());
                names.sort();
                names.dedup();
                Snapshot::load(&source, label, names, views, &cancel).await
            },
            move |s, d, _| {
                s.dictionary.index = d
                    .objects
                    .iter()
                    .position(|o| o.name == table)
                    .unwrap_or_default();
                s.dictionary.failures = d.objects.is_empty() && !d.failures.is_empty();
                s.dictionary.report = Some(d);
            },
            cx,
        )
    }

    fn export_dictionary(&mut self, format: usize, cx: &mut Context<Self>) {
        let Some(dict) = &self.dictionary.report else {
            return;
        };
        let (file, text) = match format {
            0 => ("dictionary.html", dict.to_html()),
            1 => ("dictionary.md", dict.markdown()),
            _ => match serde_json::to_string_pretty(dict) {
                Ok(text) => ("dictionary.json", text),
                Err(e) => {
                    self.error = Some(e.to_string());
                    cx.notify();
                    return;
                }
            },
        };
        self.save_text(file, text, cx)
    }

    fn dictionary_object(
        &self,
        schema: &TableSchema,
        view: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let ddl = schema.ddl.clone();
        let mut content = column().child(
            toolbar()
                .child(glyph(if view { I::Eye } else { I::Table2 }, 16.).text_color(accent()))
                .child(cell(0., schema.name.clone()).font_semibold())
                .child(caption(format!("{} 个字段", schema.columns.len())))
                .child(
                    switch("dict-ddl", "定义", self.dictionary.ddl).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.dictionary.ddl = !s.dictionary.ddl;
                            cx.notify()
                        },
                    )),
                )
                .child(
                    icon_btn("dict-copy", I::Copy, "复制定义")
                        .disabled(ddl.is_empty())
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(ddl.clone().into())
                        })),
                ),
        );
        if self.dictionary.ddl {
            return content.child(
                div()
                    .p_4()
                    .text_size(px(12.))
                    .font_family(mono_font())
                    .child(schema.ddl.clone()),
            );
        }
        let name_width = if compact { 134. } else { 174. };
        let type_width = if compact { 110. } else { 150. };
        content = content.child(
            table_header()
                .child(cell(name_width, "字段"))
                .child(cell(type_width, "类型"))
                .child(cell(0., "约束 / 默认值 / 引用")),
        );
        for c in &schema.columns {
            let mut tags = vec![attributes(c)];
            if let Some(value) = &c.default_value {
                tags.push(format!("默认 {value}"));
            }
            let fk = related(schema, &c.name);
            if !fk.is_empty() {
                tags.push(format!("→ {fk}"));
            }
            if let Some(comment) = &c.comment {
                tags.push(comment.clone());
            }
            let label = tags
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            content = content.child(
                row()
                    .min_h(px(40.))
                    .px_4()
                    .py_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(hairline())
                    .child(
                        div()
                            .w(px(name_width))
                            .flex_shrink_0()
                            .font_medium()
                            .when(c.primary_key, |c| c.text_color(accent()))
                            .child(c.name.clone()),
                    )
                    .child(
                        div()
                            .w(px(type_width))
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .text_color(info())
                            .child(c.data_type.clone()),
                    )
                    .child(caption(label).flex_1()),
            );
        }
        if !schema.indexes.is_empty() {
            let mut section = section().child(heading(I::ListTree, "索引"));
            for ix in &schema.indexes {
                section = section.child(
                    row()
                        .gap_2()
                        .child(cell(name_width, ix.name.clone()).font_medium())
                        .child(
                            caption(format!(
                                "{}{}  ({})",
                                if ix.unique { "唯一 · " } else { "" },
                                ix.index_type,
                                ix.columns.join(", ")
                            ))
                            .flex_1(),
                        ),
                );
            }
            content = content.child(section)
        }
        if !schema.foreign_keys.is_empty() {
            let mut section = section().child(heading(I::GitMerge, "外键关系"));
            for (j, fk) in schema.foreign_keys.iter().enumerate() {
                let target = fk.referenced_table.clone();
                let link = self.dictionary.report.as_ref().and_then(|d| {
                    d.objects.iter().position(|o| {
                        o.name == target
                            && fk
                                .referenced_schema
                                .as_ref()
                                .is_none_or(|ns| ns == &d.namespace)
                    })
                });
                section = section.child(
                    row()
                        .gap_2()
                        .child(div().flex_1().child(format!(
                            "{}  →  {}.{}",
                            fk.column, target, fk.referenced_column
                        )))
                        .when(!compact, |r| {
                            r.child(caption(format!(
                                "更新 {} · 删除 {}",
                                fk.on_update, fk.on_delete
                            )))
                        })
                        .when_some(link, |r, i| {
                            r.child(
                                icon_btn(("dict-related", j), I::ArrowRight, "查看引用表")
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.dictionary.index = i;
                                        cx.notify()
                                    })),
                            )
                        }),
                );
            }
            content = content.child(section)
        }
        content
    }

    pub(super) fn dictionary_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let d = &self.dictionary;
        let Some(dict) = &d.report else {
            return if self.busy.is_some() {
                blank(
                    I::BookOpen,
                    "正在读取数据字典",
                    "包括字段、索引、外键和对象定义",
                )
            } else {
                blank(
                    I::BookOpen,
                    "生成数据字典",
                    "读取当前数据库中表与视图的结构。",
                )
                .child(
                    action_btn("load-dict", I::BookOpen, "生成字典")
                        .on_click(cx.listener(|s, _, _, cx| s.load_dictionary(cx))),
                )
            };
        };
        let filter = d.filter.read(cx).value().trim().to_lowercase();
        let mut list = column().p_2().gap(px(2.));
        let mut first = None;
        let mut current = None;
        for (i, o) in dict.objects.iter().enumerate() {
            if !filter.is_empty()
                && !o.name.to_lowercase().contains(&filter)
                && !o
                    .columns
                    .iter()
                    .any(|c| c.name.to_lowercase().contains(&filter))
            {
                continue;
            }
            first.get_or_insert(i);
            if d.index == i {
                current = Some(i);
            }
        }
        let selected_index = current.or(first);
        for (i, o) in dict.objects.iter().enumerate() {
            if !filter.is_empty()
                && !o.name.to_lowercase().contains(&filter)
                && !o
                    .columns
                    .iter()
                    .any(|c| c.name.to_lowercase().contains(&filter))
            {
                continue;
            }
            list = list.child(
                chip(("dict-object", i))
                    .w_full()
                    .h(px(31.))
                    .when(Some(i) == selected_index && !d.failures, |r| {
                        r.bg(selected()).text_color(accent())
                    })
                    .child(glyph(
                        if dict.views.contains(&o.name) {
                            I::Eye
                        } else {
                            I::Table2
                        },
                        14.,
                    ))
                    .child(cell(0., o.name.clone()))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.dictionary.index = i;
                        s.dictionary.failures = false;
                        cx.notify()
                    })),
            );
        }
        let detail = if d.failures {
            let mut errors = section().child(heading(I::CircleAlert, "未读取的对象"));
            for (name, msg) in &dict.failures {
                errors = errors
                    .child(div().font_medium().child(name.clone()))
                    .child(caption(msg.clone()));
            }
            errors
        } else if let Some(o) = selected_index.and_then(|i| dict.objects.get(i)) {
            self.dictionary_object(o, dict.views.contains(&o.name), compact, cx)
        } else {
            div().p_4().child(caption("没有匹配的对象"))
        };
        column()
            .flex_1()
            .overflow_hidden()
            .child(
                toolbar()
                    .child(
                        div()
                            .w(px(if compact { 148. } else { 195. }))
                            .child(Input::new(&d.filter).small().aria_label("筛选字典")),
                    )
                    .child(caption(dict.stats()).flex_1().truncate())
                    .when(!dict.failures.is_empty(), |r| {
                        r.child(
                            tool(
                                "dict-errors",
                                I::CircleAlert,
                                format!("{} 项跳过", dict.failures.len()),
                            )
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.dictionary.failures = !s.dictionary.failures;
                                cx.notify()
                            })),
                        )
                    })
                    .child(
                        icon_btn("dict-refresh", I::RefreshCw, "重新读取")
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, _, cx| s.load_dictionary(cx))),
                    ),
            )
            .child(
                row()
                    .flex_1()
                    .overflow_hidden()
                    .child(
                        column()
                            .h_full()
                            .w(px(if compact { 174. } else { 222. }))
                            .bg(panel())
                            .border_r_1()
                            .border_color(line())
                            .child(scroll_body(list)),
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
                        caption(format!("快照 · {}", dict.captured))
                            .flex_1()
                            .truncate(),
                    )
                    .child(
                        tool("save-json-dict", I::Braces, "JSON")
                            .on_click(cx.listener(|s, _, _, cx| s.export_dictionary(2, cx))),
                    )
                    .child(
                        tool("save-md-dict", I::FileDown, "Markdown")
                            .on_click(cx.listener(|s, _, _, cx| s.export_dictionary(1, cx))),
                    )
                    .child(
                        action_btn("save-html-dict", I::FileDown, "导出 HTML")
                            .on_click(cx.listener(|s, _, _, cx| s.export_dictionary(0, cx))),
                    ),
            )
    }
}

use dbtools::dictionary::{Dictionary as Snapshot, constraints, key_rules, related};

use super::*;
use crate::{
    config::{
        dictionary::{Part, Template, Theme},
        settings,
    },
    i18n::{by_locale, tf, tr},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Format {
    Html,
    Markdown,
    Json,
    Pdf,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Markdown => "md",
            Self::Json => "json",
            Self::Pdf => "pdf",
        }
    }
}

pub(super) struct Dictionary {
    pub report: Option<Arc<Snapshot>>,
    filter: Entity<InputState>,
    index: usize,
    ddl: bool,
    failures: bool,
    template: Template,
    title: Entity<InputState>,
    note: Entity<TextareaState>,
    /// Whether the layout options are open.
    styling: bool,
}

impl Dictionary {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let template = settings::load().dictionary_template;
        let title = text_input(tr("留空使用连接名称"), &template.title, w, cx);
        let note = cx.new(|cx| {
            TextareaState::new(w, cx)
                .placeholder(tr("例如适用范围和维护人"))
                .default_value(template.note.clone())
        });
        Self {
            report: None,
            filter: text_input(tr("筛选表或字段"), "", w, cx),
            index: 0,
            ddl: false,
            failures: false,
            template,
            title,
            note,
            styling: false,
        }
    }

    fn template(&self, cx: &App) -> anyhow::Result<Template> {
        let mut template = self.template.clone();
        template.title = self.title.read(cx).value().trim().to_owned();
        template.note = self.note.read(cx).value().trim().to_owned();
        template.validate()?;
        Ok(template)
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
            tr("正在读取数据字典"),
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
                s.dictionary.report = Some(Arc::new(d));
            },
            cx,
        )
    }

    fn save_dictionary_template(&mut self, cx: &mut Context<Self>) {
        let template = match self.dictionary.template(cx) {
            Ok(template) => template,
            Err(error) => {
                self.error = Some(error_text(&error));
                cx.notify();
                return;
            }
        };
        self.run(
            tr("保存版式"),
            move |_| async move {
                tokio::task::spawn_blocking(move || settings::set_dictionary_template(template))
                    .await?
            },
            |s, (), _| {
                s.dictionary.styling = false;
                s.message = Some(tr("已保存版式，导出和定时任务都会使用它").into());
            },
            cx,
        );
    }

    /// Builds the document off the UI thread, because a large catalog has hundreds of sheets.
    fn export_dictionary(&mut self, format: Format, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(dict) = self.dictionary.report.clone() else {
            return;
        };
        let template = match self.dictionary.template(cx) {
            Ok(template) => template,
            Err(error) => {
                self.error = Some(error_text(&error));
                cx.notify();
                return;
            }
        };
        let file = format!("dictionary.{}", format.extension());
        let prompt = cx.prompt_for_new_path(std::path::Path::new("."), Some(&file));
        cx.spawn(async move |this, cx| {
            let path = match prompt.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => {
                    let _ = this.update(cx, |s, cx| {
                        s.error = Some(tf!(
                            "无法选择保存位置 · {error}",
                            "Cannot choose where to save · {error}",
                            error = error_text(&error)
                        ));
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = this.update(cx, |s, cx| {
                s.run(
                    tr("导出数据字典"),
                    move |_| async move {
                        tokio::task::spawn_blocking(move || {
                            let bytes = match format {
                                Format::Html => dict.to_html(&template).into_bytes(),
                                Format::Markdown => dict.markdown(&template).into_bytes(),
                                Format::Json => serde_json::to_vec_pretty(&*dict)?,
                                Format::Pdf => dict.to_pdf(&template)?,
                            };
                            crate::local_file::write_atomic(&path, &bytes)?;
                            Ok(path.display().to_string())
                        })
                        .await?
                    },
                    |s, path, _| s.message = Some(tf!("已导出 · {path}", "Exported · {path}")),
                    cx,
                );
            });
        })
        .detach();
    }

    fn dictionary_style(&self, cx: &Context<Self>) -> Div {
        let d = &self.dictionary;
        let mut parts = row().gap_1().flex_wrap().child(caption(tr("包含内容")));
        for part in Part::ALL {
            parts = parts.child(
                switch(
                    SharedString::from(format!("dict-part-{part:?}")),
                    part.label(),
                    d.template.shows(part),
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.dictionary.template.toggle(part);
                    cx.notify();
                })),
            );
        }
        section()
            .flex_shrink_0()
            .border_b_1()
            .border_color(line())
            .child(
                row()
                    .gap_2()
                    .child(caption(tr("标题")))
                    .child(
                        div()
                            .flex_1()
                            .child(text_field(&d.title).aria_label(tr("文档标题"))),
                    )
                    .child(caption(tr("配色")))
                    .child(choice(
                        "dict-theme",
                        by_locale(120., 178.),
                        d.template.theme.label(),
                        Theme::ALL.iter().map(|t| t.label().to_owned()).collect(),
                        cx,
                        |s, i, _, _| {
                            if let Some(theme) = Theme::ALL.get(i) {
                                s.dictionary.template.theme = *theme;
                            }
                        },
                    )),
            )
            .child(
                row()
                    .gap_2()
                    .items_start()
                    .child(caption(tr("说明")))
                    .child(div().flex_1().child(prose_area(
                        Textarea::new(&d.note).h(px(56.)).aria_label(tr("文档说明")),
                    ))),
            )
            .child(parts)
            .child(
                row().child(div().flex_1()).child(
                    tool("save-dict-template", I::Save, tr("保存版式"))
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|s, _, _, cx| s.save_dictionary_template(cx))),
                ),
            )
    }

    fn dictionary_object(
        &self,
        schema: &TableSchema,
        view: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let narrow = self.narrow_pane();
        let ddl = schema.ddl.clone();
        let mut content = column().child(
            toolbar()
                .child(
                    glyph(object_icon(Some(self.kind().info().model), view), 16.)
                        .text_color(accent()),
                )
                .child(cell(0., schema.name.clone()).font_semibold())
                .when(!narrow, |bar| {
                    bar.child(caption(tf!(
                        "{} 个字段",
                        "Columns: {}",
                        schema.columns.len()
                    )))
                })
                .child(
                    switch("dict-ddl", tr("定义"), self.dictionary.ddl).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.dictionary.ddl = !s.dictionary.ddl;
                            cx.notify()
                        },
                    )),
                )
                .child(
                    icon_btn("dict-copy", I::Copy, tr("复制定义"))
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
        let (name_width, type_width) = match (self.half_width(), compact) {
            (true, _) => (118., 100.),
            (_, true) => (112., 138.),
            _ => (174., 150.),
        };
        // In a narrow pane the constraints go below the name, where they have room.
        content = content.child(
            table_header()
                .child(cell(if narrow { 0. } else { name_width }, tr("字段")))
                .child(cell(type_width, tr("类型")))
                .when(!narrow, |header| {
                    header.child(cell(0., tr("约束 / 默认值 / 引用")))
                }),
        );
        for c in &schema.columns {
            let mut tags = vec![constraints(c)];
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
                    .when(narrow, |line| line.flex_wrap().gap_y_1())
                    .min_h(px(40.))
                    .px_4()
                    .py_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(hairline())
                    .child(
                        div()
                            .map(|name| {
                                if narrow {
                                    name.flex_1().min_w(px(90.))
                                } else {
                                    name.w(px(name_width)).flex_shrink_0()
                                }
                            })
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
                    .when(!narrow || !label.is_empty(), |line| {
                        line.child(
                            caption(label)
                                .min_w_0()
                                .map(|text| if narrow { text.w_full() } else { text.flex_1() }),
                        )
                    }),
            );
        }
        if !schema.indexes.is_empty() {
            let mut section =
                section().child(heading(I::ListTree, by_locale(tr("索引"), "Indexes")));
            for ix in &schema.indexes {
                section = section.child(
                    row()
                        .gap_2()
                        // As wide as the name and the type of a column above.
                        .child(readable(
                            cell(name_width + type_width + 8., ix.name.clone()).font_medium(),
                            ("dict-index", ix.name.clone()),
                            &ix.name,
                            name_width + type_width + 8.,
                        ))
                        .child(
                            caption(format!(
                                "{}{}  ({})",
                                if ix.unique { tr("唯一 · ") } else { "" },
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
            let mut section = section().child(heading(I::GitMerge, tr("外键关系")));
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
                        .when_some(key_rules(&fk.on_update, &fk.on_delete), |r, rules| {
                            r.child(caption(rules))
                        })
                        .when_some(link, |r, i| {
                            r.child(
                                icon_btn(("dict-related", j), I::ArrowRight, tr("查看引用表"))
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
                    tr("正在读取数据字典"),
                    tr("包括字段、索引、外键和对象定义"),
                )
            } else {
                blank(
                    I::BookOpen,
                    tr("生成数据字典"),
                    tr("读取当前数据库中表与视图的结构。"),
                )
                .child(
                    action_btn("load-dict", I::BookOpen, tr("生成字典"))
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
            let is_view = dict.views.contains(&o.name);
            list = list.child(
                choice_chip(("dict-object", i), Some(i) == selected_index && !d.failures)
                    .w_full()
                    .h(px(31.))
                    .child(glyph(
                        object_icon(Some(self.kind().info().model), is_view),
                        14.,
                    ))
                    .child(readable(
                        cell(0., o.name.clone()),
                        ("dict-name", o.name.clone()),
                        &o.name,
                        if is_view { 85. } else { 125. },
                    ))
                    // The icons of a table and a view look alike at this size.
                    .when(is_view, |r| r.child(caption(tr("视图")).flex_shrink_0()))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.dictionary.index = i;
                        s.dictionary.failures = false;
                        cx.notify()
                    })),
            );
        }
        let detail = if d.failures {
            let mut errors = section().child(heading(I::CircleAlert, tr("未读取的对象")));
            for (name, msg) in &dict.failures {
                errors = errors
                    .child(div().font_medium().child(name.clone()))
                    .child(caption(msg.clone()));
            }
            errors
        } else if let Some(o) = selected_index.and_then(|i| dict.objects.get(i)) {
            self.dictionary_object(o, dict.views.contains(&o.name), compact, cx)
        } else {
            div().p_4().child(caption(tr("没有匹配的对象")))
        };
        column()
            .flex_1()
            .overflow_hidden()
            .child(
                toolbar()
                    .child(
                        div()
                            .w(px(if compact { by_locale(148., 188.) } else { 195. }))
                            .child(text_field(&d.filter).aria_label(tr("筛选字典"))),
                    )
                    .child(caption(dict.stats()).flex_1().truncate())
                    .when(!dict.failures.is_empty(), |r| {
                        r.child(
                            tool(
                                "dict-errors",
                                I::CircleAlert,
                                tf!("{} 项跳过", "{} skipped", dict.failures.len()),
                            )
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.dictionary.failures = !s.dictionary.failures;
                                cx.notify()
                            })),
                        )
                    })
                    .child(
                        tool("dict-style", I::Settings2, tr("版式"))
                            .toggled(d.styling)
                            .tooltip(tr("设置导出文档的标题、配色和内容"))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.dictionary.styling = !s.dictionary.styling;
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_btn("dict-refresh", I::RefreshCw, tr("重新读取"))
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, _, cx| s.load_dictionary(cx))),
                    ),
            )
            .when(d.styling, |c| c.child(self.dictionary_style(cx)))
            .child(
                row()
                    .flex_1()
                    .overflow_hidden()
                    .child(
                        column()
                            .h_full()
                            .w(px(match (self.half_width(), compact) {
                                (true, _) => 150.,
                                (_, true) => 174.,
                                _ => 222.,
                            }))
                            .flex_shrink_0()
                            .bg(panel())
                            .border_r_1()
                            .border_color(line())
                            .child(side_list(list, panel())),
                    )
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            .child(scroll_body(detail)),
                    ),
            )
            .child(
                footer()
                    .child(if self.half_width() {
                        div().flex_1()
                    } else {
                        footer_note(tf!("快照 · {}", "Snapshot · {}", dict.captured))
                    })
                    .child(
                        tool("save-json-dict", I::Braces, "JSON").on_click(
                            cx.listener(|s, _, _, cx| s.export_dictionary(Format::Json, cx)),
                        ),
                    )
                    .child(
                        tool("save-pdf-dict", I::FileDown, "PDF").on_click(
                            cx.listener(|s, _, _, cx| s.export_dictionary(Format::Pdf, cx)),
                        ),
                    )
                    .child(tool("save-md-dict", I::FileDown, "Markdown").on_click(
                        cx.listener(|s, _, _, cx| s.export_dictionary(Format::Markdown, cx)),
                    ))
                    .child(
                        action_btn("save-html-dict", I::FileDown, tr("导出 HTML")).on_click(
                            cx.listener(|s, _, _, cx| s.export_dictionary(Format::Html, cx)),
                        ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::key_rules;

    #[test]
    fn test_should_only_name_rules_that_differ_from_the_default() {
        assert_eq!(key_rules("NO ACTION", ""), None);
        let rules = key_rules("no action", "cascade").expect("a rule");
        assert!(
            rules.contains("CASCADE") && !rules.contains("ACTION"),
            "{rules}"
        );
        let rules = key_rules("RESTRICT", "SET NULL").expect("two rules");
        assert!(
            rules.contains("RESTRICT") && rules.contains("SET NULL"),
            "{rules}"
        );
    }
}

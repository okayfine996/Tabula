//! Edit the actual server validator or view pipeline with a separate preview.
use super::*;
use crate::i18n::tr;

pub(super) struct Rule {
    pub(super) editor: Entity<EditorState>,
    level: String,
    action: String,
}
pub(super) struct View {
    name: Entity<InputState>,
    pub(super) source: String,
    pub(super) editor: Entity<EditorState>,
}

impl Rule {
    fn load(c: &Catalog, w: &mut Window, cx: &mut Context<Studio>) -> Result<Self> {
        let opts = &c.options;
        let rule = match opts.get("validator") {
            Some(Bson::Document(rule)) => editor_json(rule)?,
            None => "{}".to_owned(),
            _ => anyhow::bail!(tr("服务器返回的校验规则格式无效")),
        };
        Ok(Self {
            editor: editor(rule, w, cx),
            level: opts
                .get_str("validationLevel")
                .unwrap_or("strict")
                .to_owned(),
            action: opts
                .get_str("validationAction")
                .unwrap_or("error")
                .to_owned(),
        })
    }

    fn controls(&self, bar: Div, half: bool, cx: &Context<Studio>) -> Div {
        let level = row().gap_2().child(caption(tr("校验级别"))).child(choice(
            "validator-level",
            if half { 100. } else { 112. },
            self.level.clone(),
            LEVELS.map(str::to_owned).to_vec(),
            cx,
            |s, i, _, _| {
                if let (Some(f), Some(v)) = (&mut s.mongo.design.rule, LEVELS.get(i)) {
                    f.level = (*v).to_owned();
                }
            },
        ));
        let action = row().gap_2().child(caption(tr("违规处理"))).child(choice(
            "validator-action",
            if half { 116. } else { 128. },
            self.action.clone(),
            ACTIONS.map(str::to_owned).to_vec(),
            cx,
            |s, i, _, _| {
                if let (Some(f), Some(v)) = (&mut s.mongo.design.rule, ACTIONS.get(i)) {
                    f.action = (*v).to_owned();
                }
            },
        ));
        bar.child(level).child(action)
    }

    /// Fills an empty rule with the outline of a JSON schema.
    fn template(&self, cx: &Context<Studio>) -> Button {
        tool("validator-example", I::Braces, tr("插入模板"))
            .disabled(!matches!(self.editor.read(cx).value().trim(), "" | "{}"))
            .on_click(cx.listener(|s, _, w, cx| {
                if let Some(f) = &s.mongo.design.rule {
                    let template = r#"{
  "$jsonSchema": {
    "bsonType": "object",
    "required": [],
    "properties": {}
  }
}"#;
                    f.editor.update(cx, |e, cx| e.set_value(template, w, cx));
                    w.focus(f.editor.read(cx).presentation().focus_handle(), cx);
                }
            }))
    }
}

impl View {
    fn load(
        c: &Catalog,
        initial: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Studio>,
    ) -> Result<Self> {
        let (name, source, text) = if c.view {
            let source = c
                .options
                .get_str("viewOn")
                .context(tr("视图缺少来源集合"))?;
            let pipeline = c.options.get("pipeline").context(tr("视图缺少管道"))?;
            (c.name.as_str(), source, value_json(pipeline.clone())?)
        } else {
            ("", c.name.as_str(), initial.unwrap_or("[]").to_owned())
        };
        Ok(Self {
            name: text_input(tr("新视图名称"), name, w, cx),
            source: source.to_owned(),
            editor: editor(text, w, cx),
        })
    }

    fn controls(&self, s: &Studio, c: &Catalog, cx: &Context<Studio>) -> Div {
        toolbar()
            .child(caption(tr("来源")))
            .when(c.view, |r| {
                let candidates = s
                    .objects
                    .iter()
                    .filter(|n| **n != c.name)
                    .cloned()
                    .collect::<Vec<_>>();
                r.child(choice(
                    "design-view-source",
                    166.,
                    self.source.clone(),
                    candidates.clone(),
                    cx,
                    move |s, i, _, _| {
                        if let (Some(v), Some(name)) = (&mut s.mongo.design.view, candidates.get(i))
                        {
                            v.source = name.clone();
                        }
                    },
                ))
            })
            .when(!c.view, |r| {
                r.child(div().w(rems(10.)).truncate().child(self.source.clone()))
            })
            .child(glyph(I::ArrowRight, 16.))
            .child(
                div().flex_1().min_w_0().child(
                    text_field(&self.name)
                        .aria_label(tr("视图名称"))
                        .disabled(c.view),
                ),
            )
            .when(c.view, |r| {
                r.child(
                    icon_btn("design-drop-view", I::Trash, tr("删除视图…"))
                        .disabled(s.design_locked())
                        .on_click(cx.listener(|s, _, w, cx| {
                            if let Some(c) = &s.mongo.design.catalog {
                                s.check_design(c.drop_view(), w, cx)
                            }
                        })),
                )
            })
    }
}

impl Studio {
    fn definition_controls(
        &self,
        validation: bool,
        caption_text: &'static str,
        cx: &Context<Self>,
    ) -> Div {
        footer()
            .child(if self.narrow_pane() {
                // The commands leave it a few letters.
                div().flex_1()
            } else {
                footer_note(caption_text)
            })
            .child(
                tool(
                    "design-sample",
                    I::Eye,
                    if validation {
                        tr("检查现有文档")
                    } else {
                        tr("预览视图")
                    },
                )
                .disabled(self.busy.is_some())
                .on_click(cx.listener(move |s, _, w, cx| s.sample_design(validation, w, cx))),
            )
            .child(
                action_btn("design-review", I::Check, tr("预览更改"))
                    .disabled(self.design_locked())
                    .on_click(cx.listener(move |s, _, w, cx| {
                        let proposal = s.propose_definition(validation, cx);
                        s.check_design(proposal, w, cx)
                    })),
            )
    }

    fn propose_definition(&self, validation: bool, cx: &Context<Self>) -> Result<Change> {
        let d = &self.mongo.design;
        let c = d.catalog.as_ref().context(tr("请先加载定义"))?;
        if validation {
            let rule = d.rule.as_ref().context(tr("缺少校验规则"))?;
            return c.validator(
                rule.editor.read(cx).value().as_str(),
                &rule.level,
                &rule.action,
            );
        }
        let view = d.view.as_ref().context(tr("缺少视图定义"))?;
        let name = value(&view.name, cx);
        ensure!(
            c.view || !self.objects.contains(&name),
            tr("已存在同名集合或视图")
        );
        c.create_or_edit_view(&name, &view.source, view.editor.read(cx).value().as_str())
    }

    pub(super) fn validator_design(
        &mut self,
        c: &Catalog,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.mongo.design.rule.is_none() {
            match Rule::load(c, w, cx) {
                Ok(f) => self.mongo.design.rule = Some(f),
                Err(e) => return blank(I::ShieldCheck, tr("无法读取校验规则"), &e.to_string()),
            }
        }
        let Some(rule) = &self.mongo.design.rule else {
            return div();
        };
        let hint = match rule.level.as_str() {
            "off" => tr("已选择停用校验"),
            "moderate" => tr("检查新增文档和原本有效的文档"),
            _ => tr("检查所有新增和修改"),
        };
        column()
            .flex_1()
            .min_h_0()
            .child(rule.controls(self.page_toolbar(), self.half_width(), cx))
            .child(
                table_header()
                    .child(cell(0., tr("validator · 支持 $jsonSchema 与查询表达式")))
                    .child(rule.template(cx)),
            )
            .child(editor_body(
                &rule.editor,
                tr("文档校验规则"),
                self.busy.is_some(),
            ))
            .child(self.definition_controls(true, hint, cx))
    }

    pub(super) fn view_design(
        &mut self,
        c: &Catalog,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.mongo.design.view.is_none() {
            match View::load(c, self.mongo.design.initial_pipeline.as_deref(), w, cx) {
                Ok(v) => self.mongo.design.view = Some(v),
                Err(e) => return blank(I::Layers, tr("无法读取视图定义"), &e.to_string()),
            }
        }
        let Some(view) = &self.mongo.design.view else {
            return div();
        };
        column()
            .flex_1()
            .min_h_0()
            .child(view.controls(self, c, cx))
            .child(table_header().child(cell(
                0.,
                tr("聚合管道 · 按顺序填写阶段数组，空数组保留全部文档"),
            )))
            .child(editor_body(
                &view.editor,
                tr("视图聚合管道"),
                self.busy.is_some(),
            ))
            .child(self.definition_controls(false, tr("保存时不会追加预览行数上限"), cx))
    }
}

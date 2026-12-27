use super::*;
use crate::i18n::{tf, tr};

impl Mongo {
    fn reset_stage(
        &mut self,
        i: usize,
        edited: Option<usize>,
        w: &mut Window,
        cx: &mut Context<Studio>,
    ) {
        self.stage = i;
        self.edited = edited;
        let text = edited
            .and_then(|n| self.q.stages.get(n))
            .map_or(STAGES[i].2, |stage| &stage.expression);
        let text = serde_json::from_str::<serde_json::Value>(text)
            .and_then(|v| serde_json::to_string_pretty(&v))
            .unwrap_or_else(|_| text.into());
        if let Some(editor) = &self.stage_editor {
            editor.update(cx, |e, cx| e.set_value(text, w, cx));
        } else {
            self.stage_editor = Some(cx.new(|cx| {
                EditorState::new(w, cx)
                    .language("json")
                    .searchable(true)
                    .default_value(text)
            }));
        }
    }
    fn commit_stage(&mut self, w: &mut Window, cx: &mut Context<Studio>) -> anyhow::Result<()> {
        let Some(editor) = self.stage_editor.as_ref() else {
            return Ok(());
        };
        let value = editor.read(cx).value().to_string();
        let mut stage = Stage {
            op: STAGES[self.stage].0.into(),
            expression: input_json(&value),
            enabled: true,
        };
        stage.bson()?;
        if let Some(s) = self.edited.and_then(|i| self.q.stages.get_mut(i)) {
            stage.enabled = s.enabled;
            *s = stage
        } else {
            self.q.stages.push(stage)
        }
        self.reset_stage(0, None, w, cx);
        Ok(())
    }
    fn swap_stage(&mut self, i: usize, j: usize) {
        if self.q.stages.len() > i.max(j) {
            self.q.stages.swap(i, j);
            if self.edited == Some(i) {
                self.edited = Some(j)
            } else if self.edited == Some(j) {
                self.edited = Some(i)
            }
        }
    }
}

impl Studio {
    pub(super) fn convert_find(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.mongo.query(cx).and_then(|q| q.to_stages()) {
            Ok(mut stages) => {
                // Keep any existing pipeline; prepend the find so users can
                // refine the input without losing later transformations.
                let old = self.mongo.q.stages.len();
                stages.append(&mut self.mongo.q.stages);
                self.mongo.q.stages = stages;
                self.mongo.q.aggregate = true;
                self.mongo.reset_stage(0, None, w, cx);
                self.message = Some(if old == 0 {
                    tr("已转换为聚合管道").into()
                } else {
                    tr("已将筛选和排序置于现有管道之前").into()
                });
                self.error = None
            }
            Err(e) => self.error = Some(error_text(&e)),
        }
        cx.notify()
    }
    pub(super) fn pipeline_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.mongo.stage_editor.is_none() {
            self.mongo.reset_stage(0, None, w, cx)
        }
        let m = &self.mongo;
        let Some(editor) = &m.stage_editor else {
            return column().child(tr("无法打开聚合阶段编辑器"));
        };
        let n = m.q.stages.len();
        let mut stages = column().gap_1().p_2();
        for (i, stage) in m.q.stages.iter().enumerate() {
            let active = m.edited == Some(i);
            let key = stage.op.clone();
            let expr = input_json(&stage.expression);
            let buttons = row()
                .gap_1()
                .w_full()
                .child(
                    icon_btn(
                        ("stage-on", i),
                        if stage.enabled {
                            I::SquareCheck
                        } else {
                            I::Square
                        },
                        if stage.enabled {
                            tr("停用")
                        } else {
                            tr("启用")
                        },
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        let a = &mut s.mongo.q.stages[i];
                        a.enabled = !a.enabled;
                        cx.notify()
                    })),
                )
                .child(
                    cell(0., format!("{}  {key}", i + 1))
                        .font_semibold()
                        .when(!stage.enabled, |r| r.text_color(muted())),
                )
                .child(
                    icon_btn(("up-stage", i), I::ArrowUp, tr("上移"))
                        .disabled(i == 0)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.mongo.swap_stage(i, i.saturating_sub(1));
                            cx.notify()
                        })),
                )
                .child(
                    icon_btn(("down-stage", i), I::ArrowDown, tr("下移"))
                        .disabled(i + 1 >= n)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.mongo.swap_stage(i, i + 1);
                            cx.notify()
                        })),
                )
                .child(
                    icon_btn(("remove-stage", i), I::Trash, tr("移除")).on_click(cx.listener(
                        move |s, _, w, cx| {
                            let m = &mut s.mongo;
                            m.q.stages.remove(i);
                            if let Some(j) = m.edited {
                                if j == i {
                                    m.reset_stage(0, None, w, cx)
                                } else if j > i {
                                    m.edited = Some(j - 1)
                                }
                            }
                            cx.notify()
                        },
                    )),
                );
            stages = stages.child(
                column()
                    .w_full()
                    .gap_1()
                    .p_1()
                    .rounded_md()
                    .border_1()
                    .border_color(if active { accent() } else { line() })
                    .bg(if active { selected() } else { paper() })
                    .child(buttons)
                    .child(
                        row()
                            .w_full()
                            .gap_1()
                            .px_1()
                            .text_color(muted())
                            .child(cell(0., expr).text_xs())
                            .child(
                                icon_btn(
                                    SharedString::from(format!("preview-stage-{}", i + 1)),
                                    I::Eye,
                                    tr("预览至此阶段"),
                                )
                                .disabled(
                                    !stage.enabled
                                        || self.busy.is_some()
                                        || m.q.collection.is_empty(),
                                )
                                .on_click(
                                    cx.listener(move |s, _, w, cx| s.inspect_stage(i, w, cx)),
                                ),
                            )
                            .child(
                                icon_btn(("stage-edit", i), I::Pencil, tr("编辑此阶段")).on_click(
                                    cx.listener(move |s, _, w, cx| {
                                        if let Some(k) =
                                            STAGES.iter().position(|(op, _, _)| *op == key)
                                        {
                                            s.mongo.reset_stage(k, Some(i), w, cx);
                                            s.error = None;
                                            cx.notify()
                                        }
                                    }),
                                ),
                            ),
                    ),
            );
        }
        let mut left =
            self.list_pane(if compact { 266. } else { 318. })
                .child(table_header().child(cell(
                    0.,
                    tf!("执行顺序 · {n} 个阶段", "Execution order · stages: {n}"),
                )));
        left = left.child(if n == 0 {
            blank(
                I::Layers,
                tr("管道为空"),
                if self.narrow_pane() {
                    tr("在下方配置并添加第一个阶段")
                } else {
                    tr("在右侧配置并添加第一个阶段")
                },
            )
        } else {
            scroll_body(stages)
        });
        let right = column()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                toolbar()
                    .child(choice(
                        "stage-type",
                        match (self.half_width(), compact) {
                            (true, _) => 150.,
                            (_, true) => 192.,
                            _ => 238.,
                        },
                        format!("{} · {}", STAGES[m.stage].0, tr(STAGES[m.stage].1)),
                        STAGES
                            .iter()
                            .map(|(k, n, _)| format!("{k} · {}", tr(n)))
                            .collect(),
                        cx,
                        |s, i, w, cx| {
                            s.mongo.reset_stage(i, s.mongo.edited, w, cx);
                            s.error = None;
                        },
                    ))
                    .child(div().flex_1())
                    .when(m.edited.is_some(), |r| {
                        r.child(
                            icon_btn("cancel-edit-stage", I::X, tr("取消编辑")).on_click(
                                cx.listener(|s, _, w, cx| {
                                    s.mongo.reset_stage(0, None, w, cx);
                                    cx.notify()
                                }),
                            ),
                        )
                    })
                    .child(
                        compact_tool(
                            "append-stage",
                            if m.edited.is_some() { I::Save } else { I::Plus },
                            if m.edited.is_some() {
                                tr("更新")
                            } else {
                                tr("添加阶段")
                            },
                            self.half_width(),
                        )
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.error = s.mongo.commit_stage(w, cx).err().map(|e| error_text(&e));
                            s.message = None;
                            cx.notify()
                        })),
                    ),
            )
            .child(
                div().flex_1().min_h_0().p_2().child(
                    Editor::new(editor)
                        .h(relative(1.))
                        .bordered(false)
                        .appearance(false)
                        .aria_label(tr("阶段 JSON 参数"))
                        .text_size(px(13.))
                        .line_height(relative(1.6)),
                ),
            )
            .child(table_header().child(cell(0., tr("输入阶段参数 · 点击添加或更新后生效"))));
        self.split_panes().child(left).child(right)
    }
}

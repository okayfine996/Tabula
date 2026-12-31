use super::*;
use crate::{
    i18n::{tf, tr},
    studio::graphics::render_graphic,
};

pub(super) fn next_name(book: &Collection, base: &str) -> String {
    let mut name = base.to_owned();
    let mut i = 1;
    while book.documents.iter().any(|d| d.name == name) {
        i += 1;
        name = format!("{base} {i}");
    }
    name
}
impl Studio {
    pub(in crate::ui::studio) fn init_model(&mut self, cx: &mut Context<Self>) {
        if self.model.initialized || self.busy.is_some() {
            return;
        }
        let cfg = self.active.config.clone();
        if self.model.slot.is_none() {
            match self.model.cache.reserve(&self.model.scope) {
                Ok(slot) => self.model.slot = Some(slot),
                Err(error) => {
                    self.error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            }
        }
        let cached = self.model.slot.as_ref().and_then(|slot| slot.draft.clone());
        let db = self.source();
        let scan = !self.objects.is_empty() && self.objects.len() <= 60;
        let focus = self.table.clone();
        self.run(
            tr("读取模型工作区"),
            move |cancel| async move {
                let book = Library::scoped("models.json", &cfg)?.load::<Collection>()?;
                for doc in &book.data.documents {
                    doc.validate()?
                }
                let dirty = cached.is_some();
                let mut warning = None;
                let doc = if let Some(draft) = cached {
                    let (doc, changed) = draft.restore(&book);
                    if changed {
                        warning =
                            Some(tr("原模型已在另一窗口保存，恢复的草稿会另存为副本。").to_owned());
                    }
                    doc
                } else if let Some(d) = book.data.documents.first().cloned() {
                    d
                } else {
                    let name = tf!("{} 模型", "{} model", cfg.name);
                    if scan {
                        match Document::reverse(&db, name.clone(), &cancel).await {
                            Ok(doc) => doc,
                            Err(e) => {
                                warning = Some(tf!(
                                    "未读取库结构 · {e}",
                                    "Database structure not read · {e}",
                                    e = error_text(&e)
                                ));
                                Document::blank(name, db.kind)
                            }
                        }
                    } else {
                        Document::blank(name, db.kind)
                    }
                };
                Ok((book, doc, dirty, warning))
            },
            move |s, (book, doc, dirty, warning), _| {
                let index = doc
                    .entities
                    .iter()
                    .position(|e| e.table.name == focus)
                    .unwrap_or_default();
                s.model.book = Some(book);
                s.model.initialized = true;
                if let Some(slot) = &mut s.model.slot {
                    slot.draft = None;
                }
                s.model.open(doc, dirty);
                s.model.select(index);
                s.error = warning;
                if dirty {
                    s.message = Some(tr("已恢复本次会话的模型草稿").into())
                }
            },
            cx,
        )
    }
    fn pick_tables(&mut self, cx: &mut Context<Self>) {
        let db = self.source();
        let initial = self.model.doc.table_names();
        self.run(
            tr("加载数据表"),
            move |_| async move { db.driver.list_tables(&db.namespace).await },
            move |s, names, cx| {
                s.picker.set(names, initial, 600);
                s.model_stage(Stage::Subset, cx);
            },
            cx,
        )
    }
    pub(super) fn read_subset(&mut self, merge: bool, cx: &mut Context<Self>) {
        let db = self.source();
        let Some(book) = &self.model.book else { return };
        let name = next_name(
            &book.data,
            &tf!("{} 模型", "{} model", self.active.config.name),
        );
        let selected = self.picker.selection();
        self.run(
            tr("读入所选表"),
            move |cancel| async move {
                let doc = Document::reverse_selected(&db, name, selected, &cancel).await?;
                anyhow::ensure!(
                    !doc.entities.is_empty(),
                    tr("未读取到表，请检查表是否存在以及当前账号的权限")
                );
                Ok(doc)
            },
            move |s, doc, cx| {
                let missing = doc.missing.len();
                let count = doc.entities.len();
                if merge {
                    if !s.revise(|d| d.refresh(doc), cx) {
                        return;
                    }
                    s.model.select(s.model.current);
                    s.model_stage(Stage::Diagram, cx);
                } else {
                    s.model.replace(doc, true)
                }
                s.message = Some(if missing > 0 {
                    tf!(
                        "已加载 {count} 张表，另有 {missing} 张表未能读取",
                        "Tables loaded: {count}. Could not be read: {missing}"
                    )
                } else {
                    tf!("已加载 {count} 张表", "{count} tables loaded")
                });
            },
            cx,
        )
    }
    pub(super) fn model_action(&mut self, action: Action, i: usize, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(book) = self.model.book.as_ref() else {
            return;
        };
        self.model.pending_delete = false;
        self.message = None;
        self.error = None;
        match action {
            Action::New => {
                let name = next_name(&book.data, tr("新模型"));
                self.model
                    .replace(Document::blank(name, self.kind().clone()), true)
            }
            Action::Open => {
                if let Some(doc) = book.data.documents.get(i).cloned() {
                    self.model.replace(doc, false)
                }
            }
            Action::Subset => self.pick_tables(cx),
            Action::Reverse | Action::Refresh if self.objects.len() > 600 => self.pick_tables(cx),
            Action::Reverse | Action::Refresh => {
                let db = self.source();
                let name = next_name(
                    &book.data,
                    &tf!("{} 模型", "{} model", self.active.config.name),
                );
                self.run(
                    tr("读取表、主键和关联"),
                    move |cancel| async move { Document::reverse(&db, name, &cancel).await },
                    move |s, doc, cx| {
                        if action == Action::Refresh {
                            if s.revise(|d| d.refresh(doc), cx) {
                                s.model.select(s.model.current);
                                s.message =
                                    Some(tr("已合并同名表和新增表，保留本地独有的表及布局").into());
                            }
                        } else {
                            s.model.replace(doc, true)
                        }
                    },
                    cx,
                )
            }
            Action::Promote => {
                let next = if self.model.doc.level == Level::Conceptual {
                    Level::Logical
                } else {
                    Level::Physical
                };
                self.revise(
                    |d| {
                        d.promote_level(next);
                        Ok(())
                    },
                    cx,
                );
            }
            Action::Import => self.pick_model(cx),
            Action::SaveCopy => self.save_model(true, cx),
            Action::AllPdf => {
                let doc = self.model.doc.clone();
                self.save_file("diagrams.pdf", move || doc.print_diagrams(), cx);
            }
            Action::Json => match serde_json::to_string_pretty(&self.model.doc) {
                Ok(file) => self.save_text("model.json", file, cx),
                Err(e) => self.error = Some(e.to_string()),
            },
            Action::Svg | Action::Png | Action::Pdf => self.save_drawing(
                match action {
                    Action::Svg => FileKind::Svg,
                    Action::Png => FileKind::Png,
                    _ => FileKind::Pdf,
                },
                cx,
            ),
            Action::Remove => self.model.pending_delete = true,
        }
        cx.notify()
    }
    pub(super) fn save_model(&mut self, copy: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(book) = &self.model.book else { return };
        let name = self.model.title.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.error = Some(tr("在模型设置中填写名称").into());
            cx.notify();
            return;
        }
        let name = if copy {
            next_name(&book.data, &tf!("{name} 副本", "{name} copy"))
        } else {
            name
        };
        if name != self.model.doc.name {
            if book.data.documents.iter().any(|d| d.name == name) {
                self.error = Some(tr("同名模型已经存在，请更换名称或打开该模型").into());
                cx.notify();
                return;
            }
            self.model.remember();
            self.model.doc.name = name;
            self.model.pending_name = true;
        }
        self.persist_model(false, cx);
    }
    pub(super) fn persist_model(&mut self, remove: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(mut book) = self.model.book.clone() else {
            return;
        };
        self.model.pending_delete = false;
        let cfg = self.active.config.clone();
        let doc = self.model.doc.clone();
        book.data.documents.retain(|d| d.name != doc.name);
        if !remove {
            book.data.documents.insert(0, doc)
        }
        self.writing = true;
        self.run(
            tr("写入本地模型"),
            move |_| async move {
                for d in &book.data.documents {
                    d.validate()?
                }
                Library::scoped("models.json", &cfg)?.save(book)
            },
            move |s, book, _| {
                s.model.book = Some(book);
                s.model.dirty = remove;
                s.model.compare = None;
                s.message = Some(if remove {
                    tr("已移除本地模型，仍可将草稿另存为新模型").into()
                } else {
                    tf!(
                        "已保存到本机 · {}",
                        "Saved on this computer · {}",
                        s.model.doc.name
                    )
                });
            },
            cx,
        )
    }
    fn pick_model(&self, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("打开 SQL 文件、模型或数据字典 JSON").into()),
        });
        let db = self.kind().clone();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = pick.await??.and_then(|files| files.into_iter().next()) else {
                    return Ok(None);
                };
                Ok::<_, anyhow::Error>(Some(
                    runtime
                        .run_blocking(move || Document::read(&path, db))
                        .await?,
                ))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                if s.page != Page::Model || s.busy.is_some() {
                    return;
                }
                match result {
                    Ok(Some(mut d)) => {
                        if let Some(book) = &s.model.book {
                            d.name = next_name(&book.data, &d.name)
                        }
                        let n = d.warnings.len();
                        s.model.replace(d, true);
                        s.message = Some(tf!(
                            "已导入本地模型 · {n} 条提示，可在 SQL 与比较中查看",
                            "Imported as a local model · {n} notices, shown in SQL and comparison"
                        ))
                    }
                    Ok(None) => {}
                    Err(e) => {
                        s.error = Some(tf!(
                            "无法读取模型 · {e}",
                            "Cannot read the model · {e}",
                            e = error_text(&e)
                        ))
                    }
                }
                cx.notify()
            });
        })
        .detach();
    }
    fn save_drawing(&mut self, kind: FileKind, cx: &mut Context<Self>) {
        let name = format!("diagram.{}", kind.extension());
        let doc = self.model.doc.clone();
        let sheet = self.model.sheet;
        self.save_file(
            &name,
            move || {
                let page = sheet
                    .map(|i| doc.pages.get(i).context(tr("图页不存在")))
                    .transpose()?;
                render_graphic(kind, doc.diagram(page).svg())
            },
            cx,
        );
    }
    pub(super) fn make_script(&mut self) {
        let m = &mut self.model;
        m.output = None;
        m.compare = None;
        m.details = false;
        self.message = None;
        match m.doc.script(&m.script_target) {
            Ok(script) => {
                m.output = Some(script);
                self.error = None
            }
            Err(e) => self.error = Some(error_text(&e)),
        }
    }
    fn diff_model(&mut self, cx: &mut Context<Self>) {
        let db = self.source();
        let m = &mut self.model;
        let allow_drop = m.allow_drop_sync;
        let other = m
            .compare
            .and_then(|i| m.book.as_ref()?.data.documents.get(i).cloned());
        let doc = m.doc.clone();
        m.output = None;
        m.script_target = db.kind.clone();
        self.run(
            tr("正在比较模型"),
            move |token| async move {
                let to = match other {
                    Some(d) => d,
                    None => {
                        let mut names = db.driver.list_tables(&db.namespace).await?;
                        let subset = names.len() > 600;
                        if subset {
                            let wanted = doc.table_names().into_iter().collect::<BTreeSet<_>>();
                            names.retain(|v| wanted.contains(v));
                        }
                        let mut to =
                            Document::reverse_selected(&db, tr("当前数据库").into(), names, &token)
                                .await?;
                        if subset {
                            to.warnings
                                .push(tr("当前库超过 600 张表，仅比较与模型同名的表。").into());
                        }
                        to
                    }
                };
                doc.difference(&db, &to, allow_drop)
            },
            |s, script, _| {
                s.model.output = Some(script);
                s.model.details = false;
            },
            cx,
        )
    }
    pub(super) fn model_sql(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let m = &self.model;
        let mut names = vec![tr("当前数据库").into()];
        if let Some(b) = &m.book {
            names.extend(b.data.documents.iter().map(|d| d.name.clone()))
        }
        let target = m.compare.map_or(0, |n| n + 1);
        let bar = wrapping_toolbar()
            .child(choice(
                "model-engine",
                if compact { 104. } else { 135. },
                m.script_target.info().name,
                engine_list().iter().map(|v| v.info().name.into()).collect(),
                cx,
                |s, i, _, _| {
                    s.model.script_target = engine_list()[i].clone();
                    s.make_script()
                },
            ))
            .child(
                tool("model-create-sql", I::FileCode, tr("建表脚本")).on_click(cx.listener(
                    |s, _, _, cx| {
                        s.make_script();
                        cx.notify()
                    },
                )),
            )
            .child(separator())
            .child(choice(
                "model-compare",
                if compact { by_locale(130., 160.) } else { 185. },
                names[target].clone(),
                names,
                cx,
                |s, i, _, _| {
                    s.model.compare = i.checked_sub(1);
                    s.model.output = None;
                },
            ))
            .child(
                tool("model-diff", I::ArrowLeftRight, tr("双向同步"))
                    .disabled(!self.scope.connected && m.compare.is_none())
                    .on_click(cx.listener(|s, _, _, cx| s.diff_model(cx))),
            )
            .child(
                switch("model-allow-drop", tr("允许删除"), m.allow_drop_sync).on_click(
                    cx.listener(|s, _, _, cx| {
                        s.model.allow_drop_sync = !s.model.allow_drop_sync;
                        cx.notify();
                    }),
                ),
            )
            .child(div().flex_1())
            .when_some(m.output.as_ref(), |row, v| {
                row.when(!v.warnings.is_empty(), |row| {
                    row.child(
                        tool(
                            "model-detail",
                            I::List,
                            if m.details && m.output.is_some() {
                                tr("查看 SQL")
                            } else {
                                tr("查看提示")
                            },
                        )
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.model.details = !s.model.details;
                            cx.notify()
                        })),
                    )
                })
            });
        let output = m.output.clone().unwrap_or_default();
        let mut out = column().flex_1().min_h_0().child(bar);
        if m.details {
            out = out
                .child(scroll_body(
                    column().p_4().gap_2().children(
                        output
                            .warnings
                            .iter()
                            .map(|s| div().text_sm().child(s.clone())),
                    ),
                ))
                .child(
                    footer()
                        .child(footer_note(tr(
                            "仅生成新增表和可空字段，其他差异请手动核对。"
                        )))
                        .child(tool("model-report", I::FileDown, tr("保存报告")).on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.save_text("comparison.txt", output.warnings.join("\n"), cx)
                            }),
                        )),
                );
            return out;
        }
        if output.sql.is_empty() {
            return out.child(blank(
                I::FileCode,
                tr("没有需要执行的 SQL"),
                tr("可切换目标并比较，或重新生成建表脚本。"),
            ));
        }
        let same = &m.script_target == self.kind();
        let warning = output.warnings.len();
        out = out.child(self.sql_preview(&output.sql, w, cx));
        if warning > 0 {
            out = out.child(table_header().child(caption(tf!(
                "{warning} 条提示 · 请先核对类型、约束和默认值",
                "Notices: {warning} · check types, constraints and defaults first"
            ))))
        }
        if same {
            out.child(self.sql_actions(Some(output.sql), "model.sql", cx))
        } else {
            out.child(
                footer()
                    .child(footer_note(tr("目标方言与当前连接不同")))
                    .child(
                        tool("save-conversion", I::Download, tr("保存 SQL")).on_click(cx.listener(
                            move |s, _, _, cx| s.save_text("converted.sql", output.sql.clone(), cx),
                        )),
                    ),
            )
        }
    }
}

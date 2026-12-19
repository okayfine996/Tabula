use super::*;
use crate::local_file::write_atomic;

fn next_name(book: &Collection, base: &str) -> String {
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
        let cached = self.model.cache.borrow().get(&self.model.scope).cloned();
        let db = self.source();
        let scan = !self.objects.is_empty() && self.objects.len() <= 60;
        let focus = self.table.clone();
        self.run(
            "读取模型工作区",
            move |cancel| async move {
                let book = Library::scoped("models.json", &cfg)?.load::<Collection>()?;
                for doc in &book.data.documents {
                    doc.validate()?
                }
                let dirty = cached.is_some();
                let mut warning = None;
                let doc = if let Some(d) = cached.or_else(|| book.data.documents.first().cloned()) {
                    d
                } else {
                    let name = format!("{} 模型", cfg.name);
                    if scan {
                        match Document::reverse(&db, name.clone(), &cancel).await {
                            Ok(doc) => doc,
                            Err(e) => {
                                warning = Some(format!("未读取库结构 · {e:#}"));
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
                s.model.open(doc, dirty);
                s.model.select(index);
                s.error = warning;
                if dirty {
                    s.message = Some("已恢复本次会话的模型草稿".into())
                }
            },
            cx,
        )
    }
    fn pick_tables(&mut self, cx: &mut Context<Self>) {
        let db = self.source();
        let initial = self.model.doc.table_names();
        self.run(
            "加载数据表",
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
        let name = next_name(&book.data, &format!("{} 模型", self.active.config.name));
        let selected = self.picker.selection();
        self.run(
            "读入所选表",
            move |cancel| async move {
                let doc = Document::reverse_selected(&db, name, selected, &cancel).await?;
                anyhow::ensure!(
                    !doc.entities.is_empty(),
                    "未读取到表，请检查表是否存在以及当前账号的权限"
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
                    format!("已加载 {count} 张表，另有 {missing} 张表未能读取")
                } else {
                    format!("已加载 {count} 张表")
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
                let name = next_name(&book.data, "新模型");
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
                let name = next_name(&book.data, &format!("{} 模型", self.active.config.name));
                self.run(
                    "读取表、主键和关联",
                    move |cancel| async move { Document::reverse(&db, name, &cancel).await },
                    move |s, doc, cx| {
                        if action == Action::Refresh {
                            if s.revise(|d| d.refresh(doc), cx) {
                                s.model.select(s.model.current);
                                s.message =
                                    Some("已合并同名表和新增表，保留本地独有的表及布局".into());
                            }
                        } else {
                            s.model.replace(doc, true)
                        }
                    },
                    cx,
                )
            }
            Action::Import => self.pick_model(cx),
            Action::SaveCopy => self.save_model(true, cx),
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
            self.error = Some("在模型设置中填写名称".into());
            cx.notify();
            return;
        }
        let name = if copy {
            next_name(&book.data, &format!("{name} 副本"))
        } else {
            name
        };
        if name != self.model.doc.name {
            if book.data.documents.iter().any(|d| d.name == name) {
                self.error = Some("同名模型已经存在，请更换名称或打开该模型".into());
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
            "写入本地模型",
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
                    "已移除本地模型，仍可将草稿另存为新模型".into()
                } else {
                    format!("已保存到本机 · {}", s.model.doc.name)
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
            prompt: Some("打开 SQL 文件、模型或数据字典 JSON".into()),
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
                        s.message = Some(format!(
                            "已导入本地模型 · {n} 条提示，可在 SQL 与比较中查看"
                        ))
                    }
                    Ok(None) => {}
                    Err(e) => s.error = Some(format!("无法读取模型 · {e:#}")),
                }
                cx.notify()
            });
        })
        .detach();
    }
    fn save_drawing(&self, kind: FileKind, cx: &mut Context<Self>) {
        let name = format!("diagram.{}", kind.extension());
        let prompt = cx.prompt_for_new_path(std::path::Path::new("."), Some(&name));
        let doc = self.model.doc.clone();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = prompt.await?? else {
                    return Ok(None);
                };
                let label = path.display().to_string();
                runtime
                    .run_blocking(move || {
                        let raw = model::render_graphic(kind, doc.drawing().svg())?;
                        write_atomic(&path, &raw)
                    })
                    .await?;
                Ok::<_, anyhow::Error>(Some(label))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(Some(label)) => s.message = Some(format!("已导出关系图 · {label}")),
                    Err(e) => s.error = Some(format!("导出失败 · {e:#}")),
                    _ => {}
                }
                cx.notify()
            });
        })
        .detach()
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
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }
    fn diff_model(&mut self, cx: &mut Context<Self>) {
        let db = self.source();
        let m = &mut self.model;
        let other = m
            .compare
            .and_then(|i| m.book.as_ref()?.data.documents.get(i).cloned());
        let doc = m.doc.clone();
        m.output = None;
        m.script_target = db.kind.clone();
        self.run(
            "正在比较模型",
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
                            Document::reverse_selected(&db, "当前数据库".into(), names, &token)
                                .await?;
                        if subset {
                            to.warnings
                                .push("当前库超过 600 张表，仅比较与模型同名的表。".into());
                        }
                        to
                    }
                };
                doc.difference(&db, &to)
            },
            |s, script, _| {
                s.model.output = Some(script);
                s.model.details = true;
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
        let mut names = vec!["当前数据库".into()];
        if let Some(b) = &m.book {
            names.extend(b.data.documents.iter().map(|d| d.name.clone()))
        }
        let target = m.compare.map_or(0, |n| n + 1);
        let bar = toolbar()
            .child(choice(
                "model-engine",
                if compact { 104. } else { 135. },
                engine_name(&m.script_target),
                engine_list()
                    .iter()
                    .map(|v| engine_name(v).into())
                    .collect(),
                cx,
                |s, i, _, _| {
                    s.model.script_target = engine_list()[i].clone();
                    s.make_script()
                },
            ))
            .child(
                tool("model-create-sql", I::FileCode, "建表脚本").on_click(cx.listener(
                    |s, _, _, cx| {
                        s.make_script();
                        cx.notify()
                    },
                )),
            )
            .child(separator())
            .child(choice(
                "model-compare",
                if compact { 130. } else { 185. },
                names[target].clone(),
                names,
                cx,
                |s, i, _, _| {
                    s.model.compare = i.checked_sub(1);
                    s.model.output = None;
                },
            ))
            .child(
                tool("model-diff", I::ArrowLeftRight, "比较差异")
                    .on_click(cx.listener(|s, _, _, cx| s.diff_model(cx))),
            )
            .child(div().flex_1())
            .when_some(m.output.as_ref(), |row, v| {
                row.when(!v.warnings.is_empty(), |row| {
                    row.child(
                        tool(
                            "model-detail",
                            I::List,
                            if m.details && m.output.is_some() {
                                "查看 SQL"
                            } else {
                                "查看提示"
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
                        .child(caption("仅生成新增表和可空字段，其他差异请手动核对。").truncate())
                        .child(div().flex_1())
                        .child(tool("model-report", I::FileDown, "保存报告").on_click(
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
                "没有需要执行的 SQL",
                "可切换目标并比较，或重新生成建表脚本。",
            ));
        }
        let same = &m.script_target == self.kind();
        let warning = output.warnings.len();
        out = out.child(self.sql_preview(&output.sql, w, cx));
        if warning > 0 {
            out = out.child(table_header().child(caption(format!(
                "{warning} 条提示 · 请先核对类型、约束和默认值"
            ))))
        }
        if same {
            out.child(self.sql_actions(Some(output.sql), "model.sql", cx))
        } else {
            out.child(
                footer()
                    .child(caption("目标方言与当前连接不同"))
                    .child(div().flex_1())
                    .child(
                        tool("save-conversion", I::Download, "保存 SQL").on_click(cx.listener(
                            move |s, _, _, cx| s.save_text("converted.sql", output.sql.clone(), cx),
                        )),
                    ),
            )
        }
    }
}

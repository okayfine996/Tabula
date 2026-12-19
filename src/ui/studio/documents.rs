use dbtools::mongo::{self as docs, Batch, Mutation, Profile, Write};
use mongodb::bson::Document;

use super::{
    mongo::{field, value},
    *,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Tree,
    Json,
    Analysis,
    Index,
}
pub(super) struct Documents {
    name: String,
    filter: Entity<InputState>,
    loaded_filter: String,
    mode: Mode,
    batch: Option<Batch>,
    offset: usize,
    selected: usize,
    previous: Vec<usize>,
    folded: BTreeSet<String>,
    profile: Option<Profile>,
    samples: usize,
    field_filter: Entity<InputState>,
    editor: Option<Entity<EditorState>>,
    editing: Option<Write>,
    pending: Option<Mutation>,
    index_name: Entity<InputState>,
    keys: Entity<InputState>,
    ttl: Entity<InputState>,
    unique: bool,
    sparse: bool,
    new_name: Entity<InputState>,
    creating: bool,
}
impl Documents {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            name: String::new(),
            filter: text_input("筛选 JSON，例如 {\"city\":\"杭州\"}", "", w, cx),
            loaded_filter: String::new(),
            mode: Mode::Tree,
            batch: None,
            offset: 0,
            selected: 0,
            previous: vec![],
            folded: BTreeSet::new(),
            profile: None,
            samples: 500,
            field_filter: text_input("筛选字段路径", "", w, cx),
            editor: None,
            editing: None,
            pending: None,
            index_name: text_input("索引名", "", w, cx),
            keys: text_input(r#"{"city": 1, "total": -1}"#, "", w, cx),
            ttl: text_input("过期秒数，可留空", "", w, cx),
            unique: false,
            sparse: false,
            new_name: text_input("集合名称", "", w, cx),
            creating: false,
        }
    }
    pub(super) fn drafting(&self) -> bool {
        self.editing.is_some()
    }
    fn current(&self) -> Option<&Document> {
        self.batch.as_ref()?.docs.get(self.selected)
    }
    fn select(&mut self, i: usize) {
        self.selected = i;
        self.folded.clear();
        self.editor = None;
        self.editing = None;
        self.pending = None
    }
    fn json(&self) -> String {
        self.current()
            .and_then(|d| docs::editor_json(d).ok())
            .unwrap_or_default()
    }
    fn assign(&mut self, name: String) {
        self.name = name;
        self.profile = None;
        self.batch = None;
        self.previous.clear();
        self.offset = 0;
        self.select(0)
    }
}

impl Studio {
    pub(in crate::ui) fn create_collection_form(&mut self, cx: &mut Context<Self>) {
        self.documents.creating = true;
        cx.notify()
    }
    pub(super) fn init_documents(&mut self, cx: &mut Context<Self>) {
        if self.documents.name.is_empty() {
            self.documents.assign(self.table.clone())
        }
        if !self.documents.name.is_empty() && self.documents.batch.is_none() {
            self.read_documents(0, None, cx)
        }
    }
    fn read_documents(&mut self, offset: usize, message: Option<String>, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.documents.drafting() {
            return;
        }
        let db = self.source();
        let d = &self.documents;
        let name = d.name.clone();
        let filter = if offset == 0 && message.is_none() {
            value(&d.filter, cx)
        } else {
            d.loaded_filter.clone()
        };
        self.run(
            "读取文档",
            move |cancel| async move {
                let batch = docs::browse(&db, &name, &filter, offset, &cancel).await?;
                Ok((batch, filter))
            },
            move |s, (batch, filter), _| {
                let d = &mut s.documents;
                if offset == 0 {
                    d.previous.clear()
                } else if offset > d.offset {
                    d.previous.push(d.offset)
                } else if offset < d.offset {
                    d.previous.pop();
                }
                d.offset = offset;
                d.select(0);
                if d.loaded_filter != filter {
                    d.profile = None
                }
                d.loaded_filter = filter;
                d.batch = Some(batch);
                s.message = message;
            },
            cx,
        )
    }
    fn analyze_documents(&mut self, cx: &mut Context<Self>) {
        let db = self.source();
        let d = &self.documents;
        let n = d.samples;
        let name = d.name.clone();
        let filter = value(&d.filter, cx);
        self.run(
            "抽取样本并统计字段",
            move |cancel| async move { docs::analyze(&db, &name, &filter, n, &cancel).await },
            |s, p, _| {
                s.documents.profile = Some(p);
            },
            cx,
        )
    }
    fn start_document(
        &mut self,
        op: Write,
        duplicate: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active.config.read_only
            || self.views.contains(&self.documents.name)
            || self.busy.is_some()
        {
            return;
        }
        let d = &mut self.documents;
        let initial = if op == Write::Insert {
            let mut copy = if duplicate {
                d.current().cloned().unwrap_or_default()
            } else {
                Document::new()
            };
            copy.remove("_id");
            docs::editor_json(&copy).unwrap_or_else(|_| "{}".into())
        } else {
            d.json()
        };
        d.editing = Some(op);
        d.pending = None;
        self.error = None;
        self.message = None;
        d.editor = Some(cx.new(|cx| {
            EditorState::new(w, cx)
                .language("json")
                .searchable(true)
                .default_value(initial)
        }));
        if op == Write::Delete {
            self.prepare_document(cx)
        }
        cx.notify()
    }
    fn prepare_document(&mut self, cx: &mut Context<Self>) {
        let d = &mut self.documents;
        let (Some(op), Some(editor)) = (d.editing, d.editor.as_ref()) else {
            return;
        };
        let text = editor.read(cx).value().to_string();
        match Mutation::new(&d.name, op, d.current(), &text) {
            Ok(m) => {
                d.pending = Some(m);
                self.error = None
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
        cx.notify()
    }
    fn apply_document(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(m) = self.documents.pending.clone() else {
            return;
        };
        let db = self.source();
        let read_only = self.active.config.read_only;
        self.writing = true;
        self.run(
            m.action.label(),
            move |_| async move { m.apply(&db, read_only).await },
            |s, message, cx| {
                let d = &mut s.documents;
                d.select(0);
                d.profile = None;
                d.batch = None;
                let name = d.name.clone();
                s.data_changed(&name, cx);
                s.read_documents(0, Some(message), cx);
            },
            cx,
        )
    }
    fn edit_document_body(&self, op: Write, cx: &Context<Self>) -> Div {
        let d = &self.documents;
        let confirm = d.pending.is_some();
        let mut content = column().size_full().child(
            toolbar()
                .child(heading(I::Braces, op.label()))
                .child(separator())
                .child(cell(0., d.name.clone()))
                .when(confirm, |r| {
                    r.child(caption("请核对本次写入").text_color(warning()))
                }),
        );
        if let Some(editor) = &d.editor {
            content = content.child(
                div().p_2().min_h_0().flex_1().child(
                    Editor::new(editor)
                        .readonly(confirm)
                        .h(relative(1.))
                        .appearance(false)
                        .bordered(false)
                        .text_size(px(13.))
                        .line_height(relative(1.6))
                        .aria_label("扩展 JSON 文档"),
                ),
            )
        }
        let busy = self.busy.is_some();
        content.child(
            footer()
                .child(
                    caption(match op {
                        Write::Delete => "删除后无法撤销",
                        Write::Replace => "原始文档变化时停止写入",
                        Write::Insert => "可省略 _id，自动分配",
                    })
                    .truncate(),
                )
                .child(div().flex_1())
                .child(
                    tool("doc-discard", I::X, "取消")
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.documents.select(s.documents.selected);
                            s.error = None;
                            cx.notify()
                        })),
                )
                .when(confirm && op != Write::Delete, |f| {
                    f.child(
                        tool("doc-back", I::ArrowLeft, "继续编辑")
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.documents.pending = None;
                                s.error = None;
                                cx.notify()
                            })),
                    )
                })
                .child(
                    action_btn(
                        "doc-save",
                        if op == Write::Delete {
                            I::Trash
                        } else {
                            I::Save
                        },
                        if confirm {
                            match op {
                                Write::Delete => "确认删除",
                                Write::Replace => "确认替换",
                                Write::Insert => "确认插入",
                            }
                        } else {
                            "检查文档"
                        },
                    )
                    .disabled(busy || self.active.config.read_only)
                    .when(op == Write::Delete, |b| b.danger())
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if confirm {
                            s.apply_document(cx)
                        } else {
                            s.prepare_document(cx)
                        }
                    })),
                ),
        )
    }
    fn doc_tree(&self, doc: &Document, cx: &Context<Self>) -> Div {
        let closed = &self.documents.folded;
        let nodes = docs::tree(doc, closed);
        let mut rows = column();
        let count = nodes.len();
        for (i, node) in nodes.into_iter().enumerate() {
            let path = node.path;
            let copy = path.clone();
            let container = node.container;
            let collapsed = closed.contains(&path);
            rows = rows.child(
                table_row()
                    .id(("tree-node", i))
                    .h(px(33.))
                    .gap_1()
                    .when(container, |r| r.cursor_pointer().hover(|r| r.bg(hover())))
                    .child(
                        row()
                            .w(relative(0.36))
                            .min_w_0()
                            .gap_1()
                            .pl(px(node.depth.min(7) as f32 * 13.))
                            .child(div().w(px(14.)).when(container, |b| {
                                b.child(glyph(
                                    if collapsed {
                                        I::ChevronRight
                                    } else {
                                        I::ChevronDown
                                    },
                                    14.,
                                ))
                            }))
                            .child(cell(0., node.name).font_semibold()),
                    )
                    .child(cell(84., node.kind).text_color(muted()).text_xs())
                    .child(cell(0., node.value).text_color(if container { muted() } else { ink() }))
                    .child(
                        icon_btn(("copy-doc-path", i), I::Copy, "复制路径").on_click(cx.listener(
                            move |_, _, _, cx| {
                                cx.stop_propagation();
                                cx.write_to_clipboard(copy.clone().into())
                            },
                        )),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if !container {
                            return;
                        }
                        let fold = &mut s.documents.folded;
                        if !fold.remove(&path) {
                            fold.insert(path.clone());
                        }
                        cx.notify()
                    })),
            )
        }
        if count >= 1000 {
            rows = rows
                .child(table_row().child(caption("树视图最多显示 1,000 个节点，可切换至 JSON。")))
        }
        scroll_body(rows)
    }
    fn doc_browser(&mut self, compact: bool, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let d = &self.documents;
        let len = d.batch.as_ref().map_or(0, |b| b.docs.len());
        let more = d.batch.as_ref().is_some_and(|b| b.more);
        let next = d.offset + len;
        let prev = d.previous.last().copied().unwrap_or(0);
        let mut list = column().p_1().gap_1();
        if let Some(batch) = &d.batch {
            for (i, item) in batch.docs.iter().enumerate() {
                let title = item
                    .iter()
                    .find(|(k, v)| {
                        k.as_str() != "_id"
                            && matches!(
                                v,
                                mongodb::bson::Bson::String(_)
                                    | mongodb::bson::Bson::Int32(_)
                                    | mongodb::bson::Bson::Int64(_)
                            )
                    })
                    .map(|(k, v)| format!("{k} · {}", docs::short(v, 52)))
                    .unwrap_or_else(|| format!("文档 {}", d.offset + i + 1));
                let id = item
                    .get("_id")
                    .map(|v| docs::short(v, 52))
                    .unwrap_or_default();
                list = list.child(
                    column()
                        .id(("doc-item", i))
                        .px_2()
                        .py_1()
                        .gap_1()
                        .rounded_md()
                        .cursor_pointer()
                        .flex_shrink_0()
                        .when(i == d.selected, |r| r.bg(selected()).text_color(accent()))
                        .when(i != d.selected, |r| r.hover(|r| r.bg(hover())))
                        .child(div().truncate().child(title))
                        .child(caption(id).truncate())
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.documents.select(i);
                            cx.notify()
                        })),
                )
            }
        }
        let left = column()
            .h_full()
            .w(px(if compact { 174. } else { 213. }))
            .flex_shrink_0()
            .border_r_1()
            .border_color(line())
            .child(
                table_header()
                    .px_2()
                    .gap_1()
                    .child(
                        icon_btn("doc-prev", I::ChevronLeft, "上一页")
                            .disabled(d.offset == 0)
                            .on_click(
                                cx.listener(move |s, _, _, cx| s.read_documents(prev, None, cx)),
                            ),
                    )
                    .child(
                        cell(
                            0.,
                            if len > 0 {
                                format!("{} – {next}", d.offset + 1)
                            } else {
                                "0 条".into()
                            },
                        )
                        .text_center(),
                    )
                    .child(
                        icon_btn("doc-next", I::ChevronRight, "下一页")
                            .disabled(!more)
                            .on_click(
                                cx.listener(move |s, _, _, cx| s.read_documents(next, None, cx)),
                            ),
                    ),
            )
            .child(scroll_body(list));
        let readonly = self.active.config.read_only || self.views.contains(&d.name);
        let missing = d.current().is_none();
        let mode = d.mode;
        let mut right = column().h_full().flex_1().min_w_0();
        if !missing {
            right = right.child(
                table_header()
                    .gap_1()
                    .px_2()
                    .child(cell(0., format!("文档 {}", d.offset + d.selected + 1)))
                    .child(
                        tool("edit-doc", I::Pencil, "编辑")
                            .disabled(readonly)
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.start_document(Write::Replace, false, w, cx)
                            })),
                    )
                    .child(
                        tool("clone-doc", I::CopyPlus, "复制为新文档")
                            .disabled(readonly)
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.start_document(Write::Insert, true, w, cx)
                            })),
                    )
                    .child(icon_btn("copy-doc", I::Copy, "复制 JSON").on_click(
                        cx.listener(|s, _, _, cx| cx.write_to_clipboard(s.documents.json().into())),
                    ))
                    .child(
                        icon_btn("delete-doc", I::Trash, "删除文档")
                            .disabled(readonly)
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.start_document(Write::Delete, false, w, cx)
                            })),
                    ),
            );
        }
        let body = if let Some(doc) = d.current() {
            if mode == Mode::Tree {
                self.doc_tree(doc, cx)
            } else {
                let text = d.json();
                self.sql_preview(&text, w, cx)
            }
        } else {
            blank(I::Braces, "没有文档", "请检查筛选条件，或新增文档。")
        };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(left)
            .child(right.child(body))
    }

    fn doc_profile(&self, cx: &Context<Self>) -> Div {
        let d = &self.documents;
        let mut out = column().flex_1().min_h_0().child(
            toolbar()
                .child(field(&d.field_filter, "筛选字段路径", 0.))
                .child(caption("最多取样"))
                .child(choice(
                    "sample-docs",
                    92.,
                    d.samples.to_string(),
                    [100, 500, 1000, 5000]
                        .iter()
                        .map(usize::to_string)
                        .collect(),
                    cx,
                    |s, i, _, _| {
                        s.documents.samples = [100, 500, 1000, 5000][i];
                        s.documents.profile = None;
                    },
                ))
                .child(
                    tool("analyze-now", I::ScanLine, "分析结构")
                        .on_click(cx.listener(|s, _, _, cx| s.analyze_documents(cx))),
                ),
        );
        let Some(p) = &d.profile else {
            return out.child(blank(
                I::ScanLine,
                "字段分布",
                "读取筛选结果中的前 N 条，统计嵌套路径与值类型。",
            ));
        };
        let mut list = column();
        let filter = value(&d.field_filter, cx).to_lowercase();
        for (path, field) in &p.fields {
            if !path.to_lowercase().contains(&filter) {
                continue;
            }
            let types = field.counts.keys().cloned().collect::<Vec<_>>().join(" · ");
            let ratio = field.present as f32 / p.sample.max(1) as f32;
            list = list.child(
                table_row()
                    .child(cell(0., path.clone()).font_semibold())
                    .child(cell(126., types))
                    .child(
                        row()
                            .w(px(116.))
                            .gap_2()
                            .child(
                                div().w(px(58.)).h(px(5.)).rounded_full().bg(line()).child(
                                    div()
                                        .w(relative(ratio))
                                        .h_full()
                                        .bg(accent())
                                        .rounded_full(),
                                ),
                            )
                            .child(cell(0., format!("{:.0}%", ratio * 100.)).text_xs()),
                    )
                    .child(cell(53., field.nulls.to_string()))
                    .child(cell(0., field.example.clone()).text_color(muted())),
            )
        }
        out = out.child(
            table_header()
                .child(cell(0., "字段路径"))
                .child(cell(126., "BSON 类型"))
                .child(cell(116., "文档覆盖率"))
                .child(cell(53., "含空值"))
                .child(cell(0., "示例")),
        );
        out.child(scroll_body(list))
            .child(table_header().child(cell(
                0.,
                format!(
                    "{} 条文档 · {} 个字段路径{}",
                    p.sample,
                    p.fields.len(),
                    if p.cropped {
                        " · 部分深层路径已省略"
                    } else {
                        ""
                    }
                ),
            )))
    }
    fn index_body(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let d = &self.documents;
        let sql = docs::index_command(
            &d.name,
            &value(&d.keys, cx),
            &value(&d.index_name, cx),
            d.unique,
            d.sparse,
            &value(&d.ttl, cx),
        );
        let ttl = !value(&d.ttl, cx).trim().is_empty();
        let mut out = column().flex_1().min_h_0().child(
            section()
                .flex_shrink_0()
                .child(
                    row()
                        .gap_2()
                        .child(heading(I::Layers, "新建索引"))
                        .child(div().flex_1())
                        .child(tool("list-indexes-doc", I::List, "查看现有索引").on_click(
                            cx.listener(|s, _, w, cx| {
                                if let Ok(sql) = docs::editor_json(
                                    &mongodb::bson::doc! {"listIndexes":&s.documents.name},
                                ) {
                                    s.to_editor(sql, true, w, cx)
                                }
                            }),
                        )),
                )
                .child(
                    row()
                        .gap_2()
                        .child(field(&d.index_name, "索引名", 168.))
                        .child(field(&d.keys, "有序索引键", 0.)),
                )
                .child(
                    row()
                        .gap_2()
                        .child(switch("doc-unique", "唯一", d.unique).on_click(cx.listener(
                            |s, _, _, cx| {
                                s.documents.unique = !s.documents.unique;
                                cx.notify()
                            },
                        )))
                        .child(switch("doc-sparse", "稀疏", d.sparse).on_click(cx.listener(
                            |s, _, _, cx| {
                                s.documents.sparse = !s.documents.sparse;
                                cx.notify()
                            },
                        )))
                        .child(div().flex_1())
                        .child(caption("TTL"))
                        .child(field(&d.ttl, "过期秒数", 172.)),
                )
                .when(ttl, |b| {
                    b.child(
                        caption("TTL 会自动删除已到期的文档，请核对日期字段及过期时间。")
                            .text_color(warning()),
                    )
                }),
        );
        let body = match &sql {
            Ok(text) => self.sql_preview(text, w, cx),
            Err(e) => blank(I::Braces, "索引命令预览", &format!("{e:#}")),
        };
        out = out.child(body);
        out.child(self.sql_actions(sql.ok(), "index.json", cx))
    }
    pub(super) fn documents_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let d = &self.documents;
        if let Some(op) = d.editing {
            return self.edit_document_body(op, cx);
        }
        let mut bar = toolbar()
            .gap_1()
            .child(choice(
                "doc-collection",
                if compact { 130. } else { 185. },
                if d.name.is_empty() {
                    "选择集合".into()
                } else {
                    d.name.clone()
                },
                self.objects.clone(),
                cx,
                |s, i, _, cx| {
                    let d = &mut s.documents;
                    d.assign(s.objects[i].clone());
                    d.mode = Mode::Tree;
                    s.read_documents(0, None, cx)
                },
            ))
            .child(
                icon_btn("new-collection", I::Plus, "新建集合")
                    .disabled(self.active.config.read_only)
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.documents.creating = !s.documents.creating;
                        cx.notify()
                    })),
            )
            .child(separator());
        for (i, (kind, name)) in [
            (Mode::Tree, "树形"),
            (Mode::Json, "JSON"),
            (Mode::Analysis, "结构分析"),
            (Mode::Index, "索引"),
        ]
        .into_iter()
        .enumerate()
        {
            bar = bar.child(
                chip(("doc-type", i))
                    .when(d.mode == kind, |r| r.bg(selected()).text_color(accent()))
                    .child(name)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.busy.is_some() {
                            return;
                        }
                        s.documents.mode = kind;
                        s.error = None;
                        s.message = None;
                        if kind == Mode::Analysis
                            && s.documents.profile.is_none()
                            && !s.documents.name.is_empty()
                        {
                            s.analyze_documents(cx)
                        }
                        cx.notify()
                    })),
            )
        }
        bar = bar.child(div().flex_1()).child(
            action_btn("doc-new", I::Plus, "文档")
                .disabled(
                    d.name.is_empty()
                        || self.active.config.read_only
                        || self.views.contains(&d.name),
                )
                .on_click(cx.listener(|s, _, w, cx| s.start_document(Write::Insert, false, w, cx))),
        );
        let mut out = column().size_full().child(bar);
        if d.creating {
            out = out.child(toolbar().child(field(&d.new_name, "集合名称", 0.)).child(
                tool("doc-create-collection", I::SquareTerminal, "在查询中打开").on_click(
                    cx.listener(|s, _, w, cx| {
                        let name = value(&s.documents.new_name, cx);
                        match docs::collection(&name)
                            .and_then(|_| docs::editor_json(&mongodb::bson::doc! {"create":name}))
                        {
                            Ok(text) => s.to_editor(text, false, w, cx),
                            Err(e) => {
                                s.error = Some(format!("{e:#}"));
                                cx.notify()
                            }
                        }
                    }),
                ),
            ))
        }
        if d.name.is_empty() {
            return out.child(blank(
                I::Layers,
                "当前库没有集合",
                "点击集合选择器旁的加号，创建第一个集合。",
            ));
        }
        if d.mode != Mode::Index {
            out = out.child(
                toolbar()
                    .h(px(45.))
                    .child(field(&d.filter, "JSON 筛选条件", 0.))
                    .child(
                        tool("doc-read", I::RefreshCw, "应用筛选").on_click(cx.listener(
                            |s, _, _, cx| {
                                if s.documents.mode == Mode::Analysis {
                                    s.analyze_documents(cx)
                                } else {
                                    s.read_documents(0, None, cx)
                                }
                            },
                        )),
                    ),
            );
        }
        match d.mode {
            Mode::Analysis => out.child(self.doc_profile(cx)),
            Mode::Index => out.child(self.index_body(w, cx)),
            _ => out.child(self.doc_browser(compact, w, cx)),
        }
    }
}

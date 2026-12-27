use gpui_kit::component::Selectable as _;
use mongodb::bson::{Bson, Document};

use super::{
    mongo::{field, value},
    *,
};
use crate::{
    i18n::{by_locale, tf, tr},
    studio::mongo::{self as docs, Batch, Mutation, Profile, Write},
};

mod fields;
mod table;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Tree,
    Table,
    Json,
    Analysis,
}
enum Load {
    Filter,
    Page(usize),
    AfterWrite(usize, String),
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
    field: Option<fields::Draft>,
    columns: table::Columns,
    first_column: usize,
    column_filter: Entity<InputState>,
    editor: Option<Entity<EditorState>>,
    editing: Option<Write>,
    pending: Option<Mutation>,
    new_name: Entity<InputState>,
    creating: bool,
}
impl Documents {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            name: String::new(),
            filter: text_input(tr("筛选 JSON，例如 {\"city\":\"杭州\"}"), "", w, cx),
            loaded_filter: String::new(),
            mode: Mode::Tree,
            batch: None,
            offset: 0,
            selected: 0,
            previous: vec![],
            folded: BTreeSet::new(),
            profile: None,
            samples: 500,
            field_filter: text_input(tr("筛选字段路径"), "", w, cx),
            field: None,
            columns: table::Columns::default(),
            first_column: 0,
            column_filter: text_input(tr("筛选列名"), "", w, cx),
            editor: None,
            editing: None,
            pending: None,
            new_name: text_input(tr("集合名称"), "", w, cx),
            creating: false,
        }
    }
    pub(super) fn drafting(&self) -> bool {
        self.editing.is_some() || self.field.is_some()
    }
    fn current(&self) -> Option<&Document> {
        self.batch.as_ref()?.docs.get(self.selected)
    }
    fn select(&mut self, i: usize) {
        self.selected = i;
        self.folded.clear();
        self.field = None;
        self.editor = None;
        self.editing = None;
        self.pending = None
    }
    fn json(&self) -> String {
        self.current()
            .and_then(|d| docs::editor_json(d).ok())
            .unwrap_or_default()
    }
    pub(in crate::ui::studio) fn remove_view(&mut self, name: &str) {
        if self.name == name {
            self.assign(String::new());
        }
    }
    fn assign(&mut self, name: String) {
        self.name = name;
        self.profile = None;
        self.batch = None;
        self.previous.clear();
        self.first_column = 0;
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
            self.read_documents(Load::Filter, cx)
        }
    }
    fn read_documents(&mut self, load: Load, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.documents.drafting() {
            return;
        }
        let db = self.source();
        let d = &self.documents;
        let name = d.name.clone();
        let (offset, filter, message) = match load {
            Load::Filter => (0, value(&d.filter, cx), None),
            Load::Page(offset) => (offset, d.loaded_filter.clone(), None),
            Load::AfterWrite(offset, message) => (offset, d.loaded_filter.clone(), Some(message)),
        };
        let previous_id = message
            .as_ref()
            .and_then(|_| d.current()?.get("_id").cloned());
        let previous_row = d.selected;
        let feedback = message.clone();
        self.run(
            tr("读取文档"),
            move |cancel| async move {
                let batch = docs::browse(&db, &name, &filter, offset, &cancel)
                    .await
                    .with_context(|| {
                        feedback.map_or_else(
                            || tr("读取文档失败").to_owned(),
                            |ok| {
                                tf!(
                                    "{ok}。重新加载失败，请刷新列表",
                                    "{ok}. Could not reload. Refresh the list"
                                )
                            },
                        )
                    })?;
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
                let selected = previous_id.map_or(0, |id| {
                    batch
                        .docs
                        .iter()
                        .position(|doc| doc.get("_id") == Some(&id))
                        .unwrap_or_else(|| previous_row.min(batch.docs.len().saturating_sub(1)))
                });
                d.select(selected);
                if d.loaded_filter != filter {
                    d.first_column = 0;
                    d.profile = None
                }
                d.loaded_filter = filter;
                d.columns = table::Columns::from_batch(&batch);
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
            tr("抽取样本并统计字段"),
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
            w.focus(&self.focus, cx);
            self.prepare_document(cx)
        } else if let Some(editor) = &d.editor {
            w.focus(editor.read(cx).presentation().focus_handle(), cx);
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
            Err(e) => self.error = Some(error_text(&e)),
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
        let read_only = self.active.config.read_only || self.views.contains(&m.name);
        let offset = match m.action {
            Write::Insert => 0,
            Write::Delete
                if self
                    .documents
                    .batch
                    .as_ref()
                    .is_some_and(|b| b.docs.len() == 1) =>
            {
                self.documents.previous.last().copied().unwrap_or_default()
            }
            _ => self.documents.offset,
        };
        self.writing = true;
        self.run(
            m.action.label(),
            move |_| async move { m.apply(&db, read_only).await },
            move |s, message, cx| {
                let d = &mut s.documents;
                d.select(d.selected);
                d.profile = None;
                let name = d.name.clone();
                s.data_changed(&name, cx);
                s.read_documents(Load::AfterWrite(offset, message), cx);
                s.documents.batch = None;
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
                    r.child(caption(tr("请核对本次写入")).text_color(warning()))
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
                        .aria_label(tr("扩展 JSON 文档")),
                ),
            )
        }
        let busy = self.busy.is_some();
        content.child(
            footer()
                .child(footer_note(match op {
                    Write::Delete => tr("删除后无法撤销"),
                    Write::Replace => tr("原始文档变化时停止写入"),
                    Write::Insert => tr("可省略 _id，自动分配"),
                }))
                .child(
                    tool("doc-discard", I::X, tr("取消"))
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.documents.select(s.documents.selected);
                            s.error = None;
                            cx.notify()
                        })),
                )
                .when(confirm && op != Write::Delete, |f| {
                    f.child(
                        tool("doc-back", I::ArrowLeft, tr("继续编辑"))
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
                                Write::Delete => tr("确认删除"),
                                Write::Replace => tr("确认替换"),
                                Write::Insert => tr("确认插入"),
                            }
                        } else {
                            tr("检查文档")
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
        let cropped = nodes.cropped;
        for node in nodes.rows {
            rows = rows.child(self.tree_row(node, cx));
        }
        if cropped {
            rows = rows.child(table_row().child(caption(tr(
                "已省略部分过深或过长的字段，可切到 JSON 查看完整文档。"
            ))))
        }
        scroll_body(rows)
    }
    fn doc_actions(&self, cx: &Context<Self>) -> Div {
        let d = &self.documents;
        let readonly = self.active.config.read_only || self.views.contains(&d.name);
        let readonly = readonly || self.busy.is_some();
        table_header()
            .gap_1()
            .px_2()
            .when(d.mode == Mode::Table, |r| {
                r.child(self.doc_pager(cx)).child(separator())
            })
            .child(cell(
                0.,
                tf!("文档 {}", "Document {}", d.offset + d.selected + 1),
            ))
            .child(
                icon_btn("doc-add-field", I::Plus, tr("添加字段…"))
                    .disabled(readonly || d.current().is_none())
                    .on_click(cx.listener(|s, _, w, cx| s.add_field(w, cx))),
            )
            .child(
                tool("edit-doc", I::Braces, tr("编辑…"))
                    .disabled(readonly)
                    .on_click(
                        cx.listener(|s, _, w, cx| s.start_document(Write::Replace, false, w, cx)),
                    ),
            )
            .child(
                icon_btn("clone-doc", I::CopyPlus, tr("复制为新文档…"))
                    .disabled(readonly)
                    .on_click(
                        cx.listener(|s, _, w, cx| s.start_document(Write::Insert, true, w, cx)),
                    ),
            )
            .child(icon_btn("copy-doc", I::Copy, tr("复制 JSON")).on_click(
                cx.listener(|s, _, _, cx| cx.write_to_clipboard(s.documents.json().into())),
            ))
            .child(
                icon_btn("delete-doc", I::Trash, tr("删除文档"))
                    .disabled(readonly)
                    .on_click(
                        cx.listener(|s, _, w, cx| s.start_document(Write::Delete, false, w, cx)),
                    ),
            )
    }

    fn doc_pager(&self, cx: &Context<Self>) -> Div {
        let d = &self.documents;
        let len = d.batch.as_ref().map_or(0, |b| b.docs.len());
        let more = d.batch.as_ref().is_some_and(|b| b.more);
        let next = d.offset + len;
        let prev = d.previous.last().copied().unwrap_or(0);
        table_header()
            .px_2()
            .gap_1()
            .child(
                icon_btn("doc-prev", I::ChevronLeft, tr("上一页"))
                    .disabled(d.offset == 0)
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.read_documents(Load::Page(prev), cx)),
                    ),
            )
            .child(
                cell(
                    0.,
                    if len > 0 {
                        format!("{} – {next}", d.offset + 1)
                    } else {
                        tr("0 条").into()
                    },
                )
                .text_center(),
            )
            .child(
                icon_btn("doc-next", I::ChevronRight, tr("下一页"))
                    .disabled(!more)
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.read_documents(Load::Page(next), cx)),
                    ),
            )
    }
    fn doc_browser(&mut self, compact: bool, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let d = &self.documents;
        if d.mode == Mode::Table {
            return self.document_table(compact, cx);
        }
        let mode = d.mode;
        let mut list = column().p_1().gap_1();
        if let Some(batch) = &d.batch {
            for (i, item) in batch.docs.iter().enumerate() {
                let title = item
                    .iter()
                    .find(|(k, v)| {
                        k.as_str() != "_id"
                            && matches!(v, Bson::String(_) | Bson::Int32(_) | Bson::Int64(_))
                    })
                    .map(|(k, v)| format!("{k} · {}", docs::short(v, 52)))
                    .unwrap_or_else(|| tf!("文档 {}", "Document {}", d.offset + i + 1));
                let id = item
                    .get("_id")
                    .map(|v| docs::short(v, 52))
                    .unwrap_or_default();
                list = list.child(
                    column()
                        .id(("doc-item", i))
                        .map(pressable)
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
        let left = self
            .list_pane(if compact { 174. } else { 213. })
            .child(self.doc_pager(cx))
            .child(side_list(list, paper()));
        let mut right = column().flex_1().min_w_0().min_h_0();
        if d.current().is_some() {
            right = right.child(self.doc_actions(cx));
        }
        let body = if let Some(doc) = d.current() {
            if mode == Mode::Tree {
                self.doc_tree(doc, cx)
            } else {
                let text = d.json();
                self.sql_preview(&text, w, cx)
            }
        } else {
            blank(
                I::Braces,
                tr("没有文档"),
                tr("请检查筛选条件，或新增文档。"),
            )
        };
        self.split_panes().child(left).child(right.child(body))
    }

    fn doc_profile(&self, cx: &Context<Self>) -> Div {
        let d = &self.documents;
        let narrow = self.narrow_pane();
        let mut out = column().flex_1().min_h_0().child(
            self.page_toolbar()
                .child(field(&d.field_filter, tr("筛选字段路径"), 0.).min_w(px(110.)))
                .child(caption(tr("最多取样")))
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
                    tool("analyze-now", I::ScanLine, tr("分析结构"))
                        .on_click(cx.listener(|s, _, _, cx| s.analyze_documents(cx))),
                ),
        );
        let Some(p) = &d.profile else {
            return out.child(blank(
                I::ScanLine,
                tr("字段分布"),
                tr("读取筛选结果中的前 N 条，统计嵌套路径与值类型。"),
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
            let entry = if narrow {
                let note = format!("{types} · {}", field.example);
                table_row()
                    .h(STACKED_ROW)
                    .child(stacked(path.clone(), note))
            } else {
                table_row()
                    .child(cell(0., path.clone()).font_semibold())
                    .child(cell(126., types))
            };
            list = list.child(
                entry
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
                    .when(!narrow, |line| {
                        line.child(cell(0., field.example.clone()).text_color(muted()))
                    }),
            )
        }
        out = out.child(
            table_header()
                .child(cell(0., tr("字段路径")))
                .when(!narrow, |head| head.child(cell(126., tr("BSON 类型"))))
                .child(cell(116., tr("文档覆盖率")))
                .child(cell(53., tr("含空值")))
                .when(!narrow, |head| head.child(cell(0., tr("示例")))),
        );
        out.child(scroll_body(list))
            .child(table_header().child(cell(
                0.,
                tf!(
                    "{} 条文档 · {} 个字段路径{}",
                    "Documents: {} · Field paths: {}{}",
                    p.sample,
                    p.fields.len(),
                    if p.cropped {
                        tr(" · 部分深层路径已省略")
                    } else {
                        ""
                    }
                ),
            )))
    }
    pub(super) fn documents_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let d = &self.documents;
        if let Some(f) = &d.field {
            return self.field_body(f, cx);
        }
        if let Some(op) = d.editing {
            return self.edit_document_body(op, cx);
        }
        // The English labels do not fit a narrow page.
        let tight = self.half_width() || compact && by_locale(false, true);
        let mut bar = self
            .page_toolbar()
            .gap_1()
            .child(choice(
                "doc-collection",
                if self.narrow_pane() {
                    // The name takes the first line and the views go below it.
                    340.
                } else if compact {
                    130.
                } else {
                    185.
                },
                if d.name.is_empty() {
                    tr("选择集合").into()
                } else {
                    d.name.clone()
                },
                self.objects.clone(),
                cx,
                |s, i, _, cx| {
                    let d = &mut s.documents;
                    d.assign(s.objects[i].clone());
                    d.mode = Mode::Tree;
                    s.read_documents(Load::Filter, cx)
                },
            ))
            .child(
                icon_btn("new-collection", I::Plus, tr("新建集合"))
                    .disabled(self.active.config.read_only)
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.documents.creating = !s.documents.creating;
                        cx.notify()
                    })),
            )
            .when(!self.narrow_pane(), |bar| bar.child(separator()));
        for (kind, id, name) in [
            (Mode::Tree, "doc-tree", tr("树形")),
            (Mode::Table, "doc-table", tr("表格")),
            (Mode::Json, "doc-json", "JSON"),
            (Mode::Analysis, "doc-analysis", tr("结构分析")),
        ] {
            bar = bar.child(
                Button::new(id)
                    .small()
                    .ghost()
                    .px_2()
                    .selected(d.mode == kind)
                    .toggled(d.mode == kind)
                    .disabled(self.busy.is_some())
                    .when(d.mode == kind, |r| r.bg(selected()).text_color(accent()))
                    .label(name)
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
        bar = bar
            .child(
                compact_tool("doc-index", I::Layers, tr("设计…"), tight)
                    .tooltip(tr("管理索引、校验规则和视图"))
                    .disabled(d.name.is_empty() || self.busy.is_some())
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.design_collection(s.documents.name.clone(), w, cx)
                    })),
            )
            .child(div().flex_1())
            .child(
                if self.half_width() {
                    icon_btn("doc-new", I::Plus, tr("新建文档")).primary()
                } else {
                    action_btn("doc-new", I::Plus, by_locale(tr("文档"), "Document"))
                }
                .disabled(
                    d.name.is_empty()
                        || self.active.config.read_only
                        || self.views.contains(&d.name),
                )
                .on_click(cx.listener(|s, _, w, cx| s.start_document(Write::Insert, false, w, cx))),
            );
        let mut out = column().size_full().child(bar);
        if d.creating {
            out = out.child(
                toolbar()
                    .child(field(&d.new_name, tr("集合名称"), 0.))
                    .child(
                        tool(
                            "doc-create-collection",
                            I::SquareTerminal,
                            tr("在查询中打开"),
                        )
                        .on_click(cx.listener(|s, _, w, cx| {
                            let name = value(&s.documents.new_name, cx);
                            match docs::collection(&name).and_then(|_| {
                                docs::editor_json(&mongodb::bson::doc! {"create":name})
                            }) {
                                Ok(text) => s.to_editor(text, false, w, cx),
                                Err(e) => {
                                    s.error = Some(error_text(&e));
                                    cx.notify()
                                }
                            }
                        })),
                    ),
            )
        }
        if d.name.is_empty() {
            return out.child(blank(
                I::Layers,
                tr("当前库没有集合"),
                tr("点击集合选择器旁的加号，创建第一个集合。"),
            ));
        }
        out = out.child(
            toolbar()
                .h(px(45.))
                .child(field(&d.filter, tr("JSON 筛选条件"), 0.))
                .child(
                    compact_tool(
                        "doc-shell",
                        I::SquareTerminal,
                        "mongosh…",
                        self.narrow_pane(),
                    )
                    .tooltip(tr("在查询编辑器中打开当前筛选的 mongosh 简写"))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, w, cx| {
                        let d = &s.documents;
                        match docs::shell_query(&d.name, &value(&d.filter, cx)) {
                            Ok(text) => s.to_editor(text, false, w, cx),
                            Err(e) => {
                                s.error = Some(error_text(&e));
                                cx.notify();
                            }
                        }
                    })),
                )
                .child(
                    tool("doc-read", I::RefreshCw, tr("应用筛选")).on_click(cx.listener(
                        |s, _, _, cx| {
                            if s.documents.mode == Mode::Analysis {
                                s.analyze_documents(cx)
                            } else {
                                s.read_documents(Load::Filter, cx)
                            }
                        },
                    )),
                ),
        );
        match d.mode {
            Mode::Analysis => out.child(self.doc_profile(cx)),
            _ => out.child(self.doc_browser(compact, w, cx)),
        }
    }
}

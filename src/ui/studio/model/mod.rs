//! Local model workspace. Drafts survive closing the tool within a session.
//! No database is mutated here. SQL is handed to the standard editor.
use std::cell::RefCell;

use dbtools::{
    library::{Library, Snapshot},
    model::{self, Collection, Document, FileKind, Level, Naming, Role, Script},
};

use super::*;
mod canvas;
mod edit;
mod storage;

pub(in crate::ui) type Drafts = Rc<RefCell<HashMap<String, Document>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Diagram,
    Subset,
    Fields,
    Links,
    Standards,
    Sql,
}
impl Stage {
    const ALL: [(Self, &'static str); 5] = [
        (Self::Diagram, "关系图"),
        (Self::Fields, "字段"),
        (Self::Links, "关系与索引"),
        (Self::Standards, "模型设置"),
        (Self::Sql, "SQL 与比较"),
    ];
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Open,
    New,
    Refresh,
    Reverse,
    Subset,
    Import,
    SaveCopy,
    Json,
    Svg,
    Png,
    Pdf,
    Remove,
}
pub(super) struct Model {
    cache: Drafts,
    scope: String,
    book: Option<Snapshot<Collection>>,
    doc: Document,
    dirty: bool,
    initialized: bool,
    history: Vec<Document>,
    redo: Vec<Document>,
    current: usize,
    stage: Stage,
    zoom: f32,
    initial_scale: bool,
    pan: ScrollHandle,
    editing: Option<usize>,
    pending_reset: bool,
    pending_name: bool,
    table_name: Entity<InputState>,
    column_name: Entity<InputState>,
    column_type: Entity<InputState>,
    nullable: bool,
    primary: bool,
    note: Entity<InputState>,
    title: Entity<InputState>,
    index: Entity<InputState>,
    index_fields: Vec<usize>,
    unique: bool,
    link_col: usize,
    other: usize,
    foreign: usize,
    on_delete: usize,
    term: Entity<InputState>,
    meaning: Entity<InputState>,
    naming: Naming,
    prefix: Entity<InputState>,
    output: Option<Script>,
    script_target: DatabaseKind,
    compare: Option<usize>,
    details: bool,
    pending_delete: bool,
}
const ACTIONS: [&str; 4] = ["NO ACTION", "CASCADE", "SET NULL", "RESTRICT"];
const TYPES: [&str; 13] = [
    "INTEGER",
    "BIGINT",
    "VARCHAR(255)",
    "TEXT",
    "DECIMAL(12,2)",
    "REAL",
    "BOOLEAN",
    "DATE",
    "TIMESTAMP",
    "JSON",
    "BLOB",
    "UUID",
    "DATETIME",
];
impl Model {
    pub(super) fn new(
        config: &ConnectionConfig,
        cache: Drafts,
        w: &mut Window,
        cx: &mut Context<Studio>,
    ) -> Self {
        let scope = serde_json::to_string(&(
            &config.id,
            &config.kind,
            &config.host,
            &config.port,
            &config.database,
            &config.schema,
            &config.sqlite_path,
            &config.username,
            config.is_demo,
        ))
        .unwrap_or_default();
        let name = format!("{} 模型", config.name);
        let init = Document::blank(name.clone(), config.kind.clone());
        Self {
            cache,
            scope,
            book: None,
            doc: init,
            dirty: false,
            initialized: false,
            history: vec![],
            redo: vec![],
            current: 0,
            stage: Stage::Diagram,
            zoom: 1.,
            initial_scale: true,
            pan: ScrollHandle::new(),
            editing: None,
            pending_reset: true,
            pending_name: true,
            table_name: text_input("表名", "", w, cx),
            column_name: text_input("字段名称", "", w, cx),
            column_type: text_input("字段类型", "TEXT", w, cx),
            nullable: true,
            primary: false,
            title: text_input("本地模型名称", &name, w, cx),
            note: text_input("实体备注或业务说明", "", w, cx),
            index: text_input("索引名称", "", w, cx),
            index_fields: vec![],
            unique: false,
            link_col: 0,
            other: 0,
            foreign: 0,
            on_delete: 0,
            term: text_input("表名或字段名", "", w, cx),
            meaning: text_input("逻辑名称", "", w, cx),
            prefix: text_input("表名前缀，可留空", "", w, cx),
            naming: Naming::Snake,
            output: None,
            script_target: config.kind.clone(),
            compare: None,
            details: false,
            pending_delete: false,
        }
    }
    fn remember(&mut self) {
        self.history.push(self.doc.clone());
        if self.history.len() > 24 {
            self.history.remove(0);
        }
        self.redo.clear();
        self.dirty = true;
        self.output = None;
    }
    fn select(&mut self, i: usize) {
        self.current = i.min(self.doc.entities.len().saturating_sub(1));
        self.editing = None;
        self.link_col = 0;
        self.other = if self.current == 0 && self.doc.entities.len() > 1 {
            1
        } else {
            0
        };
        self.foreign = 0;
        self.on_delete = 0;
        self.index_fields.clear();
        self.pending_reset = true;
        self.pending_delete = false;
    }
    fn open(&mut self, doc: Document, dirty: bool) {
        self.doc = doc;
        self.select(0);
        self.stage = Stage::Diagram;
        self.initial_scale = true;
        self.pan = ScrollHandle::new();
        self.output = None;
        self.dirty = dirty;
        self.pending_name = true;
        self.compare = None;
    }
    fn replace(&mut self, doc: Document, dirty: bool) {
        self.remember();
        self.open(doc, dirty)
    }
    fn undo(&mut self, redo: bool) {
        if redo {
            if let Some(next) = self.redo.pop() {
                self.history.push(self.doc.clone());
                self.open(next, true)
            }
        } else if let Some(prev) = self.history.pop() {
            self.redo.push(self.doc.clone());
            self.open(prev, true)
        }
    }
    fn reset_inputs(&mut self, w: &mut Window, cx: &mut Context<Studio>) {
        if self.pending_name {
            self.pending_name = false;
            let name = self.doc.name.clone();
            self.title.update(cx, |i, cx| i.set_value(name, w, cx));
        }
        if !self.pending_reset {
            return;
        }
        self.pending_reset = false;
        let entity = self.doc.entities.get(self.current);
        let column = entity.and_then(|e| self.editing.and_then(|i| e.table.columns.get(i)));
        self.nullable = column.is_none_or(|c| c.nullable && !c.primary_key);
        self.primary = column.is_some_and(|c| c.primary_key);
        for (state, value) in [
            (
                &self.table_name,
                entity.map_or("", |e| e.table.name.as_str()),
            ),
            (&self.note, entity.map_or("", |e| e.note.as_str())),
            (&self.column_name, column.map_or("", |c| c.name.as_str())),
            (
                &self.column_type,
                column.map_or("TEXT", |c| c.data_type.as_str()),
            ),
            (&self.index, ""),
        ] {
            state.update(cx, |i, cx| i.set_value(value.to_owned(), w, cx))
        }
    }
}
impl Drop for Model {
    fn drop(&mut self) {
        if self.initialized {
            if self.dirty {
                self.cache
                    .borrow_mut()
                    .insert(self.scope.clone(), self.doc.clone());
            } else {
                self.cache.borrow_mut().remove(&self.scope);
            }
        }
    }
}
fn engine_list() -> Vec<DatabaseKind> {
    use DatabaseKind::*;
    vec![Sqlite, Postgres, Mysql, SqlServer]
}
fn names<T: Copy>(list: &[T], f: impl Fn(T) -> &'static str) -> Vec<String> {
    list.iter().map(|&v| f(v).into()).collect()
}
fn input(state: &Entity<InputState>, name: &'static str, width: f32) -> Div {
    div()
        .when(width > 0., |r| r.w(px(width)))
        .when(width <= 0., |r| r.flex_1().min_w_0())
        .child(Input::new(state).small().aria_label(name))
}
impl Studio {
    fn revise(
        &mut self,
        edit: impl FnOnce(&mut Document) -> anyhow::Result<()>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let mut next = self.model.doc.clone();
        let ok = match edit(&mut next).and_then(|_| next.validate()) {
            Ok(()) => {
                self.model.remember();
                self.model.doc = next;
                self.message = None;
                self.error = None;
                true
            }
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                false
            }
        };
        cx.notify();
        ok
    }
    fn model_table_choice(&self, width: f32, cx: &Context<Self>) -> AnyElement {
        let m = &self.model;
        let list = m.doc.table_names();
        let title = list
            .get(m.current)
            .cloned()
            .unwrap_or_else(|| "选择表".into());
        choice(
            "current-model-table",
            width,
            title,
            list,
            cx,
            |s, i, _, _| {
                s.model.select(i);
                if s.model.stage == Stage::Diagram {
                    s.model.center_selected()
                }
            },
        )
    }
    fn model_stage(&mut self, stage: Stage, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.model.stage = stage;
        self.model.pending_delete = false;
        self.error = None;
        self.message = None;
        if stage == Stage::Sql && self.model.output.is_none() {
            self.make_script()
        }
        cx.notify()
    }
    fn model_menu(&self, cx: &Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
        let m = &self.model;
        let docs = m
            .book
            .as_ref()
            .map(|b| {
                b.data
                    .documents
                    .iter()
                    .map(|d| d.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let can_delete = docs.contains(&m.doc.name);
        let empty = m.doc.entities.is_empty();
        let dirty = m.dirty;
        let raw = m.doc.name.clone();
        let name = if raw.chars().count() > 10 {
            format!("{}…", raw.chars().take(9).collect::<String>())
        } else {
            raw
        };
        Button::new("model-menu")
            .small()
            .label(format!("{}{}", name, if dirty { " •" } else { "" }))
            .dropdown_caret(true)
            .disabled(self.busy.is_some())
            .dropdown_menu(move |mut menu, _, _| {
                let button = |label: String, icon: I, act: Action, i: usize| {
                    let owner = owner.clone();
                    PopupMenuItem::new(label)
                        .icon(glyph(icon, 15.))
                        .on_click(move |_, _, app| {
                            let _ = owner.update(app, |s, cx| s.model_action(act, i, cx));
                        })
                };
                menu = menu
                    .min_w(px(204.))
                    .max_h(px(398.))
                    .scrollable(true)
                    .item(button("新建空白模型".into(), I::Plus, Action::New, 0))
                    .item(button(
                        "从当前数据库生成".into(),
                        I::Database,
                        Action::Reverse,
                        0,
                    ))
                    .item(button(
                        "选择表生成…".into(),
                        I::ListChecks,
                        Action::Subset,
                        0,
                    ))
                    .item(
                        button("合并最新库结构".into(), I::RefreshCw, Action::Refresh, 0)
                            .disabled(empty),
                    )
                    .item(button(
                        "导入 SQL 或 JSON…".into(),
                        I::FileUp,
                        Action::Import,
                        0,
                    ))
                    .item(button(
                        "另存为副本".into(),
                        I::CopyPlus,
                        Action::SaveCopy,
                        0,
                    ));
                if !docs.is_empty() {
                    menu = menu.separator().label("本地模型");
                    for (i, name) in docs.iter().enumerate() {
                        menu = menu.item(button(name.clone(), I::Network, Action::Open, i))
                    }
                }
                menu.separator()
                    .label("导出")
                    .item(button("模型 JSON".into(), I::Braces, Action::Json, 0))
                    .item(button("SVG 矢量图".into(), I::FileDown, Action::Svg, 0).disabled(empty))
                    .item(button("PNG 图片".into(), I::FileDown, Action::Png, 0).disabled(empty))
                    .item(button("PDF 文档".into(), I::FileDown, Action::Pdf, 0).disabled(empty))
                    .separator()
                    .item(
                        button("移除已保存模型…".into(), I::Trash, Action::Remove, 0)
                            .disabled(!can_delete)
                            .danger(),
                    )
            })
            .into_any_element()
    }
    pub(super) fn model_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if !self.model.initialized {
            return column()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(caption("正在准备模型工作区"))
                .when(self.busy.is_none(), |r| {
                    r.child(
                        tool("retry-model", I::RefreshCw, "重新加载")
                            .on_click(cx.listener(|s, _, _, cx| s.init_model(cx))),
                    )
                });
        }
        self.model.reset_inputs(w, cx);
        let m = &self.model;
        let mut top = toolbar()
            .gap_1()
            .px_2()
            .child(self.model_menu(cx))
            .child(separator());
        for (i, (stage, label)) in Stage::ALL.into_iter().enumerate() {
            let title = if compact && stage == Stage::Sql {
                "SQL"
            } else if compact && stage == Stage::Standards {
                "设置"
            } else {
                label
            };
            top = top.child(
                chip(("model-page", i))
                    .when(stage == m.stage, |e| e.bg(selected()).text_color(accent()))
                    .child(title)
                    .on_click(cx.listener(move |s, _, _, cx| s.model_stage(stage, cx))),
            );
        }
        let disabled = self.busy.is_some();
        top = top
            .child(div().flex_1())
            .child(
                icon_btn("undo-model", I::Undo2, "撤销模型修改")
                    .disabled(disabled || m.history.is_empty())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.model.undo(false);
                        s.error = None;
                        cx.notify()
                    })),
            )
            .child(
                icon_btn("redo-model", I::Redo2, "重做")
                    .disabled(disabled || m.redo.is_empty())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.model.undo(true);
                        s.error = None;
                        cx.notify()
                    })),
            )
            .child(
                action_btn("save-model", I::Save, "保存")
                    .disabled(disabled)
                    .on_click(cx.listener(|s, _, _, cx| s.save_model(false, cx))),
            );
        let mut out = column().size_full().child(top);
        if m.pending_delete {
            out = out.child(
                toolbar()
                    .child(caption("移除本地保存的模型？当前内容会保留为草稿。"))
                    .child(div().flex_1())
                    .child(
                        tool("keep-model", I::X, "取消").on_click(cx.listener(|s, _, _, cx| {
                            s.model.pending_delete = false;
                            cx.notify()
                        })),
                    )
                    .child(
                        tool("remove-model", I::Trash, "确认移除")
                            .on_click(cx.listener(|s, _, _, cx| s.persist_model(true, cx))),
                    ),
            )
        }
        match m.stage {
            Stage::Subset => out.child(self.table_picker(cx)).child(
                footer()
                    .child(caption("仅读取选中表的结构，外部关联将在脚本中提示。").truncate())
                    .child(div().flex_1())
                    .child(
                        tool("model-subset-cancel", I::X, "取消")
                            .on_click(cx.listener(|s, _, _, cx| s.model_stage(Stage::Diagram, cx))),
                    )
                    .child(
                        tool("model-subset-merge", I::RefreshCw, "合并")
                            .disabled(disabled || self.picker.empty() || m.doc.entities.is_empty())
                            .on_click(cx.listener(|s, _, _, cx| s.read_subset(true, cx))),
                    )
                    .child(
                        action_btn("model-subset-read", I::Network, "生成新模型")
                            .disabled(disabled || self.picker.empty())
                            .on_click(cx.listener(|s, _, _, cx| s.read_subset(false, cx))),
                    ),
            ),
            Stage::Diagram => out.child(self.model_diagram(compact, w, cx)),
            Stage::Fields => out.child(self.model_fields(compact, cx)),
            Stage::Links => out.child(self.model_links(compact, cx)),
            Stage::Standards => out.child(self.model_settings(compact, cx)),
            Stage::Sql => out.child(self.model_sql(compact, w, cx)),
        }
    }
}

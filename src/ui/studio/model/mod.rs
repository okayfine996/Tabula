//! Local model workspace. Drafts survive closing the tool within a session.
//! No database is mutated here. SQL is handed to the standard editor.
use dbtools::{
    graphics::FileKind,
    library::{Library, Snapshot},
    model::{self, Collection, Document, Level, Naming, Notation, Role, Script},
};
use gpui_kit::component::Selectable as _;

use super::*;
use crate::i18n::{by_locale, tf, tr};
mod bulk;
mod canvas;
mod diagrams;
mod drafts;
mod edit;
mod links;
mod storage;

pub(in crate::ui) use drafts::Drafts;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Diagram,
    Subset,
    Fields,
    Links,
    Standards,
    Sql,
}
impl Stage {
    const ALL: [Self; 5] = [
        Self::Diagram,
        Self::Fields,
        Self::Links,
        Self::Standards,
        Self::Sql,
    ];

    /// The full name, and the one on the tab. All tabs fit on one row with the other commands.
    fn names(self, short: bool) -> (&'static str, &'static str) {
        let same = |name| (name, name);
        match self {
            Self::Diagram | Self::Subset => same(tr("关系图")),
            Self::Fields => same(by_locale(tr("字段"), "Columns")),
            Self::Links => (
                tr("关系与索引"),
                by_locale(
                    tr("关系与索引"),
                    if short { "Relations" } else { "Relationships" },
                ),
            ),
            Self::Standards if short => (tr("模型设置"), tr("设置")),
            Self::Standards => (tr("模型设置"), by_locale(tr("模型设置"), "Settings")),
            Self::Sql if short => (tr("SQL 与比较"), "SQL"),
            Self::Sql => same(tr("SQL 与比较")),
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Open,
    New,
    Refresh,
    Promote,
    Reverse,
    Subset,
    Import,
    SaveCopy,
    Json,
    Svg,
    Png,
    Pdf,
    AllPdf,
    Remove,
}
pub(super) struct Model {
    cache: Drafts,
    slot: Option<drafts::Slot>,
    scope: String,
    book: Option<Snapshot<Collection>>,
    doc: Document,
    dirty: bool,
    initialized: bool,
    history: Vec<(Document, Option<usize>)>,
    redo: Vec<(Document, Option<usize>)>,
    sheet: Option<usize>,
    inspector: Option<diagrams::Inspector>,
    overview: bool,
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
    column_default: Entity<InputState>,
    column_comment: Entity<InputState>,
    nullable: bool,
    primary: bool,
    show_grid: bool,
    allow_drop_sync: bool,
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
    bulk: bulk::Bulk,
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
        let name = tf!("{} 模型", "{} model", config.name);
        let init = Document::blank(name.clone(), config.kind.clone());
        Self {
            cache,
            slot: None,
            scope,
            book: None,
            doc: init,
            dirty: false,
            initialized: false,
            sheet: None,
            inspector: None,
            overview: false,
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
            table_name: text_input(tr("表名"), "", w, cx),
            column_name: text_input(tr("字段名称"), "", w, cx),
            column_type: text_input(tr("字段类型"), "TEXT", w, cx),
            column_default: text_input(tr("默认值（可留空）"), "", w, cx),
            column_comment: text_input(tr("列注释（可留空）"), "", w, cx),
            nullable: true,
            primary: false,
            show_grid: true,
            allow_drop_sync: false,
            title: text_input(tr("本地模型名称"), &name, w, cx),
            note: text_input(tr("实体备注或业务说明"), "", w, cx),
            index: text_input(tr("索引名称"), "", w, cx),
            index_fields: vec![],
            unique: false,
            link_col: 0,
            other: 0,
            foreign: 0,
            on_delete: 0,
            term: text_input(tr("表名或字段名"), "", w, cx),
            meaning: text_input(tr("逻辑名称"), "", w, cx),
            prefix: text_input(tr("表名前缀，可留空"), "", w, cx),
            naming: Naming::Snake,
            bulk: bulk::Bulk::new(w, cx),
            output: None,
            script_target: config.kind.clone(),
            compare: None,
            details: false,
            pending_delete: false,
        }
    }
    fn remember(&mut self) {
        self.history.push((self.doc.clone(), self.sheet));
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
        self.sheet = None;
        self.inspector = None;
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
        let (from, to) = if redo {
            (&mut self.redo, &mut self.history)
        } else {
            (&mut self.history, &mut self.redo)
        };
        if let Some((doc, sheet)) = from.pop() {
            to.push((self.doc.clone(), self.sheet));
            self.open(doc, true);
            self.select_sheet(sheet);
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
            (
                &self.column_default,
                column
                    .and_then(|c| c.default_value.as_deref())
                    .unwrap_or(""),
            ),
            (
                &self.column_comment,
                column.and_then(|c| c.comment.as_deref()).unwrap_or(""),
            ),
            (&self.index, ""),
        ] {
            state.update(cx, |i, cx| i.set_value(value.to_owned(), w, cx))
        }
    }
}
impl Drop for Model {
    fn drop(&mut self) {
        if self.dirty
            && let (Some(slot), Some(book)) = (&mut self.slot, &self.book)
        {
            slot.park(self.doc.clone(), book);
        }
    }
}

impl Studio {
    pub(in crate::ui) fn dirty_model(&self) -> bool {
        self.model.dirty
    }
}

fn engine_list() -> Vec<DatabaseKind> {
    use DatabaseKind::*;
    vec![
        Sqlite, Postgres, Mysql, MariaDb, SqlServer, Oracle, Snowflake,
    ]
}
fn names<T: Copy>(list: &[T], f: impl Fn(T) -> &'static str) -> Vec<String> {
    list.iter().map(|&v| f(v).into()).collect()
}
fn input(state: &Entity<InputState>, name: &'static str, width: f32) -> Div {
    div()
        .when(width > 0., |r| r.w(px(width)))
        .when(width <= 0., |r| r.flex_1().min_w_0())
        .child(text_field(state).aria_label(name))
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
                self.error = Some(error_text(&e));
                false
            }
        };
        cx.notify();
        ok
    }
    fn model_table_choice(&self, width: f32, cx: &Context<Self>) -> AnyElement {
        let m = &self.model;
        let visible = m.visible_tables();
        let list = visible
            .iter()
            .filter_map(|&i| m.doc.entities.get(i).map(|e| e.table.name.clone()))
            .collect();
        let title = m
            .doc
            .entities
            .get(m.current)
            .filter(|_| visible.contains(&m.current))
            .map(|e| e.table.name.clone())
            .unwrap_or_else(|| tr("选择表").into());
        choice(
            "current-model-table",
            width,
            title,
            list,
            cx,
            move |s, i, _, _| {
                let Some(&table) = visible.get(i) else {
                    return;
                };
                s.model.select(table);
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
        if stage == Stage::Diagram {
            self.model.ensure_visible();
        }
        self.model.pending_delete = false;
        self.error = None;
        self.message = None;
        if stage == Stage::Sql && self.model.output.is_none() {
            self.make_script()
        }
        cx.notify()
    }
    fn model_menu(&self, short: bool, cx: &Context<Self>) -> AnyElement {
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
        let empty = m.doc.entities.is_empty() && m.doc.notes.is_empty() && m.doc.pages.is_empty();
        let has_sheets = !m.doc.pages.is_empty();
        let dirty = m.dirty;
        let highest = m.doc.level == Level::Physical;
        let raw = m.doc.name.clone();
        let limit = if short { 7 } else { 10 };
        let name = if raw.chars().count() > limit {
            format!("{}…", raw.chars().take(limit - 1).collect::<String>())
        } else {
            raw
        };
        let connected = self.scope.connected;
        Button::new("model-menu")
            .small()
            .tooltip(m.doc.name.clone())
            .accessibility_label(tf!("模型 · {}", "Model · {}", m.doc.name))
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
                    .item(button(tr("新建空白模型").into(), I::Plus, Action::New, 0))
                    .item(
                        button(
                            tr("从当前数据库生成").into(),
                            I::Database,
                            Action::Reverse,
                            0,
                        )
                        .disabled(!connected),
                    )
                    .item(
                        button(tr("选择表生成…").into(), I::ListChecks, Action::Subset, 0)
                            .disabled(!connected),
                    )
                    .item(
                        button(
                            tr("合并最新库结构").into(),
                            I::RefreshCw,
                            Action::Refresh,
                            0,
                        )
                        .disabled(empty || !connected),
                    )
                    .item(
                        button(tr("提升模型层级").into(), I::ArrowUp, Action::Promote, 0)
                            .disabled(highest),
                    )
                    .item(button(
                        tr("导入 SQL 或 JSON…").into(),
                        I::FileUp,
                        Action::Import,
                        0,
                    ))
                    .item(button(
                        tr("另存为副本").into(),
                        I::CopyPlus,
                        Action::SaveCopy,
                        0,
                    ));
                if !docs.is_empty() {
                    menu = menu.separator().label(tr("本地模型"));
                    for (i, name) in docs.iter().enumerate() {
                        menu = menu.item(button(name.clone(), I::Network, Action::Open, i))
                    }
                }
                menu.separator()
                    .label(tr("导出"))
                    .item(button(tr("模型 JSON").into(), I::Braces, Action::Json, 0))
                    .item(
                        button(tr("SVG 矢量图").into(), I::FileDown, Action::Svg, 0)
                            .disabled(empty),
                    )
                    .item(
                        button(tr("PNG 图片").into(), I::FileDown, Action::Png, 0).disabled(empty),
                    )
                    .item(
                        button(tr("当前图页 PDF…").into(), I::FileDown, Action::Pdf, 0)
                            .disabled(empty),
                    )
                    .item(
                        button(tr("全部图页 PDF…").into(), I::FileDown, Action::AllPdf, 0)
                            .disabled(!has_sheets),
                    )
                    .separator()
                    .item(
                        button(tr("移除已保存模型…").into(), I::Trash, Action::Remove, 0)
                            .disabled(!can_delete)
                            .danger(),
                    )
            })
            .into_any_element()
    }
    /// Whether the toolbars use short labels and icons, so that each of them stays on one line.
    fn short_labels(&self, w: &Window) -> bool {
        let room = if self.place == host::Place::Tab {
            930.
        } else {
            // The list of tools is beside the page.
            1130.
        };
        self.frame_size(w).0 < room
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
                .child(caption(tr("正在准备模型工作区")))
                .when(self.busy.is_none(), |r| {
                    r.child(
                        tool("retry-model", I::RefreshCw, tr("重新加载"))
                            .on_click(cx.listener(|s, _, _, cx| s.init_model(cx))),
                    )
                });
        }
        if let Some(inspector) = &self.model.inspector {
            return self.diagram_inspector(inspector, cx);
        }
        self.model.reset_inputs(w, cx);
        let short = self.short_labels(w);
        let m = &self.model;
        let mut stages = row().gap_1();
        for stage in Stage::ALL {
            let (name, title) = stage.names(short);
            stages = stages.child(
                Button::new(SharedString::from(format!("model-page-{stage:?}")))
                    .small()
                    .ghost()
                    .label(title)
                    .accessibility_label(name)
                    .disabled(self.busy.is_some())
                    .selected(stage == m.stage)
                    .toggled(stage == m.stage)
                    .when(stage == m.stage, |e| e.bg(selected()).text_color(accent()))
                    .on_click(cx.listener(move |s, _, _, cx| s.model_stage(stage, cx))),
            );
        }
        let disabled = self.busy.is_some();
        let commands = row()
            .gap_1()
            .child(
                icon_btn("undo-model", I::Undo2, tr("撤销模型修改"))
                    .disabled(disabled || m.history.is_empty())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.model.undo(false);
                        s.error = None;
                        cx.notify()
                    })),
            )
            .child(
                icon_btn("redo-model", I::Redo2, tr("重做"))
                    .disabled(disabled || m.redo.is_empty())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.model.undo(true);
                        s.error = None;
                        cx.notify()
                    })),
            )
            .child(
                action_btn("save-model", I::Save, tr("保存"))
                    .disabled(disabled)
                    .on_click(cx.listener(|s, _, _, cx| s.save_model(false, cx))),
            );
        // The stages take a line of their own when the page is too narrow for one toolbar.
        let bar = toolbar().gap_1().px_2().child(self.model_menu(short, cx));
        let top = if self.half_width() {
            column()
                .flex_shrink_0()
                .child(bar.child(div().flex_1()).child(commands))
                .child(toolbar().px_2().child(stages))
        } else {
            bar.when(!short, |bar| bar.child(separator()))
                .child(stages)
                .child(div().flex_1())
                .child(commands)
        };
        let mut out = column().size_full().child(top);
        if m.pending_delete {
            out = out.child(
                toolbar()
                    .child(caption(tr("移除本地保存的模型？当前内容会保留为草稿。")))
                    .child(div().flex_1())
                    .child(tool("keep-model", I::X, tr("取消")).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.model.pending_delete = false;
                            cx.notify()
                        },
                    )))
                    .child(
                        tool("remove-model", I::Trash, tr("确认移除"))
                            .on_click(cx.listener(|s, _, _, cx| s.persist_model(true, cx))),
                    ),
            )
        }
        match m.stage {
            Stage::Subset => out.child(self.table_picker(cx)).child(
                footer()
                    .child(footer_note(tr(
                        "仅读取选中表的结构，外部关联将在脚本中提示。",
                    )))
                    .child(
                        tool("model-subset-cancel", I::X, tr("取消"))
                            .on_click(cx.listener(|s, _, _, cx| s.model_stage(Stage::Diagram, cx))),
                    )
                    .child(
                        tool("model-subset-merge", I::RefreshCw, tr("合并"))
                            .disabled(disabled || self.picker.empty() || m.doc.entities.is_empty())
                            .on_click(cx.listener(|s, _, _, cx| s.read_subset(true, cx))),
                    )
                    .child(
                        action_btn("model-subset-read", I::Network, tr("生成新模型"))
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

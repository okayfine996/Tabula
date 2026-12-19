use super::*;

impl Render for SidebarDockPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.workspace
            .update(cx, |s, cx| {
                s.sidebar(&self.object_scroll, &mut self.tree, window, cx)
            })
            .unwrap_or_else(|_| div())
    }
}

#[derive(Clone, Copy)]
enum Group {
    Table,
    View,
    Index,
    Function,
}
impl Group {
    fn icon(self) -> I {
        match self {
            Self::Table => I::Table2,
            Self::View => I::PanelsTopLeft,
            Self::Index => I::ListTree,
            Self::Function => I::SquareFunction,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Table => "表",
            Self::View => "视图",
            Self::Index => "索引",
            Self::Function => "函数",
        }
    }
}
enum Node {
    Header(Group, bool, Option<usize>),
    Object(Group, String),
    Hint(&'static str),
}

impl Node {
    fn can_open(&self) -> bool {
        matches!(self, Self::Object(Group::Table | Group::View, _))
    }
}

fn move_cursor(nodes: &[Node], current: Option<usize>, down: bool) -> Option<usize> {
    if down {
        let start = current.map_or(0, |i| (i + 1).min(nodes.len()));
        (start..nodes.len())
            .chain(0..start)
            .find(|&i| nodes[i].can_open())
    } else {
        let end = current.unwrap_or(nodes.len()).min(nodes.len());
        (end..nodes.len())
            .chain(0..end)
            .rev()
            .find(|&i| nodes[i].can_open())
    }
}

// SidebarDockPanel observes the whole workspace, including grid scrolling.
// Rebuild the projection only if the catalog or the visible groups changed.
#[derive(PartialEq, Eq)]
struct TreeKey {
    kind: Option<DatabaseKind>,
    revision: u64,
    grouped: bool,
    membership: u64,
    loading: bool,
    expanded: [bool; 4],
    filter: String,
}

#[derive(Default)]
pub(super) struct TreeCache {
    key: Option<TreeKey>,
    nodes: Rc<Vec<Node>>,
}

impl TreeCache {
    fn visible(&mut self, workspace: &Workspace, filter: String) -> Rc<Vec<Node>> {
        let key = TreeKey {
            kind: workspace.active.as_ref().map(|a| a.config.kind.clone()),
            revision: workspace.catalog_revision,
            grouped: workspace.collections.filter.is_some(),
            membership: workspace.collections.revision,
            loading: workspace.object_catalog_loading,
            expanded: [
                workspace.tables_expanded,
                workspace.views_expanded,
                workspace.indexes_expanded,
                workspace.functions_expanded,
            ],
            filter,
        };
        if self.key.as_ref() != Some(&key) {
            let objects = workspace.objects.lock();
            let views = workspace.object_views.lock();
            let indexes = workspace.object_indexes.lock();
            let functions = workspace.object_functions.lock();
            let filtered;
            let objects: &[String] = if let Some(members) = workspace.collections.included() {
                filtered = objects
                    .iter()
                    .filter(|n| members.contains(n.as_str()))
                    .cloned()
                    .collect::<Vec<_>>();
                &filtered
            } else {
                &objects
            };
            self.nodes = Rc::new(key.project(
                &views,
                [
                    (Group::Table, objects, workspace.tables_loaded),
                    (Group::View, objects, workspace.tables_loaded),
                    (Group::Index, &indexes, workspace.indexes_loaded),
                    (Group::Function, &functions, workspace.functions_loaded),
                ],
            ));
            self.key = Some(key);
        }
        self.nodes.clone()
    }
}

impl TreeKey {
    fn project(
        &self,
        views: &BTreeSet<String>,
        groups: [(Group, &[String], bool); 4],
    ) -> Vec<Node> {
        let query = self.filter.trim();
        let mut nodes = Vec::new();
        for ((group, items, loaded), expanded) in groups.into_iter().zip(self.expanded) {
            if self.grouped && !matches!(group, Group::Table | Group::View)
                || matches!(self.kind, Some(DatabaseKind::Redis)) && !matches!(group, Group::Table)
                || matches!(self.kind, Some(DatabaseKind::MongoDb))
                    && matches!(group, Group::Function)
            {
                continue;
            }
            let open = expanded || !query.is_empty();
            let header = nodes.len();
            nodes.push(Node::Header(group, open, None));
            let mut count = 0;
            for name in items {
                let belongs = match group {
                    Group::Table => !views.contains(name),
                    Group::View => views.contains(name),
                    _ => true,
                };
                if !belongs || !fuzzy_match(query, name) {
                    continue;
                }
                count += 1;
                if open {
                    nodes.push(Node::Object(group, name.clone()));
                }
            }
            if count == 0 && (!query.is_empty() || self.grouped) {
                nodes.pop();
                continue;
            }
            nodes[header] = Node::Header(group, open, loaded.then_some(count));
            if open && count == 0 {
                nodes.push(Node::Hint(if self.loading && !loaded {
                    "正在加载…"
                } else {
                    "暂无对象"
                }));
            }
        }
        if nodes.is_empty() {
            nodes.push(Node::Hint(if self.loading {
                "正在加载…"
            } else if self.grouped && query.is_empty() {
                "此分组暂无可用对象"
            } else {
                "没有匹配的对象"
            }));
        }
        nodes
    }
}

impl Workspace {
    pub(super) fn search_objects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active.is_none() {
            self.open_palette(true, window, cx);
            return;
        }
        if self.editing_cell.is_some() {
            *self.notice.lock() = "请先完成当前单元格编辑".into();
            cx.notify();
            return;
        }
        self.sidebar_history_tab = false;
        // A palette command is deliberately moving focus out of the editor.
        self.overlay_was_open = false;
        if !self.is_open(DockPlacement::Left, cx) {
            self.toggle_panel(DockPlacement::Left, window, cx);
        }
        {
            let input = &self.fields.object_filter;
            input.update(cx, |state, cx| {
                state.focus(window, cx);
                state.select_all(window, cx);
            });
        }
        cx.notify();
    }

    fn sidebar(
        &self,
        scroll: &UniformListScrollHandle,
        tree: &mut TreeCache,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let history = self.sidebar_history_tab;
        let tabs = row()
            .flex_shrink_0()
            .h(px(38.))
            .px(px(12.))
            .gap(px(18.))
            .border_b_1()
            .border_color(line())
            .children(
                [
                    ("sidebar-databases", "数据库", I::Database, false),
                    ("sidebar-history", "历史", I::ClockArrowLeft, true),
                ]
                .into_iter()
                .map(|(id, title, icon, active)| {
                    let selected = history == active;
                    row()
                        .id(id)
                        .gap(px(6.))
                        .px_1()
                        .h_full()
                        .cursor_pointer()
                        .text_size(px(13.))
                        .font_medium()
                        .text_color(if selected { accent() } else { muted() })
                        .border_b_2()
                        .border_color(if selected { accent() } else { panel() })
                        .hover(|s| s.text_color(accent()))
                        .child(glyph(icon, 15.))
                        .child(title)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.sidebar_history_tab = active;
                            cx.notify();
                        }))
                }),
            )
            .child(div().flex_1())
            .when(!history, |bar| {
                bar.child(
                    icon_btn("refresh-objects", I::RefreshCw, "刷新数据库对象")
                        .disabled(self.active.is_none() || self.object_catalog_loading)
                        .on_click(cx.listener(|s, _, _, cx| s.refresh_objects(cx))),
                )
            })
            .when(history, |bar| {
                bar.child(
                    icon_btn("only-favorites", I::Star, "只看收藏")
                        .when(self.history_favorites_only, |b| {
                            b.text_color(warning()).bg(hover())
                        })
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.history_favorites_only = !s.history_favorites_only;
                            cx.notify();
                        })),
                )
            });
        let mut sidebar = column()
            .size_full()
            .bg(panel())
            .text_color(ink())
            .overflow_hidden()
            .child(tabs);
        if history {
            return sidebar.child(self.history_sidebar(cx));
        }
        let active = self.active.as_ref().map(|a| &a.config);
        let mut connections = column().gap_1().py_2().px_2();
        let mut folders = Vec::new();
        for config in &self.configs {
            if !folders.contains(&config.folder) {
                folders.push(config.folder.clone());
            }
        }
        for folder in folders {
            if let Some(name) = &folder {
                let target = name.clone();
                let group = name.clone();
                let collapsed = self.collapsed_connection_folders.contains(name);
                connections = connections.child(
                    chip(format!("folder-{name}"))
                        .w_full()
                        .child(glyph(
                            if collapsed {
                                I::ChevronRight
                            } else {
                                I::ChevronDown
                            },
                            13.,
                        ))
                        .child(glyph(I::Folder, 15.))
                        .child(div().truncate().child(name.clone()))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if !s.collapsed_connection_folders.remove(&group) {
                                s.collapsed_connection_folders.insert(group.clone());
                            }
                            cx.notify();
                        }))
                        .drag_over::<String>(|s, _, _, _| s.bg(selected()))
                        .on_drop(cx.listener(move |s, source: &String, _, cx| {
                            s.move_connection_to_folder(source, &target, cx)
                        })),
                );
                if collapsed {
                    continue;
                }
            }
            for (i, c) in self
                .configs
                .iter()
                .enumerate()
                .filter(|(_, c)| c.folder == folder)
            {
                let current = active.is_some_and(|a| a.id == c.id);
                let id = c.id.clone();
                let owner = cx.entity();
                let menu_owner = owner.clone();
                let context_owner = owner.clone();
                let label = if c.is_demo {
                    "SQLite · 内存示例".to_owned()
                } else {
                    format!("{} · {}", engine_name(&c.kind), c.environment)
                };
                connections = connections.child(
                    row()
                        .id(("connection", i))
                        .group("connection")
                        .h(px(52.))
                        .flex_shrink_0()
                        .rounded(px(8.))
                        .px_2()
                        .gap_2()
                        .when(current, |r| r.bg(paper()).border_1().border_color(line()))
                        .when(!current, |r| r.hover(|s| s.bg(hover())))
                        .cursor_pointer()
                        .child(
                            row()
                                .size(px(29.))
                                .flex_shrink_0()
                                .justify_center()
                                .rounded(px(7.))
                                .bg(tone(0xeaf1fd, 0x273750))
                                .child(engine_icon(&c.kind)),
                        )
                        .child(
                            column()
                                .flex_1()
                                .gap(px(1.))
                                .overflow_hidden()
                                .child(
                                    row()
                                        .gap_2()
                                        .child(
                                            div()
                                                .truncate()
                                                .font_semibold()
                                                .text_size(px(13.))
                                                .child(c.name.clone()),
                                        )
                                        .when(current, |r| {
                                            r.child(dot(environment_color(&c.environment)))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(muted())
                                        .truncate()
                                        .child(label),
                                ),
                        )
                        .child(
                            icon_btn(("conn-menu", i), I::Ellipsis, "连接操作")
                                .size(px(23.))
                                .dropdown_menu(move |m, _, cx| {
                                    Self::connection_menu(&menu_owner, i, m, cx)
                                }),
                        )
                        .on_drag(id.clone(), |_, _, _, cx| cx.new(|_| Empty))
                        .drag_over::<String>(|s, _, _, _| s.bg(selected()))
                        .on_drop(cx.listener(move |s, source: &String, _, cx| {
                            s.reorder_connection_before(source, &id, cx)
                        }))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            if current {
                                return;
                            }
                            if s.configs.get(i).is_some_and(|c| c.is_demo) {
                                s.open_demo(w, cx);
                            } else {
                                s.connect(i, cx);
                            }
                        }))
                        .context_menu(move |m, _, cx| {
                            Self::connection_menu(&context_owner, i, m, cx)
                        }),
                );
            }
        }
        sidebar = sidebar.child(
            div()
                .max_h(px(if active.is_some() { 179. } else { 380. }))
                .flex_shrink_0()
                .child(connections.overflow_y_scrollbar()),
        );
        sidebar = if let Some(config) = active {
            let input = &self.fields.object_filter;
            let filter = input.read(cx).value().to_string();
            let searching = !filter.trim().is_empty() && input.focus_handle(cx).is_focused(window);
            let nodes = tree.visible(self, filter);
            let cursor = self
                .object_cursor
                .filter(|&i| nodes.get(i).is_some_and(Node::can_open))
                .or_else(|| {
                    if searching {
                        nodes.iter().position(Node::can_open)
                    } else {
                        None
                    }
                });
            let list = self.object_list(nodes.clone(), cursor, scroll, cx);
            let list_scroll = scroll.clone();
            let title = config
                .schema
                .as_deref()
                .or(self.active_schema.as_deref())
                .unwrap_or_else(|| database_name(config))
                .to_owned();
            let title = if config.kind == DatabaseKind::Redis {
                use crate::config::redis::{Mode, Options};
                match Options::parse(config.uri_options.as_deref()).map(|opts| opts.mode) {
                    Ok(Mode::Cluster) => format!("DB {title} · Cluster"),
                    Ok(Mode::Sentinel { service, .. }) => format!("DB {title} · {service}"),
                    _ => format!("DB {title}"),
                }
            } else {
                title
            };
            sidebar
                .when_some(self.collections.filter.as_ref(), |c, g| {
                    c.child(
                        chip("active-group")
                            .h(px(27.))
                            .mx_3()
                            .my_1()
                            .gap_1()
                            .bg(selected())
                            .text_color(accent())
                            .child(glyph(
                                if *g == crate::studio::collections::Group::Starred {
                                    I::Star
                                } else {
                                    I::Folder
                                },
                                14.,
                            ))
                            .child(div().flex_1().truncate().child(g.label().to_string()))
                            .child(glyph(I::X, 14.))
                            .on_click(cx.listener(|s, _, _, cx| s.show_group(None, cx))),
                    )
                })
                .child(
                    div()
                        .mx_3()
                        .mt_1()
                        .mb_2()
                        .capture_key_down(cx.listener(
                            move |s, event: &KeyDownEvent, window, cx| {
                                let key = &event.keystroke;
                                let modifiers = key.modifiers;
                                if modifiers.platform
                                    || modifiers.control
                                    || modifiers.alt
                                    || modifiers.function
                                    || s.has_overlay()
                                    || s.fields.object_filter.read(cx).is_composing()
                                {
                                    return;
                                }
                                match key.key.as_str() {
                                    "up" | "down" if !modifiers.shift => {
                                        let Some(next) =
                                            move_cursor(&nodes, cursor, key.key == "down")
                                        else {
                                            return;
                                        };
                                        s.object_cursor = Some(next);
                                        list_scroll.scroll_to_item(next, ScrollStrategy::Nearest);
                                        cx.notify();
                                    }
                                    "enter" => {
                                        let Some(Node::Object(group, name)) =
                                            cursor.and_then(|i| nodes.get(i))
                                        else {
                                            return;
                                        };
                                        if modifiers.shift {
                                            s.open_structure_tab(
                                                name,
                                                matches!(group, Group::View),
                                                window,
                                                cx,
                                            );
                                        } else {
                                            s.open_sidebar_table(name, window, cx);
                                        }
                                    }
                                    _ => return,
                                }
                                window.prevent_default();
                                cx.stop_propagation();
                            },
                        ))
                        .child(
                            Input::new(input)
                                .small()
                                .h(px(30.))
                                .aria_label("搜索数据库对象")
                                .prefix(glyph(I::Search, 14.).text_color(muted()))
                                .cleanable(true),
                        ),
                )
                .child(
                    row()
                        .h(px(33.))
                        .flex_shrink_0()
                        .pl(px(16.))
                        .pr_2()
                        .gap_2()
                        .child(glyph(I::Database, 15.).text_color(accent()))
                        .child(
                            div()
                                .truncate()
                                .flex_1()
                                .font_semibold()
                                .text_size(px(13.))
                                .child(title),
                        )
                        .child(self.group_menu(cx))
                        .when(
                            !matches!(config.kind, DatabaseKind::MongoDb | DatabaseKind::Redis),
                            |r| r.child(self.database_file_menu(cx)),
                        )
                        .child(
                            icon_btn(
                                "new-table",
                                I::Plus,
                                match config.kind {
                                    DatabaseKind::MongoDb => "新建集合",
                                    DatabaseKind::Redis => "新建键",
                                    _ => "新建表",
                                },
                            )
                            .disabled(config.read_only)
                            .on_click(cx.listener(|s, _, w, cx| {
                                if s.active
                                    .as_ref()
                                    .is_some_and(|a| a.config.kind == DatabaseKind::MongoDb)
                                {
                                    s.show_tool(studio::Page::Documents, None, w, cx);
                                    if let Some(p) = &s.studio {
                                        p.update(cx, |s, cx| s.create_collection_form(cx));
                                    }
                                } else if s
                                    .active
                                    .as_ref()
                                    .is_some_and(|a| a.config.kind == DatabaseKind::Redis)
                                {
                                    s.show_tool(studio::Page::Redis, None, w, cx);
                                    if let Some(p) = &s.studio {
                                        p.update(cx, |s, cx| s.new_key_form(w, cx));
                                    }
                                } else {
                                    s.open_ddl_designer(true, w, cx)
                                }
                            })),
                        ),
                )
                .child(list)
        } else {
            sidebar.child(div().flex_1())
        };
        let owner = cx.entity();
        sidebar.child(
            row()
                .flex_shrink_0()
                .gap_1()
                .h(px(48.))
                .border_t_1()
                .border_color(line())
                .px_2()
                .child(
                    chip("new-connection")
                        .flex_1()
                        .h(px(32.))
                        .text_color(accent())
                        .child(glyph(I::DatabasePlus, 16.))
                        .child("新建连接")
                        .on_click(cx.listener(|s, _, w, cx| s.new_connection(w, cx))),
                )
                .child(
                    icon_btn("connection-tools", I::Ellipsis, "管理连接")
                        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |m, _, _| {
                            m.item(item(
                                &owner,
                                "导入、导出与同步",
                                I::ArrowLeftRight,
                                |s, w, cx| s.preferences(2, w, cx),
                            ))
                            .item(item(
                                &owner,
                                "打开示例商店",
                                I::Database,
                                |s, w, cx| s.open_demo(w, cx),
                            ))
                        }),
                ),
        )
    }

    fn connection_menu(owner: &Entity<Self>, index: usize, menu: PopupMenu, cx: &App) -> PopupMenu {
        let Some(config) = owner.read(cx).configs.get(index).cloned() else {
            return menu;
        };
        let active = owner
            .read(cx)
            .active
            .as_ref()
            .is_some_and(|a| a.config.id == config.id);
        let mut menu = menu.min_w(px(190.)).label(config.name.clone());
        if active {
            menu = menu.item(item(owner, "断开连接", I::Unplug, |s, _, cx| {
                s.disconnect(cx);
            }));
        } else {
            menu = menu.item(item(owner, "连接", I::Plug, move |s, w, cx| {
                if s.configs.get(index).is_some_and(|c| c.is_demo) {
                    s.open_demo(w, cx);
                } else {
                    s.connect(index, cx);
                }
            }));
        }
        if config.is_demo {
            return menu.item(item(
                owner,
                "打开示例查询",
                I::SquareTerminal,
                |s, w, cx| s.open_demo(w, cx),
            ));
        }
        if config.kind != DatabaseKind::Sqlite {
            let target = config.clone();
            menu = menu.item(item(
                owner,
                "使用临时密码连接…",
                I::KeyRound,
                move |s, _, cx| s.prompt_login(target.clone(), false, false, cx),
            ));
        }
        menu.item(item(owner, "测试连接", I::Activity, move |s, _, cx| {
            s.test_connection(index, cx)
        }))
        .item(item(owner, "编辑连接", I::Pencil, move |s, w, cx| {
            s.edit_connection(&config, w, cx)
        }))
        .item(item(owner, "复制连接", I::Copy, move |s, _, cx| {
            s.duplicate_connection(index, cx)
        }))
        .separator()
        .item(
            item(owner, "移除连接…", I::Trash, move |s, _, cx| {
                s.remove_connection_id = s.configs.get(index).map(|c| c.id.clone());
                cx.notify();
            })
            .danger(),
        )
    }

    fn object_list(
        &self,
        nodes: Rc<Vec<Node>>,
        cursor: Option<usize>,
        scroll: &UniformListScrollHandle,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected_table = self
            .query_tabs
            .get(self.active_tab_index)
            .and_then(QueryTab::object)
            .filter(|(source, _)| {
                self.active
                    .as_ref()
                    .is_some_and(|a| source.matches(&a.config))
            })
            .map(|(_, table)| table.to_owned());
        let owner = cx.entity();
        let kind = self.active.as_ref().map(|a| a.config.kind.clone());
        let list = uniform_list("object-browser", nodes.len(), move |range, _, app| {
            range
                .map(|ix| match &nodes[ix] {
                    Node::Header(group, open, count) => {
                        let group = *group;
                        let owner = owner.clone();
                        chip(("object-category", ix))
                            .w_full()
                            .h(px(30.))
                            .gap(px(7.))
                            .pl(px(13.))
                            .child(
                                glyph(
                                    if *open {
                                        I::ChevronDown
                                    } else {
                                        I::ChevronRight
                                    },
                                    13.,
                                )
                                .text_color(muted()),
                            )
                            .child(
                                glyph(if *open { I::FolderOpen } else { I::Folder }, 15.)
                                    .text_color(muted()),
                            )
                            .child(div().flex_1().child(match (&kind, group) {
                                (Some(DatabaseKind::MongoDb), Group::Table) => "集合",
                                (Some(DatabaseKind::Redis), Group::Table) => "键",
                                _ => group.label(),
                            }))
                            .when_some(*count, |r, n| {
                                r.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(muted())
                                        .pr_1()
                                        .child(n.to_string()),
                                )
                            })
                            .on_click(move |_, _, app| {
                                owner.update(app, |s, cx| {
                                    match group {
                                        Group::Table => s.toggle_object_category(
                                            ObjectCatalogCategory::Tables,
                                            cx,
                                        ),
                                        Group::View => {
                                            s.views_expanded = !s.views_expanded;
                                            if s.views_expanded && !s.tables_loaded {
                                                s.load_object_category(
                                                    ObjectCatalogCategory::Tables,
                                                    cx,
                                                );
                                            }
                                        }
                                        Group::Index => s.toggle_object_category(
                                            ObjectCatalogCategory::Indexes,
                                            cx,
                                        ),
                                        Group::Function => s.toggle_object_category(
                                            ObjectCatalogCategory::Functions,
                                            cx,
                                        ),
                                    }
                                    cx.notify();
                                })
                            })
                            .into_any_element()
                    }
                    Node::Object(group, name) => {
                        let pointed = cursor == Some(ix);
                        let current = cursor.is_none() && selected_table.as_ref() == Some(name);
                        let is_view = matches!(group, Group::View);
                        let clickable = matches!(group, Group::Table | Group::View);
                        let name = name.clone();
                        let menu_name = name.clone();
                        let owner = owner.clone();
                        let menu_owner = owner.clone();
                        let row = row()
                            .id(("db-object", ix))
                            .h(px(30.))
                            .w_full()
                            .pl(px(37.))
                            .pr_2()
                            .gap(px(8.))
                            .rounded(px(6.))
                            .text_size(px(13.))
                            .text_color(if current { accent() } else { subtext() })
                            .when(current, |r| r.bg(selected()).font_medium())
                            .when(pointed, |r| r.bg(hover()).text_color(ink()).font_medium())
                            .child(
                                glyph(
                                    match (&kind, group) {
                                        (Some(DatabaseKind::MongoDb), Group::Table) => I::Braces,
                                        (Some(DatabaseKind::Redis), Group::Table) => I::KeyRound,
                                        _ => group.icon(),
                                    },
                                    14.,
                                )
                                .text_color(if current {
                                    accent()
                                } else {
                                    muted()
                                }),
                            )
                            .child(div().truncate().flex_1().child(name.clone()))
                            .when(
                                clickable
                                    && owner.read(app).collections.saved.data.stars.contains(&name),
                                |b| b.child(glyph(I::Star, 13.).text_color(warning())),
                            )
                            .when(pointed, |r| {
                                r.child(glyph(I::CornerDownLeft, 13.).text_color(accent()))
                            });
                        if !clickable {
                            let ty = if matches!(group, Group::Function) {
                                crate::studio::object::Kind::Function
                            } else {
                                crate::studio::object::Kind::Index
                            };
                            let supported = owner.read(app).active.as_ref().is_some_and(|a| {
                                crate::studio::object::Kind::available(&a.config.kind).contains(&ty)
                            });
                            if !supported {
                                return row.into_any_element();
                            }
                            return row
                                .cursor_pointer()
                                .hover(|r| r.bg(hover()).text_color(ink()))
                                .on_click(move |_, w, app| {
                                    owner.update(app, |s, cx| {
                                        s.show_tool_target(
                                            studio::Page::Objects,
                                            None,
                                            Some((ty, name.clone())),
                                            w,
                                            cx,
                                        )
                                    })
                                })
                                .into_any_element();
                        }
                        row.cursor_pointer()
                            .when(!current, |r| r.hover(|s| s.bg(hover()).text_color(ink())))
                            .on_click(move |_, w, app| {
                                owner.update(app, |s, cx| s.open_sidebar_table(&name, w, cx))
                            })
                            .context_menu(move |menu, w, app| {
                                Self::table_menu(
                                    menu,
                                    &menu_owner,
                                    menu_name.clone(),
                                    is_view,
                                    w,
                                    app,
                                )
                            })
                            .into_any_element()
                    }
                    Node::Hint(text) => row()
                        .h(px(30.))
                        .pl(px(39.))
                        .text_xs()
                        .text_color(muted())
                        .child(*text)
                        .into_any_element(),
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(scroll)
        .size_full();
        div()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .px_2()
            .child(list)
    }

    pub(super) fn nosql_menu(
        mut menu: PopupMenu,
        owner: &Entity<Self>,
        kind: &DatabaseKind,
        table: &str,
        view: bool,
    ) -> PopupMenu {
        use studio::Page;
        let mut pages = vec![
            Page::Redis,
            Page::Channels,
            Page::RedisBackup,
            Page::Documents,
            Page::Mongo,
            Page::Profile,
            Page::Charts,
        ];
        if !view {
            pages.push(Page::MongoBackup)
        }
        for page in pages.into_iter().filter(|p| p.supported(kind)) {
            let (label, icon, _) = page.info();
            let name = table.to_owned();
            menu = menu.item(item(owner, label, icon, move |s, w, cx| {
                s.show_tool(page, Some(name.clone()), w, cx)
            }))
        }
        let copy = table.to_owned();
        menu = menu
            .separator()
            .item(item(owner, "复制名称", I::Copy, move |_, _, cx| {
                cx.write_to_clipboard(copy.clone().into())
            }));
        if *kind == DatabaseKind::MongoDb {
            let name = table.to_owned();
            menu = menu.item(item(
                owner,
                "生成删除集合命令…",
                I::Trash,
                move |s, w, cx| {
                    if let Ok(json) =
                        serde_json::to_string_pretty(&serde_json::json!({"drop":name}))
                    {
                        s.open_sql_copy(&json, w, cx)
                    }
                },
            ))
        }
        menu
    }

    fn table_menu(
        menu: PopupMenu,
        owner: &Entity<Self>,
        table: String,
        view: bool,
        w: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        if let Some(kind) = owner
            .read(cx)
            .active
            .as_ref()
            .map(|a| a.config.kind.clone())
            && matches!(kind, DatabaseKind::MongoDb | DatabaseKind::Redis)
        {
            let data = table.clone();
            let menu = menu.min_w(px(200.)).label(table.clone()).item(item(
                owner,
                "打开数据",
                I::Table2,
                move |s, w, cx| s.open_sidebar_table(&data, w, cx),
            ));
            let menu = Self::membership_menu(menu, owner, &table, w, cx);
            return Self::nosql_menu(menu, owner, &kind, &table, view);
        }
        let data = table.clone();
        let structure = table.clone();
        let copy = table.clone();
        let ddl = table.clone();
        let mut menu = menu
            .min_w(px(192.))
            .label(table.clone())
            .item(item(owner, "打开数据", I::Table2, move |s, w, cx| {
                s.open_sidebar_table(&data, w, cx)
            }))
            .item(item(
                owner,
                "查看结构与 DDL",
                I::Columns3,
                move |s, w, cx| s.open_structure_tab(&structure, view, w, cx),
            ));
        menu = Self::membership_menu(menu, owner, &table, w, cx)
            .submenu_with_icon(Some(glyph(I::LayoutGrid, 15.)), "数据库工具", w, cx, {
                let owner = owner.clone();
                let name = table.clone();
                move |mut submenu, _, cx| {
                    use studio::Page;
                    let Some(db) = owner
                        .read(cx)
                        .active
                        .as_ref()
                        .map(|a| a.config.kind.clone())
                    else {
                        return submenu;
                    };
                    let mut list = vec![
                        Page::Mongo,
                        Page::Documents,
                        Page::Query,
                        Page::Objects,
                        Page::Model,
                        Page::Profile,
                        Page::Charts,
                        Page::Search,
                    ];
                    if !view {
                        list.extend([
                            Page::MongoBackup,
                            Page::Transfer,
                            Page::Bulk,
                            Page::Compare,
                            Page::Synthesis,
                            Page::Maintenance,
                        ]);
                    }
                    for page in list.into_iter().filter(|p| p.supported(&db)) {
                        let (label, icon, _) = page.info();
                        let name = name.clone();
                        submenu = submenu.item(item(&owner, label, icon, move |s, w, cx| {
                            let target = (page == Page::Objects).then(|| {
                                use crate::studio::object::Kind;
                                (if view { Kind::View } else { Kind::Table }, name.clone())
                            });
                            s.show_tool_target(page, Some(name.clone()), target, w, cx)
                        }));
                    }
                    submenu
                }
            })
            .separator()
            .item(item(owner, "复制名称", I::Copy, move |_, _, cx| {
                cx.write_to_clipboard(copy.clone().into())
            }))
            .item(item(owner, "复制 DDL", I::FileCode, move |s, _, cx| {
                s.copy_definition(ddl.clone(), view, cx)
            }))
            .separator();
        menu = menu.submenu_with_icon(Some(glyph(I::Download, 15.)), "导出整表", w, cx, {
            let table = table.clone();
            let owner = owner.clone();
            move |menu, _, cx| Self::table_export_options(&owner, &table, menu, cx)
        });
        if !view {
            let truncate = table.clone();
            menu = menu
                .separator()
                .item(
                    item(owner, "清空表…", I::Eraser, move |s, _, cx| {
                        s.confirm_table_action(truncate.clone(), false, cx)
                    })
                    .danger(),
                )
                .item(
                    item(owner, "删除表…", I::Trash, move |s, _, cx| {
                        s.confirm_table_action(table.clone(), true, cx)
                    })
                    .danger(),
                );
        }
        menu
    }

    fn copy_definition(&self, table: String, view: bool, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            return;
        };
        let db = if matches!(
            active.config.kind,
            DatabaseKind::Postgres | DatabaseKind::Odbc
        ) {
            active.config.schema.clone().unwrap_or_default()
        } else {
            database_name(&active.config).to_owned()
        };
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    if view {
                        active.driver.describe_view(&db, &table).await
                    } else {
                        active
                            .driver
                            .describe_table(&db, &table)
                            .await
                            .map(|s| s.ddl)
                    }
                })
                .await
                .and_then(|r| r);
            let _ = this.update(cx, |s, cx| {
                *s.notice.lock() = match result {
                    Ok(ddl) => {
                        cx.write_to_clipboard(ddl.into());
                        "已复制 DDL".into()
                    }
                    Err(e) => format!("无法读取 DDL · {e}"),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_sql_copy(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_cell.is_some() {
            return;
        }
        self.new_query_tab(window, cx);
        if let Some(input) = &self.input {
            input.update(cx, |editor, cx| {
                editor.set_value(sql.to_owned(), window, cx)
            });
            self.persist_query_drafts(cx);
        }
    }
    fn edit_history(
        &mut self,
        operation: impl FnOnce(AppState) -> anyhow::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();
        let state = self.state.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime.run_blocking(move || operation(state)).await;
            let _ = this.update(cx, |s, cx| {
                if let Err(error) = result {
                    *s.notice.lock() = error.to_string();
                }
                s.requested_history_filter = None;
                cx.notify();
            });
        })
        .detach();
    }
    fn history_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let favorites = self.history_favorites_only;
        let entries = if favorites {
            &self.favorite_entries
        } else {
            &self.history_entries
        };
        let search = &self.fields.history_filter;
        let query = search.read(cx).value().to_string();
        let entries = entries
            .iter()
            .filter(|entry| !favorites || fuzzy_match(&query, &entry.sql))
            .collect::<Vec<_>>();
        let empty = entries.is_empty();
        let snippets = self.snippet_entries.iter().map(|snippet| {
            let name = snippet.name.clone();
            let sql = snippet.sql.clone();
            chip(format!("snippet-{name}"))
                .w_full()
                .h(px(46.))
                .child(glyph(I::Bookmark, 14.).text_color(accent()))
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(name.clone()))
                        .child(
                            div()
                                .text_color(muted())
                                .text_size(px(11.))
                                .truncate()
                                .child(snippet.updated_at.clone()),
                        ),
                )
                .child(
                    icon_btn(format!("delete-snippet-{name}"), I::X, "删除片段")
                        .size(px(21.))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            let name = name.clone();
                            s.edit_history(move |state| state.delete_snippet(&name), cx);
                        })),
                )
                .on_click(cx.listener(move |s, _, w, cx| s.open_sql_copy(&sql, w, cx)))
        });
        let list =
            column()
                .gap_1()
                .px_2()
                .pb_2()
                .when(!self.snippet_entries.is_empty(), |list| {
                    list.child(
                        div()
                            .pl_2()
                            .py_1()
                            .text_xs()
                            .text_color(muted())
                            .child("SQL 片段"),
                    )
                    .children(snippets)
                })
                .child(
                    div()
                        .pl_2()
                        .py_1()
                        .text_xs()
                        .text_color(muted())
                        .child(if favorites {
                            "已收藏"
                        } else {
                            "最近执行"
                        }),
                )
                .when(empty, |list| {
                    list.child(
                        div()
                            .p_3()
                            .text_xs()
                            .text_color(muted())
                            .child("没有查询记录"),
                    )
                })
                .children(entries.into_iter().map(|entry| {
                    let id = entry.id;
                    let marked = entry.favorite;
                    let sql = entry.sql.clone();
                    let title = sql
                        .lines()
                        .find(|line| !line.trim().starts_with("--") && !line.trim().is_empty())
                        .unwrap_or(&sql)
                        .to_owned();
                    column()
                        .id(format!("history-{id}"))
                        .flex_shrink_0()
                        .px_2()
                        .py_2()
                        .gap_1()
                        .cursor_pointer()
                        .rounded(px(7.))
                        .hover(|s| s.bg(hover()))
                        .child(
                            row()
                                .gap_1()
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .font_medium()
                                        .text_size(px(13.))
                                        .child(title),
                                )
                                .child(
                                    icon_btn(format!("star-{id}"), I::Star, "收藏或取消收藏")
                                        .size(px(22.))
                                        .when(marked, |b| b.text_color(warning()))
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            cx.stop_propagation();
                                            s.edit_history(
                                                move |state| state.set_favorite(id, !marked),
                                                cx,
                                            );
                                        })),
                                ),
                        )
                        .child(
                            row()
                                .gap_1()
                                .text_size(px(11.))
                                .text_color(muted())
                                .child(dot(if entry.status == "success" {
                                    good()
                                } else {
                                    danger()
                                }))
                                .child(div().truncate().flex_1().child(
                                    if entry.database.is_empty() {
                                        entry.connection.clone()
                                    } else {
                                        format!("{} / {}", entry.connection, entry.database)
                                    },
                                ))
                                .child(format!(
                                    "{} 行 · {}",
                                    entry.rows,
                                    duration_label(entry.elapsed_ms)
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(muted())
                                .truncate()
                                .child(entry.created_at.clone()),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| s.open_sql_copy(&sql, w, cx)))
                }));
        column()
            .flex_1()
            .overflow_hidden()
            .child(
                div().p_3().child(
                    Input::new(search)
                        .small()
                        .cleanable(true)
                        .prefix(glyph(I::Search, 14.).text_color(muted())),
                ),
            )
            .child(div().min_h_0().flex_1().child(list.overflow_y_scrollbar()))
            .child(
                row()
                    .flex_shrink_0()
                    .p_2()
                    .gap_1()
                    .border_t_1()
                    .border_color(line())
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.fields.snippet_name).small()),
                    )
                    .child(
                        icon_btn("save-snippet", I::BookmarkPlus, "保存当前 SQL 为片段")
                            .disabled(
                                !self
                                    .query_tabs
                                    .get(self.active_tab_index)
                                    .is_some_and(QueryTab::is_sql),
                            )
                            .on_click(cx.listener(|s, _, _, cx| {
                                let name = s.fields.snippet_name.read(cx).value().to_string();
                                let Some(tab) =
                                    s.query_tabs.get(s.active_tab_index).filter(|t| t.is_sql())
                                else {
                                    return;
                                };
                                let sql = tab.state.read(cx).value().to_string();
                                s.save_named_snippet(name, sql, cx);
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{BTreeSet, Group, Node, TreeKey, move_cursor};

    #[test]
    fn keyboard_search_skips_non_row_objects_and_wraps() {
        let nodes = [
            Node::Header(Group::Table, true, Some(1)),
            Node::Object(Group::Table, "orders".into()),
            Node::Header(Group::View, true, Some(1)),
            Node::Object(Group::View, "summary".into()),
            Node::Object(Group::Index, "by_id".into()),
        ];
        assert_eq!(move_cursor(&nodes, None, true), Some(1));
        assert_eq!(move_cursor(&nodes, Some(1), true), Some(3));
        assert_eq!(move_cursor(&nodes, Some(3), true), Some(1));
        assert_eq!(move_cursor(&nodes, Some(1), false), Some(3));
        assert_eq!(move_cursor(&nodes, Some(3), false), Some(1));
        assert_eq!(move_cursor(&nodes[4..], None, true), None);
        assert_eq!(move_cursor(&[], None, false), None);
    }

    #[test]
    fn large_catalog_search_opens_only_matching_groups() {
        let mut items = (1..=500)
            .map(|n| format!("customer_order_{n:04}"))
            .collect::<Vec<_>>();
        items.push("订单汇总".into());
        let views = BTreeSet::from(["订单汇总".into()]);
        let indexes = ["by_order_id".into()];
        let groups: [(Group, &[String], bool); 4] = [
            (Group::Table, &items, true),
            (Group::View, &items, true),
            (Group::Index, &indexes, true),
            (Group::Function, &[], true),
        ];
        let mut key = TreeKey {
            grouped: false,
            membership: 0,
            kind: None,
            revision: 1,
            loading: false,
            expanded: [false; 4],
            filter: String::new(),
        };
        assert!(matches!(
            key.project(&views, groups).as_slice(),
            [
                Node::Header(Group::Table, false, Some(500)),
                Node::Header(Group::View, false, Some(1)),
                Node::Header(Group::Index, false, Some(1)),
                Node::Header(Group::Function, false, Some(0)),
            ]
        ));
        key.filter = " CO0492 ".into();
        assert!(matches!(key.project(&views,groups).as_slice(),[
            Node::Header(Group::Table,true,Some(1)),
            Node::Object(Group::Table, name),
        ] if name == "customer_order_0492"));
        key.filter = "订总".into();
        assert!(matches!(
            key.project(&views, groups).as_slice(),
            [
                Node::Header(Group::View, true, Some(1)),
                Node::Object(Group::View, _),
            ]
        ));
        key.filter = "nonexistent".into();
        assert!(matches!(
            key.project(&views, groups).as_slice(),
            [Node::Hint("没有匹配的对象")]
        ));
    }
}

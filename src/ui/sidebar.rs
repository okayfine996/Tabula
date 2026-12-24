use super::*;
use crate::{
    engine::{DataModel, PLAIN},
    i18n::{by_locale, tf, tr},
};

impl Render for SidebarDockPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self
            .workspace
            .update(cx, |s, cx| {
                s.sidebar(&self.object_scroll, &mut self.tree, window, cx)
            })
            .unwrap_or_else(|_| div().into_any_element());
        motion::panel_enter(
            "sidebar-panel-enter",
            div().size_full().child(content),
            px(-24.),
            px(0.),
            cx,
        )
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
            Self::Table => by_locale("表", "Tables"),
            Self::View => by_locale("视图", "Views"),
            Self::Index => by_locale("索引", "Indexes"),
            Self::Function => by_locale("函数", "Functions"),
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
            kind: workspace
                .session
                .active
                .as_ref()
                .map(|a| a.config.kind.clone()),
            revision: workspace.session.catalog_revision,
            grouped: workspace.session.collections.filter.is_some(),
            membership: workspace.session.collections.revision,
            loading: workspace.session.object_catalog_loading,
            expanded: [
                workspace.session.tables_expanded,
                workspace.session.views_expanded,
                workspace.session.indexes_expanded,
                workspace.session.functions_expanded,
            ],
            filter,
        };
        if self.key.as_ref() != Some(&key) {
            let objects = workspace.session.objects.lock();
            let views = workspace.session.object_views.lock();
            let indexes = workspace.session.object_indexes.lock();
            let functions = workspace.session.object_functions.lock();
            let filtered;
            let objects: &[String] = if let Some(members) = workspace.session.collections.included()
            {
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
                    (Group::Table, objects, workspace.session.tables_loaded),
                    (Group::View, objects, workspace.session.tables_loaded),
                    (Group::Index, &indexes, workspace.session.indexes_loaded),
                    (
                        Group::Function,
                        &functions,
                        workspace.session.functions_loaded,
                    ),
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
        let model = self.kind.as_ref().map(|kind| kind.info().model);
        let query = self.filter.trim();
        let mut nodes = Vec::new();
        for ((group, items, loaded), expanded) in groups.into_iter().zip(self.expanded) {
            if self.grouped && !matches!(group, Group::Table | Group::View)
                || model == Some(DataModel::KeyValue) && !matches!(group, Group::Table)
                || model == Some(DataModel::Document) && matches!(group, Group::Function)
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
                    tr("正在加载…")
                } else {
                    tr("暂无对象")
                }));
            }
        }
        if nodes.is_empty() {
            nodes.push(Node::Hint(if self.loading {
                tr("正在加载…")
            } else if self.grouped && query.is_empty() {
                tr("此分组暂无可用对象")
            } else {
                tr("没有匹配的对象")
            }));
        }
        nodes
    }
}

impl Workspace {
    pub(super) fn search_objects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.active.is_none() {
            self.open_palette(true, window, cx);
            return;
        }
        if self.editing_cell.is_some() {
            *self.notice.lock() = tr("请先完成当前单元格编辑").into();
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
    ) -> AnyElement {
        let history = self.sidebar_history_tab;
        let trailing = if !history {
            icon_btn("refresh-objects", I::RefreshCw, tr("刷新数据库对象"))
                .loading(self.session.object_catalog_loading)
                .disabled(self.session.active.is_none() || self.session.object_catalog_loading)
                .on_click(cx.listener(|s, _, _, cx| s.refresh_objects(cx)))
        } else {
            icon_btn("only-favorites", I::Star, tr("只看收藏"))
                .when(self.history_favorites_only, |b| {
                    b.text_color(warning()).bg(hover())
                })
                .on_click(cx.listener(|s, _, _, cx| {
                    s.history_favorites_only = !s.history_favorites_only;
                    cx.notify();
                }))
        };
        let tabs = TabBar::new("sidebar-tabs")
            .underline()
            .small()
            .flex_shrink_0()
            .h(px(38.))
            .px_2()
            .bg(panel())
            .selected_index(usize::from(history))
            .on_click(cx.listener(|s, ix: &usize, _, cx| {
                s.sidebar_history_tab = *ix == 1;
                cx.notify();
            }))
            .child(
                Tab::new()
                    .prefix(glyph(I::Database, 14.))
                    .label(tr("数据库")),
            )
            .child(
                Tab::new()
                    .prefix(glyph(I::ClockArrowLeft, 14.))
                    .label(tr("历史")),
            )
            .suffix(row().h_full().items_center().pr_1().child(trailing));
        let shell = column()
            .size_full()
            .bg(panel())
            .text_color(ink())
            .overflow_hidden()
            .child(tabs);
        if history {
            return shell
                .child(motion::enter_surface(
                    ("sidebar-body", 1usize),
                    self.history_sidebar(cx).flex_1().min_h_0(),
                    window,
                    cx,
                ))
                .into_any_element();
        }
        let mut sidebar = column().flex_1().min_h_0().overflow_hidden();
        let active = self.session.active.as_ref().map(|a| &a.config);
        let mut connections = column().gap_1().py_2().px_2();
        let entries = connection_tree(&self.configs, &self.collapsed_connection_folders);
        for entry in entries {
            match entry {
                ConnectionEntry::Folder {
                    full_path,
                    label,
                    depth,
                    collapsed,
                } => {
                    let target = full_path.clone();
                    let group = full_path.clone();
                    let chevron = motion::chevron(
                        SharedString::from(format!("folder-chevron-{full_path}")),
                        !collapsed,
                        13.,
                        muted(),
                        window,
                        cx,
                    );
                    connections = connections.child(
                        chip(format!("folder-{full_path}"))
                            .w_full()
                            .pl(px(8.0 + depth as f32 * 14.0))
                            .child(chevron)
                            .child(glyph(I::Folder, 15.))
                            .child(div().truncate().child(label))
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
                }
                ConnectionEntry::Item { index: i, depth } => {
                    let Some(c) = self.configs.get(i) else {
                        continue;
                    };
                    let current = active.is_some_and(|a| a.id == c.id);
                    let id = c.id.clone();
                    let owner = cx.entity();
                    let menu_owner = owner.clone();
                    let context_owner = owner.clone();
                    let session = self.session_for(&c.id);
                    let failure = self.connection_errors.get(&c.id);
                    let label = if self.is_opening(&c.id) {
                        tr("正在连接…").to_owned()
                    } else if let Some(error) = failure {
                        tf!("连接失败 · {error}", "Connection failed · {error}")
                    } else if session.is_some_and(|session| session.is_running) {
                        tr("正在执行查询…").to_owned()
                    } else if c.is_demo {
                        tr("SQLite · 内存示例").to_owned()
                    } else {
                        format!("{} · {}", c.kind.info().name, c.environment)
                    };
                    connections = connections.child(
                        row()
                            .id(("connection", i))
                            .test_support()
                            .role(Role::TreeItem)
                            .aria_label(c.name.clone())
                            .aria_selected(current)
                            .group("connection")
                            .h(px(52.))
                            .flex_shrink_0()
                            .rounded(px(8.))
                            .pl(px(8.0 + depth as f32 * 14.0))
                            .pr_2()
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
                                            .when(session.is_some() || c.color.is_some(), |r| {
                                                r.child(dot(connection_color(c)))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(if failure.is_some() {
                                                danger()
                                            } else {
                                                muted()
                                            })
                                            .truncate()
                                            .child(label),
                                    ),
                            )
                            .child(
                                icon_btn(("conn-menu", i), I::Ellipsis, tr("连接操作"))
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
                                let Some(config) = s.configs.get(i) else {
                                    return;
                                };
                                if config.is_demo && s.session_for(&config.id).is_none() {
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
                .or(self.session.active_schema.as_deref())
                .unwrap_or_else(|| database_name(config))
                .to_owned();
            let title = if config.kind.info().model == DataModel::KeyValue {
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
                .when_some(self.session.collections.filter.as_ref(), |c, g| {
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
                                .aria_label(tr("搜索数据库对象"))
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
                        .when(config.kind.is_sql(), |r| {
                            r.child(self.database_file_menu(cx))
                        })
                        .child(
                            icon_btn(
                                "new-table",
                                I::Plus,
                                match config.kind.info().model {
                                    DataModel::Document => tr("新建集合"),
                                    DataModel::KeyValue => tr("新建键"),
                                    _ => tr("新建表"),
                                },
                            )
                            .disabled(config.read_only)
                            .on_click(cx.listener(|s, _, w, cx| {
                                let model = s
                                    .session
                                    .active
                                    .as_ref()
                                    .map(|a| a.config.kind.info().model);
                                if model == Some(DataModel::Document) {
                                    s.show_tool(studio::Page::Documents, None, w, cx);
                                    if let Some(p) = &s.studio {
                                        p.update(cx, |s, cx| s.create_collection_form(cx));
                                    }
                                } else if model == Some(DataModel::KeyValue) {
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
                .when_some(self.object_info_strip(cx), |s, card| s.child(card))
        } else {
            sidebar.child(div().flex_1())
        };
        let owner = cx.entity();
        let body = sidebar.child(
            row()
                .flex_shrink_0()
                .gap_1()
                .h(px(48.))
                .border_t_1()
                .border_color(line())
                .px_2()
                .child(
                    chip("new-connection")
                        .test_support()
                        .aria_label(tr("新建连接"))
                        .flex_1()
                        .h(px(32.))
                        .text_color(accent())
                        .child(glyph(I::DatabasePlus, 16.))
                        .child(tr("新建连接"))
                        .on_click(cx.listener(|s, _, w, cx| s.new_connection(w, cx))),
                )
                .child(
                    icon_btn("connection-tools", I::Ellipsis, tr("管理连接"))
                        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |m, _, _| {
                            m.item(item(
                                &owner,
                                tr("导入、导出与同步"),
                                I::ArrowLeftRight,
                                |s, w, cx| s.preferences(2, w, cx),
                            ))
                            .item(item(
                                &owner,
                                tr("打开示例商店"),
                                I::Database,
                                |s, w, cx| s.open_demo(w, cx),
                            ))
                        }),
                ),
        );
        shell
            .child(motion::enter_surface(
                ("sidebar-body", 0usize),
                body,
                window,
                cx,
            ))
            .into_any_element()
    }

    fn connection_menu(owner: &Entity<Self>, index: usize, menu: PopupMenu, cx: &App) -> PopupMenu {
        let Some(config) = owner.read(cx).configs.get(index).cloned() else {
            return menu;
        };
        let active = owner.read(cx).session_for(&config.id).is_some();
        let profile = profile_parent(&owner.read(cx).configs, &config).is_some();
        let mut menu = menu.min_w(px(190.)).label(config.name.clone());
        if active {
            let id = config.id.clone();
            menu = menu.item(item(
                owner,
                tr("断开连接"),
                I::Unplug,
                move |s, _, cx| {
                    s.disconnect(&id, cx);
                },
            ));
        } else {
            menu = menu.item(item(owner, tr("连接"), I::Plug, move |s, w, cx| {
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
                tr("打开示例查询"),
                I::SquareTerminal,
                |s, w, cx| s.open_demo(w, cx),
            ));
        }
        if config.kind.info().has_login() {
            let target = config.clone();
            menu = menu.item(item(
                owner,
                tr("使用临时密码连接…"),
                I::KeyRound,
                move |s, _, cx| s.prompt_login(target.clone(), false, false, cx),
            ));
        }
        menu.item(item(
            owner,
            tr("测试连接"),
            I::Activity,
            move |s, _, cx| s.test_connection(index, cx),
        ))
        .item(item(
            owner,
            tr("编辑连接"),
            I::Pencil,
            move |s, w, cx| s.edit_connection(&config, w, cx),
        ))
        .item(item(owner, tr("复制连接"), I::Copy, move |s, _, cx| {
            s.duplicate_connection(index, cx)
        }))
        .item(item(
            owner,
            tr("新增连接配置…"),
            I::CopyPlus,
            move |s, w, cx| s.add_connection_profile(index, w, cx),
        ))
        .when(profile, |menu| {
            menu.item(item(
                owner,
                tr("转为独立连接"),
                I::Unlink,
                move |s, _, cx| s.detach_connection_profile(index, cx),
            ))
        })
        .separator()
        .item(
            item(owner, tr("移除连接…"), I::Trash, move |s, _, cx| {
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
                self.session
                    .active
                    .as_ref()
                    .is_some_and(|a| source.matches(&a.config))
            })
            .map(|(_, table)| table.to_owned());
        let owner = cx.entity();
        let model = self
            .session
            .active
            .as_ref()
            .map(|a| a.config.kind.info().model);
        let list = uniform_list("object-browser", nodes.len(), move |range, window, app| {
            range
                .map(|ix| match &nodes[ix] {
                    Node::Header(group, open, count) => {
                        let group = *group;
                        let owner = owner.clone();
                        let chevron = motion::chevron(
                            ("obj-group-chevron", group as usize),
                            *open,
                            13.,
                            muted(),
                            window,
                            app,
                        );
                        chip(("object-category", ix))
                            .w_full()
                            .h(px(30.))
                            .gap(px(7.))
                            .pl(px(13.))
                            .child(chevron)
                            .child(
                                glyph(if *open { I::FolderOpen } else { I::Folder }, 15.)
                                    .text_color(muted()),
                            )
                            .child(div().flex_1().child(match (model, group) {
                                (Some(DataModel::Document), Group::Table) => tr("集合"),
                                (Some(DataModel::KeyValue), Group::Table) => tr("键"),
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
                            .on_click({
                                let click_owner = owner.clone();
                                move |_, _, app| {
                                    click_owner.update(app, |s, cx| {
                                        match group {
                                            Group::Table => s.toggle_object_category(
                                                ObjectCatalogCategory::Tables,
                                                cx,
                                            ),
                                            Group::View => {
                                                s.session.views_expanded =
                                                    !s.session.views_expanded;
                                                if s.session.views_expanded
                                                    && !s.session.tables_loaded
                                                {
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
                                }
                            })
                            .context_menu({
                                let header_owner = owner.clone();
                                move |menu, _, cx| {
                                    let mut menu = menu.min_w(px(164.));
                                    match group {
                                        Group::Table => {
                                            menu = menu.item(item(
                                                &header_owner,
                                                tr("新建表"),
                                                I::Plus,
                                                |s, w, cx| s.open_ddl_designer(true, w, cx),
                                            ));
                                            menu = Self::paste_table_item(menu, &header_owner, cx);
                                        }
                                        Group::View => {
                                            menu = menu.item(item(
                                                &header_owner,
                                                tr("新建视图"),
                                                I::Plus,
                                                |s, w, cx| {
                                                    s.show_tool_target(
                                                        studio::Page::Objects,
                                                        None,
                                                        Some((
                                                            crate::studio::object::Kind::View,
                                                            String::new(),
                                                        )),
                                                        w,
                                                        cx,
                                                    )
                                                },
                                            ));
                                        }
                                        Group::Index | Group::Function => {
                                            let target_kind = if matches!(group, Group::Index) {
                                                crate::studio::object::Kind::Index
                                            } else {
                                                crate::studio::object::Kind::Function
                                            };
                                            menu = menu.item(item(
                                                &header_owner,
                                                tr("打开对象设计器"),
                                                I::Boxes,
                                                move |s, w, cx| {
                                                    s.show_tool_target(
                                                        studio::Page::Objects,
                                                        None,
                                                        Some((target_kind, String::new())),
                                                        w,
                                                        cx,
                                                    )
                                                },
                                            ));
                                        }
                                    }
                                    menu.separator().item(item(
                                        &header_owner,
                                        tr("刷新对象目录"),
                                        I::RefreshCw,
                                        |s, _, cx| s.refresh_objects(cx),
                                    ))
                                }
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
                            .test_support()
                            .role(Role::TreeItem)
                            .aria_label(name.clone())
                            .aria_selected(current)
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
                                    match (model, group) {
                                        (Some(DataModel::Document), Group::Table) => I::Braces,
                                        (Some(DataModel::KeyValue), Group::Table) => I::KeyRound,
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
                                    && owner
                                        .read(app)
                                        .session
                                        .collections
                                        .saved
                                        .data
                                        .stars
                                        .contains(&name),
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
                            let supported =
                                owner.read(app).session.active.as_ref().is_some_and(|a| {
                                    crate::studio::object::Kind::available(&a.config.kind)
                                        .contains(&ty)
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

    fn object_info_strip(&self, cx: &mut Context<Self>) -> Option<Div> {
        let schema = self.schema.lock().clone()?;
        let is_view = self.selected_table_is_view;
        let filtered =
            !self.visual_conditions.is_empty() || !self.fields.filter.read(cx).value().is_empty();
        let designable = self
            .session
            .active
            .as_ref()
            .is_some_and(|active| active.config.kind.engine().design().is_some());
        let rows = self
            .grid_total_rows
            .filter(|_| !filtered)
            .map(|n| tf!("{n} 行", "{n} rows"))
            .unwrap_or_default();
        let summary = if rows.is_empty() {
            tf!(
                "{} 列 · {} 索引 · {} 外键",
                "{} columns · {} indexes · {} foreign keys",
                schema.columns.len(),
                schema.indexes.len(),
                schema.foreign_keys.len()
            )
        } else {
            tf!(
                "{} 列 · {} 索引 · {} 外键 · {rows}",
                "{} columns · {} indexes · {} foreign keys · {rows}",
                schema.columns.len(),
                schema.indexes.len(),
                schema.foreign_keys.len()
            )
        };
        let table_name = schema.name.clone();
        let struct_name = table_name.clone();
        Some(
            column()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .gap_1()
                .bg(stripe())
                .border_t_1()
                .border_color(hairline())
                .child(
                    row()
                        .gap_2()
                        .child(
                            glyph(if is_view { I::PanelsTopLeft } else { I::Table2 }, 13.)
                                .text_color(accent()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .font_semibold()
                                .text_size(px(12.))
                                .child(table_name),
                        )
                        .when(!is_view && designable, |r| {
                            r.child(
                                chip("info-design")
                                    .h(px(22.))
                                    .px_1()
                                    .text_size(px(11.))
                                    .child(tr("设计"))
                                    .on_click(
                                        cx.listener(|s, _, w, cx| {
                                            s.open_ddl_designer(false, w, cx)
                                        }),
                                    ),
                            )
                        })
                        .child(
                            chip("info-struct")
                                .h(px(22.))
                                .px_1()
                                .text_size(px(11.))
                                .child(tr("结构"))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.open_structure_tab(&struct_name, is_view, w, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(muted())
                        .truncate()
                        .child(summary),
                ),
        )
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
            Page::RedisDiagnostics,
            Page::Documents,
            Page::MongoDesign,
            Page::GridFs,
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
            .item(item(owner, tr("复制名称"), I::Copy, move |_, _, cx| {
                cx.write_to_clipboard(copy.clone().into())
            }));
        if kind.info().model == DataModel::Document {
            let name = table.to_owned();
            menu = menu.item(item(
                owner,
                tr("生成删除集合命令…"),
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

    fn paste_table_item(menu: PopupMenu, owner: &Entity<Self>, cx: &App) -> PopupMenu {
        let Some(copied) = owner.read(cx).pasteable_table() else {
            return menu;
        };
        menu.item(item(
            owner,
            tf!("粘贴表 {}…", "Paste table {}…", copied.table),
            I::ClipboardPaste,
            |s, w, cx| s.paste_table(w, cx),
        ))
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
            .session
            .active
            .as_ref()
            .map(|a| a.config.kind.clone())
            && !kind.is_sql()
        {
            let data = table.clone();
            let menu = menu.min_w(px(200.)).label(table.clone()).item(item(
                owner,
                tr("打开数据"),
                I::Table2,
                move |s, w, cx| s.open_sidebar_table(&data, w, cx),
            ));
            let menu = Self::membership_menu(menu, owner, &table, w, cx);
            return Self::nosql_menu(menu, owner, &kind, &table, view);
        }
        let data = table.clone();
        let structure = table.clone();
        let design = table.clone();
        let dup_struct = table.clone();
        let dup_data = table.clone();
        let rename_name = table.clone();
        let copy = table.clone();
        let ddl = table.clone();
        let mut menu = menu
            .min_w(px(192.))
            .label(table.clone())
            .item(item(
                owner,
                tr("打开数据"),
                I::Table2,
                move |s, w, cx| s.open_sidebar_table(&data, w, cx),
            ))
            .when(!view, |m| {
                m.item(item(owner, tr("设计表"), I::Pencil, move |s, w, cx| {
                    *s.selected_table.lock() = Some(design.clone());
                    s.selected_table_is_view = false;
                    s.open_ddl_designer(false, w, cx);
                }))
            })
            .item(item(
                owner,
                tr("查看结构与 DDL"),
                I::Columns3,
                move |s, w, cx| s.open_structure_tab(&structure, view, w, cx),
            ))
            .when(!view, |m| {
                let d1 = dup_struct.clone();
                let d2 = dup_data.clone();
                let rn = rename_name.clone();
                let copied = dup_struct.clone();
                let m =
                    m.separator()
                        .item(item(owner, tr("复制表"), I::Copy, move |s, _, cx| {
                            s.copy_table(copied.clone(), cx)
                        }));
                Self::paste_table_item(m, owner, cx)
                    .item(item(
                        owner,
                        tr("生成副本 SQL（仅结构）"),
                        I::Copy,
                        move |s, w, cx| {
                            if let Some(active) = &s.session.active {
                                let ns = active.config.catalog_namespace().to_owned();
                                let target = format!("{d1}_copy");
                                if let Ok(sql) = ddl::duplicate_table_sql(
                                    &active.config.kind,
                                    &ns,
                                    &d1,
                                    &target,
                                    false,
                                ) {
                                    s.open_sql_copy(&sql, w, cx);
                                }
                            }
                        },
                    ))
                    .item(item(
                        owner,
                        tr("生成副本 SQL（结构与数据）"),
                        I::CopyPlus,
                        move |s, w, cx| {
                            if let Some(active) = &s.session.active {
                                let ns = active.config.catalog_namespace().to_owned();
                                let target = format!("{d2}_copy");
                                if let Ok(sql) = ddl::duplicate_table_sql(
                                    &active.config.kind,
                                    &ns,
                                    &d2,
                                    &target,
                                    true,
                                ) {
                                    s.open_sql_copy(&sql, w, cx);
                                }
                            }
                        },
                    ))
                    .item(item(
                        owner,
                        tr("重命名表…"),
                        I::PencilLine,
                        move |s, w, cx| {
                            s.show_tool_target(
                                studio::Page::Objects,
                                Some(rn.clone()),
                                Some((crate::studio::object::Kind::Table, rn.clone())),
                                w,
                                cx,
                            )
                        },
                    ))
            });
        menu = Self::membership_menu(menu, owner, &table, w, cx)
            .submenu_with_icon(
                Some(glyph(I::LayoutGrid, 15.)),
                tr("数据库工具"),
                w,
                cx,
                {
                    let owner = owner.clone();
                    let name = table.clone();
                    move |mut submenu, _, cx| {
                        use studio::Page;
                        let Some(db) = owner
                            .read(cx)
                            .session
                            .active
                            .as_ref()
                            .map(|a| a.config.kind.clone())
                        else {
                            return submenu;
                        };
                        let mut list = vec![
                            Page::Mongo,
                            Page::Documents,
                            Page::MongoDesign,
                            Page::GridFs,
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
                },
            )
            .submenu_with_icon(Some(glyph(I::Sparkles, 15.)), tr("AI 助手"), w, cx, {
                let owner = owner.clone();
                let name = table.clone();
                move |mut submenu, _, _| {
                    for (label, action) in [
                        (tr("补充注释…"), tr("补充注释")),
                        (tr("生成样例数据…"), tr("生成样例数据")),
                        (tr("审查表结构…"), tr("设计表结构")),
                    ] {
                        let name = name.clone();
                        submenu =
                            submenu.item(item(&owner, label, I::Sparkles, move |s, w, cx| {
                                s.ask_assistant(
                                    studio::Preset {
                                        action,
                                        tables: vec![name.clone()],
                                        question: String::new(),
                                        with_sql: false,
                                    },
                                    w,
                                    cx,
                                )
                            }));
                    }
                    submenu
                }
            })
            .separator()
            .item(item(owner, tr("复制名称"), I::Copy, move |_, _, cx| {
                cx.write_to_clipboard(copy.clone().into())
            }))
            .item(item(
                owner,
                tr("复制 DDL"),
                I::FileCode,
                move |s, _, cx| s.copy_definition(ddl.clone(), view, cx),
            ))
            .separator();
        menu = menu.submenu_with_icon(Some(glyph(I::Download, 15.)), tr("导出整表"), w, cx, {
            let table = table.clone();
            let owner = owner.clone();
            move |menu, _, cx| Self::table_export_options(&owner, &table, menu, cx)
        });
        if !view {
            let truncate = table.clone();
            menu = menu
                .separator()
                .item(
                    item(owner, tr("清空表…"), I::Eraser, move |s, _, cx| {
                        s.confirm_table_action(truncate.clone(), false, cx)
                    })
                    .danger(),
                )
                .item(
                    item(owner, tr("删除表…"), I::Trash, move |s, _, cx| {
                        s.confirm_table_action(table.clone(), true, cx)
                    })
                    .danger(),
                );
        }
        menu
    }

    fn copy_definition(&self, table: String, view: bool, cx: &mut Context<Self>) {
        let Some(active) = self.session.active.clone() else {
            return;
        };
        let db = if active.config.kind.info().switches_schema() {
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
                        tr("已复制 DDL").into()
                    }
                    Err(e) => tf!("无法读取 DDL · {e}", "Cannot read the DDL · {e}"),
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
                s.requested_history = None;
                cx.notify();
            });
        })
        .detach();
    }
    fn insert_snippet_at_cursor(&mut self, snippet: &str, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.input.clone() {
            input.update(cx, |editor, cx| {
                let mut text = editor.value().to_string();
                let range = editor.selected_range();
                let start = range.start.min(text.len());
                let end = range.end.min(text.len()).max(start);
                if text.is_char_boundary(start) && text.is_char_boundary(end) {
                    text.replace_range(start..end, snippet);
                    let focus = editor.presentation().focus_handle().clone();
                    editor.replace_all(text, w, cx);
                    editor.set_selected_range(start..start + snippet.len(), cx);
                    w.focus(&focus, cx);
                }
            });
            *self.notice.lock() = tr("已插入代码片段").into();
            cx.notify();
        } else {
            self.open_sql_copy(snippet, w, cx);
        }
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
        let active_kind = self.session.active.as_ref().map(|a| &a.config.kind);
        let builtins =
            builtin_snippets(active_kind)
                .iter()
                .enumerate()
                .map(|(i, &(title, sql))| {
                    let insert_sql = sql.to_owned();
                    let open_sql = sql.to_owned();
                    chip(("builtin-snippet", i))
                        .w_full()
                        .h(px(34.))
                        .child(glyph(I::FileCode, 13.).text_color(muted()))
                        .child(div().flex_1().min_w_0().truncate().child(tr(title)))
                        .child(
                            icon_btn(("open-builtin-snippet", i), I::Plus, tr("在新标签页打开"))
                                .size(px(21.))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    cx.stop_propagation();
                                    s.open_sql_copy(&open_sql, w, cx);
                                })),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.insert_snippet_at_cursor(&insert_sql, w, cx);
                        }))
                });
        let snippets = self.snippet_entries.iter().map(|snippet| {
            let name = snippet.name.clone();
            let insert_sql = snippet.sql.clone();
            let open_sql = snippet.sql.clone();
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
                    icon_btn(
                        format!("open-snippet-{name}"),
                        I::Plus,
                        tr("在新标签页打开"),
                    )
                    .size(px(21.))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        cx.stop_propagation();
                        s.open_sql_copy(&open_sql, w, cx);
                    })),
                )
                .child(
                    icon_btn(format!("delete-snippet-{name}"), I::X, tr("删除片段"))
                        .size(px(21.))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            let name = name.clone();
                            s.edit_history(move |state| state.delete_snippet(&name), cx);
                        })),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.insert_snippet_at_cursor(&insert_sql, w, cx);
                }))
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
                            .child(tr("SQL 片段")),
                    )
                    .children(snippets)
                })
                .child(
                    div()
                        .pl_2()
                        .py_1()
                        .text_xs()
                        .text_color(muted())
                        .child(tr("常用模板")),
                )
                .children(builtins)
                .child(
                    div()
                        .pl_2()
                        .py_1()
                        .text_xs()
                        .text_color(muted())
                        .child(if favorites {
                            tr("已收藏")
                        } else {
                            tr("最近执行")
                        }),
                )
                .when(empty, |list| {
                    list.child(
                        div()
                            .p_3()
                            .text_xs()
                            .text_color(muted())
                            .child(tr("没有查询记录")),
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
                                    icon_btn(format!("star-{id}"), I::Star, tr("收藏或取消收藏"))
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
                                .child(tf!(
                                    "{} 行 · {}",
                                    "{} rows · {}",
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
                        icon_btn("save-snippet", I::BookmarkPlus, tr("保存当前 SQL 为片段"))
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

fn builtin_snippets(kind: Option<&DatabaseKind>) -> &'static [(&'static str, &'static str)] {
    kind.map_or(&PLAIN, |kind| kind.engine().editor()).snippets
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

    #[test]
    fn test_should_list_profiles_below_their_connection() -> anyhow::Result<()> {
        use super::{ConnectionEntry, connection_tree};
        use crate::config::connection::ConnectionConfig;

        let named = |id: &str, parent: Option<&str>| {
            let mut config = ConnectionConfig::from_uri(id, ":memory:")?;
            config.id = id.into();
            config.profile_of = parent.map(str::to_owned);
            anyhow::Ok(config)
        };
        let mut configs = vec![
            named("orphan", Some("missing"))?,
            named("staging", Some("main"))?,
            named("other", None)?,
            named("main", None)?,
        ];
        configs[3].folder = Some("Shop".into());
        let order = |collapsed: &BTreeSet<String>| {
            connection_tree(&configs, collapsed)
                .iter()
                .filter_map(|entry| match entry {
                    ConnectionEntry::Item { index, depth } => Some((*index, *depth)),
                    ConnectionEntry::Folder { .. } => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&BTreeSet::new()), [(0, 0), (2, 0), (3, 1), (1, 2)]);
        assert_eq!(order(&BTreeSet::from(["Shop".into()])), [(0, 0), (2, 0)]);
        Ok(())
    }

    #[test]
    fn nested_connection_folders_expand_and_collapse_hierarchically() {
        use super::{ConnectionEntry, connection_tree};
        use crate::config::connection::ConnectionConfig;

        let mut a = ConnectionConfig::from_uri("a", ":memory:").expect("a");
        a.folder = Some("Prod/EU/Billing".into());
        let mut b = ConnectionConfig::from_uri("b", ":memory:").expect("b");
        b.folder = Some("Prod/US".into());
        let c = ConnectionConfig::from_uri("c", ":memory:").expect("c");

        let configs = vec![a, b, c];
        let expanded = connection_tree(&configs, &BTreeSet::new());
        assert_eq!(expanded.len(), 7);
        assert!(matches!(
            &expanded[0],
            ConnectionEntry::Item { index: 2, depth: 0 }
        ));
        assert!(matches!(
            &expanded[1],
            ConnectionEntry::Folder { full_path, depth: 0, .. } if full_path == "Prod"
        ));
        assert!(matches!(
            &expanded[2],
            ConnectionEntry::Folder { full_path, depth: 1, .. } if full_path == "Prod/EU"
        ));
        assert!(matches!(
            &expanded[3],
            ConnectionEntry::Folder { full_path, depth: 2, .. } if full_path == "Prod/EU/Billing"
        ));
        assert!(matches!(
            &expanded[4],
            ConnectionEntry::Item { index: 0, depth: 3 }
        ));
        assert!(matches!(
            &expanded[5],
            ConnectionEntry::Folder { full_path, depth: 1, .. } if full_path == "Prod/US"
        ));
        assert!(matches!(
            &expanded[6],
            ConnectionEntry::Item { index: 1, depth: 2 }
        ));

        let mut collapsed = BTreeSet::new();
        collapsed.insert("Prod/EU".to_owned());
        let partial = connection_tree(&configs, &collapsed);
        assert!(
            !partial
                .iter()
                .any(|e| matches!(e, ConnectionEntry::Item { index: 0, .. }))
        );
        assert!(
            partial
                .iter()
                .any(|e| matches!(e, ConnectionEntry::Item { index: 1, .. }))
        );

        collapsed.insert("Prod".to_owned());
        let hidden = connection_tree(&configs, &collapsed);
        assert_eq!(hidden.len(), 2); // Only "Prod" header + root item "c"
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ConnectionEntry {
    Folder {
        full_path: String,
        label: String,
        depth: usize,
        collapsed: bool,
    },
    Item {
        index: usize,
        depth: usize,
    },
}

fn folder_segments(raw: Option<&str>) -> Vec<&str> {
    raw.into_iter()
        .flat_map(|s| s.split('/'))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// The connection that `config` is a profile of. A profile whose connection is missing, for
/// example after a partial sync, is an ordinary connection.
pub(super) fn profile_parent<'a>(
    configs: &'a [ConnectionConfig],
    config: &ConnectionConfig,
) -> Option<&'a ConnectionConfig> {
    let id = config.profile_of.as_deref()?;
    configs
        .iter()
        .find(|c| c.id == id && c.id != config.id && c.profile_of.is_none())
}

fn connection_tree(
    configs: &[ConnectionConfig],
    collapsed_folders: &BTreeSet<String>,
) -> Vec<ConnectionEntry> {
    let mut entries = Vec::new();
    let mut emitted_folders = BTreeSet::new();
    let mut ordered_folders: Vec<Vec<String>> = Vec::new();

    for config in configs {
        if profile_parent(configs, config).is_some() {
            continue;
        }
        let segs: Vec<String> = folder_segments(config.folder.as_deref())
            .into_iter()
            .map(str::to_owned)
            .collect();
        if !ordered_folders.contains(&segs) {
            ordered_folders.push(segs);
        }
    }
    ordered_folders.sort();

    for segs in ordered_folders {
        let mut hidden = false;
        let mut prefix = String::new();
        for (depth, seg) in segs.iter().enumerate() {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            if hidden {
                break;
            }
            let collapsed = collapsed_folders.contains(&prefix);
            if emitted_folders.insert(prefix.clone()) {
                entries.push(ConnectionEntry::Folder {
                    full_path: prefix.clone(),
                    label: seg.clone(),
                    depth,
                    collapsed,
                });
            }
            if collapsed {
                hidden = true;
            }
        }
        if hidden {
            continue;
        }
        let depth = segs.len();
        for (index, config) in configs.iter().enumerate() {
            let item_segs: Vec<&str> = folder_segments(config.folder.as_deref());
            if profile_parent(configs, config).is_none()
                && item_segs.len() == segs.len()
                && item_segs
                    .iter()
                    .zip(segs.iter())
                    .all(|(a, b)| *a == b.as_str())
            {
                entries.push(ConnectionEntry::Item { index, depth });
                entries.extend(
                    configs
                        .iter()
                        .enumerate()
                        .filter(|(_, profile)| {
                            profile_parent(configs, profile).is_some_and(|p| p.id == config.id)
                        })
                        .map(|(index, _)| ConnectionEntry::Item {
                            index,
                            depth: depth + 1,
                        }),
                );
            }
        }
    }
    entries
}

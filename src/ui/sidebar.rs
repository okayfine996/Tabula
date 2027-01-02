use std::{path::Path as FilePath, time::Duration};

use chrono::{Local, NaiveDate, NaiveDateTime};
use gpui_kit::component::tooltip::Tooltip;

use super::*;
use crate::{
    engine::{DataModel, PLAIN},
    i18n::{by_locale, count_text, tf, tr},
    studio::object::Kind,
};

/// How long the second click of a double click may take.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

impl Render for SidebarDockPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self
            .workspace
            .update(cx, |s, cx| {
                s.sidebar(
                    &self.object_scroll,
                    &mut self.connections,
                    &mut self.tree,
                    window,
                    cx,
                )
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

/// The scroll position of the connections above the object tree.
#[derive(Debug, Default)]
pub(super) struct ConnectionList {
    scroll: ScrollHandle,
    /// The connection last brought into view, so that only a switch moves the list.
    revealed: Option<String>,
}

impl ConnectionList {
    /// Brings `row` into view when `active` is not the connection shown before.
    fn reveal(&mut self, active: Option<&str>, row: Option<usize>) {
        if self.revealed.as_deref() == active {
            return;
        }
        self.revealed = active.map(ToOwned::to_owned);
        if let Some(row) = row {
            self.scroll.scroll_to_item(row);
        }
    }
}

/// Splits a stored local time into a day as people name it and the time of that day.
fn moment(stored: &str, today: NaiveDate) -> (SharedString, String) {
    let Ok(time) = NaiveDateTime::parse_from_str(stored, "%Y-%m-%d %H:%M:%S") else {
        return (stored.to_owned().into(), String::new());
    };
    let day = time.date();
    let name = if day == today {
        tr("今天").into()
    } else if day.succ_opt() == Some(today) {
        tr("昨天").into()
    } else {
        day.format("%Y-%m-%d").to_string().into()
    };
    (name, time.format("%H:%M").to_string())
}

/// The start of a query, short enough to read in a tooltip.
fn sql_excerpt(sql: &str) -> String {
    const LINES: usize = 12;
    const CHARS: usize = 600;
    let sql = sql.trim();
    let lines = sql.lines().take(LINES).collect::<Vec<_>>().join("\n");
    let mut excerpt = lines.chars().take(CHARS).collect::<String>();
    if excerpt.len() < lines.len() || sql.lines().count() > LINES {
        excerpt.push_str(" …");
    }
    excerpt
}

/// Names a section of the history list.
fn list_heading(label: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .pl_2()
        .pt_2()
        .pb_1()
        .text_xs()
        .text_color(muted())
        .child(label.into())
}

#[derive(Clone, Copy)]
enum Group {
    Table,
    View,
    Index,
    Function,
    Query,
}
impl Group {
    fn icon(self) -> I {
        match self {
            Self::Table => table_icon(false),
            Self::View => table_icon(true),
            Self::Index => I::ListTree,
            Self::Function => I::SquareFunction,
            Self::Query => I::SquareTerminal,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Table => by_locale("表", "Tables"),
            Self::View => by_locale("视图", "Views"),
            Self::Index => by_locale("索引", "Indexes"),
            Self::Function => by_locale("函数", "Functions"),
            Self::Query => by_locale("查询", "Queries"),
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
        matches!(
            self,
            Self::Object(Group::Table | Group::View | Group::Query, _)
        )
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

/// The row to scroll to so that `row` is in view: one further, because the edge of the list fades.
fn row_past(row: usize, count: usize, scroll: &UniformListScrollHandle) -> usize {
    let state = scroll.0.borrow();
    let above = state.last_item_size.is_some_and(|size| {
        let height = size.contents.height / count.max(1) as f32;
        height * row as f32 <= -state.base_handle.offset().y
    });
    if above {
        row.saturating_sub(1)
    } else {
        (row + 1).min(count.saturating_sub(1))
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
    expanded: [bool; 5],
    filter: String,
    saved_queries: Vec<String>,
}

#[derive(Default)]
pub(super) struct TreeCache {
    key: Option<TreeKey>,
    nodes: Rc<Vec<Node>>,
    /// The table last brought into view, and whether the card below the list was there.
    revealed: Option<(String, bool)>,
}

impl TreeCache {
    /// The row to scroll to when the open table changes, or when the card takes room from the list.
    fn reveal(
        &mut self,
        table: Option<&str>,
        card: bool,
        scroll: &UniformListScrollHandle,
    ) -> Option<usize> {
        let now = table.map(|table| (table.to_owned(), card));
        if self.revealed == now {
            return None;
        }
        self.revealed = now;
        let row = self.nodes.iter().position(|node| {
            matches!(
                node,
                Node::Object(Group::Table | Group::View, name) if Some(name.as_str()) == table
            )
        })?;
        Some(row_past(row, self.nodes.len(), scroll))
    }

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
                workspace.session.queries_expanded,
            ],
            filter,
            saved_queries: workspace
                .saved_queries
                .iter()
                .map(|q| q.name.clone())
                .collect(),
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
                    (Group::Query, &key.saved_queries, true),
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
        groups: [(Group, &[String], bool); 5],
    ) -> Vec<Node> {
        let model = self.kind.as_ref().map(|kind| kind.info().model);
        let query = self.filter.trim();
        let mut nodes = Vec::new();
        for ((group, items, loaded), expanded) in groups.into_iter().zip(self.expanded) {
            if self.grouped && !matches!(group, Group::Table | Group::View)
                || model == Some(DataModel::KeyValue)
                    && !matches!(group, Group::Table | Group::Query)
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
            if count == 0 && (!query.is_empty() || self.grouped || matches!(group, Group::Query)) {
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

/// A command for the table that is named at the bottom of the sidebar.
fn table_command(id: &'static str, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .h(px(22.))
        .px_1()
        .text_size(px(11.))
        .text_color(subtext())
        .label(label)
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
        shown: &mut ConnectionList,
        tree: &mut TreeCache,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // In a low window the object tree needs the height more than what surrounds it.
        let window_height = window.viewport_size().height;
        let low = window_height < px(700.);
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
        let tabs = tab_strip_row()
            .pl_3()
            .pr_1()
            .gap_0p5()
            .child(div().flex_1().font_semibold().truncate().child(if history {
                tr("查询历史")
            } else {
                tr("数据库")
            }))
            .child(trailing)
            .when(!history, |bar| {
                let owner = cx.entity();
                bar.child(
                    icon_btn("new-connection", I::DatabasePlus, tr("新建连接"))
                        .tooltip(format!(
                            "{}  {}",
                            tr("新建连接"),
                            self.shortcut_hint("new_connection", cx)
                        ))
                        .on_click(cx.listener(|s, _, w, cx| s.new_connection(w, cx))),
                )
                .child(
                    icon_btn("connection-tools", I::Ellipsis, tr("管理连接")).dropdown_menu(
                        move |m, _, _| {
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
                        },
                    ),
                )
            });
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
        let mut connections = column().px_1();
        let entries = connection_tree(&self.configs, &self.collapsed_connection_folders);
        let active_row = active.and_then(|active| {
            entries.iter().position(|entry| {
                matches!(entry, ConnectionEntry::Item { index, .. }
                    if self.configs.get(*index).is_some_and(|c| c.id == active.id))
            })
        });
        shown.reveal(active.map(|active| active.id.as_str()), active_row);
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
                        one_line(&tf!("连接失败 · {error}", "Connection failed · {error}"))
                    } else if session.is_some_and(|session| session.is_running) {
                        tr("正在执行查询…").to_owned()
                    } else if c.is_demo {
                        tr("SQLite · 内存示例").to_owned()
                    } else {
                        format!(
                            "{} · {}",
                            c.kind.info().name,
                            environment_label(&c.environment)
                        )
                    };
                    let status = if failure.is_some() {
                        tr("连接失败").to_owned()
                    } else if self.is_opening(&id)
                        || session.is_some_and(|session| session.is_running)
                    {
                        label.clone()
                    } else if production(&c.environment) {
                        environment_label(&c.environment).to_string()
                    } else {
                        c.kind.info().name.to_owned()
                    };
                    let hint = SharedString::from(format!("{} · {label}", c.name));
                    connections = connections.child(
                        row()
                            .id(SharedString::from(format!("connection-{id}")))
                            .test_support()
                            .role(Role::TreeItem)
                            .aria_label(c.name.clone())
                            .aria_selected(current)
                            .map(reachable)
                            .group("connection")
                            .h(rems(1.875))
                            .flex_shrink_0()
                            .rounded_sm()
                            .pl(px(8.0 + depth as f32 * 14.0))
                            .gap_1p5()
                            .when(current, |r| r.bg(hover()).font_medium())
                            .when(!current, |r| r.hover(|s| s.bg(hover())))
                            .tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx))
                            .child(engine_icon(&c.kind))
                            .child(div().flex_1().min_w_0().truncate().child(c.name.clone()))
                            .when(session.is_some() || c.color.is_some(), |r| {
                                r.child(dot(connection_color(c)))
                            })
                            .child(
                                div()
                                    .max_w(rems(5.))
                                    .text_size(rems(0.6875))
                                    .text_color(
                                        if failure.is_some() || production(&c.environment) {
                                            danger()
                                        } else {
                                            muted()
                                        },
                                    )
                                    .truncate()
                                    .child(status),
                            )
                            .child(
                                icon_btn(format!("conn-menu-{id}"), I::Ellipsis, tr("连接操作"))
                                    .size(px(26.))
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
        let height = match (active.is_some(), low) {
            (false, _) => px(364.),
            (_, true) => px(90.),
            // A taller window has room for more connections above the object tree.
            _ => (window_height * 0.22).clamp(px(150.), px(270.)),
        };
        sidebar = sidebar.child(
            div()
                .relative()
                .flex_shrink_0()
                .py_1()
                .child(
                    div()
                        .relative()
                        .child(
                            connections
                                .id("connection-list")
                                .max_h(height)
                                .overflow_y_scroll()
                                .track_scroll(&shown.scroll),
                        )
                        .child(scroll_fade_around(&shown.scroll, active_row, panel())),
                )
                .vertical_scrollbar(&shown.scroll),
        );
        sidebar = if let Some(config) = active {
            let input = &self.fields.object_filter;
            let filter = input.read(cx).value().to_string();
            let searching = !filter.trim().is_empty() && input.focus_handle(cx).is_focused(window);
            let nodes = tree.visible(self, filter);
            let card = self.object_info_strip(low, cx);
            if let Some(row) = tree.reveal(self.open_object(), card.is_some(), scroll) {
                let scroll = scroll.clone();
                // The second click of a double click must not land on another table.
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(DOUBLE_CLICK).await;
                    scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
                .detach();
            }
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
                        .mx_2()
                        .mb_1()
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
                                        list_scroll.scroll_to_item(
                                            row_past(next, nodes.len(), &list_scroll),
                                            ScrollStrategy::Nearest,
                                        );
                                        cx.notify();
                                    }
                                    "enter" => {
                                        let Some(Node::Object(group, name)) =
                                            cursor.and_then(|i| nodes.get(i))
                                        else {
                                            return;
                                        };
                                        if matches!(group, Group::Query) {
                                            s.open_saved_query_by_name(name, window, cx);
                                        } else if modifiers.shift {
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
                            text_field(input)
                                .aria_label(tr("搜索数据库对象"))
                                .prefix(glyph(I::Search, 14.).text_color(muted()))
                                .cleanable(true),
                        ),
                )
                .child(
                    row()
                        .h(TAB_STRIP_HEIGHT)
                        .flex_shrink_0()
                        .pl_3()
                        .pr_1()
                        .gap_1()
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
                        .child({
                            let menu_owner = cx.entity();
                            let model = config.kind.info().model;
                            let read_only = config.read_only;
                            let new_object_label = match model {
                                DataModel::Document => tr("新建集合"),
                                DataModel::KeyValue => tr("新建键"),
                                _ => tr("新建表"),
                            };
                            icon_btn("new-table", I::Plus, tr("新建")).dropdown_menu(
                                move |menu, _, _| {
                                    menu.min_w(px(164.))
                                        .item(item(
                                            &menu_owner,
                                            tr("新建查询"),
                                            I::SquareTerminal,
                                            |s, w, cx| s.new_query_tab(w, cx),
                                        ))
                                        .item(
                                            item(
                                                &menu_owner,
                                                new_object_label,
                                                object_icon(Some(model), false),
                                                move |s, w, cx| {
                                                    if model == DataModel::Document {
                                                        s.show_tool(
                                                            studio::Page::Documents,
                                                            None,
                                                            w,
                                                            cx,
                                                        );
                                                        if let Some(p) = &s.studio {
                                                            p.update(cx, |s, cx| {
                                                                s.create_collection_form(cx)
                                                            });
                                                        }
                                                    } else if model == DataModel::KeyValue {
                                                        s.show_tool(
                                                            studio::Page::Redis,
                                                            None,
                                                            w,
                                                            cx,
                                                        );
                                                        if let Some(p) = &s.studio {
                                                            p.update(cx, |s, cx| {
                                                                s.new_key_form(w, cx)
                                                            });
                                                        }
                                                    } else {
                                                        s.open_ddl_designer(true, w, cx)
                                                    }
                                                },
                                            )
                                            .disabled(read_only),
                                        )
                                },
                            )
                        }),
                )
                .child(list)
                .children(card)
        } else {
            sidebar.child(div().flex_1())
        };
        shell
            .child(motion::enter_surface(
                ("sidebar-body", 0usize),
                sidebar,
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
            menu = menu.item(item(
                owner,
                by_locale(tr("连接"), "Connect"),
                I::Plug,
                move |s, w, cx| {
                    if s.configs.get(index).is_some_and(|c| c.is_demo) {
                        s.open_demo(w, cx);
                    } else {
                        s.connect(index, cx);
                    }
                },
            ));
        }
        if !active {
            menu = menu.separator();
            for page in Self::local_tools(&config) {
                let target = config.clone();
                let (label, icon, _) = page.info();
                menu = menu.item(item(owner, label, icon, move |s, w, cx| {
                    s.open_local_tool(page, &target, w, cx)
                }));
            }
            menu = menu.separator();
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

    /// The table or view of the tab in front, when it is in the database of the sidebar.
    fn open_object(&self) -> Option<&str> {
        self.query_tabs
            .get(self.active_tab_index)
            .and_then(QueryTab::object)
            .filter(|(source, _)| {
                self.session
                    .active
                    .as_ref()
                    .is_some_and(|a| source.matches(&a.config))
            })
            .map(|(_, table)| table)
    }

    fn object_list(
        &self,
        nodes: Rc<Vec<Node>>,
        cursor: Option<usize>,
        scroll: &UniformListScrollHandle,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected_table = self.open_object().map(ToOwned::to_owned);
        let active_saved_query = self
            .query_tabs
            .get(self.active_tab_index)
            .filter(|tab| tab.is_sql())
            .and_then(|tab| {
                tab.panel
                    .read(cx)
                    .saved_query
                    .as_ref()
                    .map(|(_, n)| n.clone())
            });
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
                        chip(("object-category", group as usize))
                            .w_full()
                            .h(rems(1.625))
                            .gap_1p5()
                            .pl_2()
                            .rounded_sm()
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
                                            Group::Query => {
                                                s.session.queries_expanded =
                                                    !s.session.queries_expanded;
                                            }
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
                                                        Some(studio::Target::create(Kind::View)),
                                                        w,
                                                        cx,
                                                    )
                                                },
                                            ));
                                        }
                                        Group::Index => {
                                            menu = Self::object_group_items(
                                                menu,
                                                &header_owner,
                                                Kind::Index,
                                                tr("新建索引"),
                                                cx,
                                            );
                                        }
                                        Group::Function => {
                                            menu = Self::object_group_items(
                                                menu,
                                                &header_owner,
                                                Kind::Function,
                                                tr("新建函数"),
                                                cx,
                                            );
                                        }
                                        Group::Query => {
                                            return menu.item(item(
                                                &header_owner,
                                                tr("新建查询"),
                                                I::Plus,
                                                |s, w, cx| s.new_query_tab(w, cx),
                                            ));
                                        }
                                    }
                                    if menu.is_empty() {
                                        return menu.item(item(
                                            &header_owner,
                                            tr("刷新对象目录"),
                                            I::RefreshCw,
                                            |s, _, cx| s.refresh_objects(cx),
                                        ));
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
                        let is_saved_query = matches!(group, Group::Query);
                        let current = cursor.is_none()
                            && if is_saved_query {
                                active_saved_query.as_ref() == Some(name)
                            } else {
                                selected_table.as_ref() == Some(name)
                            };
                        let is_view = matches!(group, Group::View);
                        let materialized =
                            is_view && owner.read(app).session.materialized_views.contains(name);
                        let clickable = matches!(group, Group::Table | Group::View);
                        let name = name.clone();
                        let menu_name = name.clone();
                        let owner = owner.clone();
                        let menu_owner = owner.clone();
                        let key = format!("{}-{name}", *group as usize);
                        let row =
                            row()
                                .id(SharedString::from(format!("db-object-{key}")))
                                .test_support()
                                .role(Role::TreeItem)
                                .aria_label(name.clone())
                                .aria_selected(current)
                                .h(rems(1.625))
                                .w_full()
                                .pl(rems(0.875))
                                .pr_2()
                                .gap_1p5()
                                .rounded_sm()
                                .text_size(rems(0.8125))
                                .text_color(if current { accent() } else { subtext() })
                                .when(current, |r| r.bg(selected()).font_medium())
                                .when(pointed, |r| r.bg(hover()).text_color(ink()).font_medium())
                                .child(
                                    div()
                                        .w(rems(1.25))
                                        .h_full()
                                        .flex_shrink_0()
                                        .border_l_1()
                                        .border_color(line()),
                                )
                                .child(
                                    div().w(rems(1.125)).flex_shrink_0().child(
                                        glyph(
                                            match (model, group) {
                                                (_, Group::Table) => object_icon(model, false),
                                                (_, Group::View) if materialized => I::Layers,
                                                _ => group.icon(),
                                            },
                                            14.,
                                        )
                                        .text_color(if current { accent() } else { muted() }),
                                    ),
                                )
                                .child(readable(
                                    div().truncate().flex_1().child(name.clone()),
                                    ("object-name", key),
                                    &name,
                                    155.,
                                ))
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
                        if is_saved_query {
                            let open_name = name.clone();
                            let menu_owner = menu_owner.clone();
                            let query_id = owner
                                .read(app)
                                .saved_queries
                                .iter()
                                .find(|q| q.name == name)
                                .map(|q| q.id);
                            return row
                                .hover(move |s| {
                                    if current {
                                        s.bg(selected()).text_color(accent())
                                    } else {
                                        s.bg(hover()).text_color(ink())
                                    }
                                })
                                .on_click(move |_, w, app| {
                                    owner.update(app, |s, cx| {
                                        s.open_saved_query_by_name(&open_name, w, cx);
                                    });
                                })
                                .context_menu(move |menu, _, _| {
                                    let Some(id) = query_id else {
                                        return menu;
                                    };
                                    menu.min_w(px(164.))
                                        .item(item(
                                            &menu_owner,
                                            tr("打开查询"),
                                            I::SquareTerminal,
                                            move |s, w, cx| s.open_saved_query(id, w, cx),
                                        ))
                                        .item(item(
                                            &menu_owner,
                                            tr("重命名查询…"),
                                            I::Pencil,
                                            move |s, w, cx| s.prompt_rename_saved_query(id, w, cx),
                                        ))
                                        .separator()
                                        .item(
                                            item(
                                                &menu_owner,
                                                tr("删除查询"),
                                                I::Trash,
                                                move |s, w, cx| {
                                                    s.prompt_delete_saved_query(id, w, cx)
                                                },
                                            )
                                            .danger(),
                                        )
                                })
                                .into_any_element();
                        }
                        if !clickable {
                            let ty = if matches!(group, Group::Function) {
                                Kind::Function
                            } else {
                                Kind::Index
                            };
                            let supported = owner
                                .read(app)
                                .session
                                .active
                                .as_ref()
                                .is_some_and(|a| Kind::available(&a.config.kind).contains(&ty));
                            if !supported {
                                return row.into_any_element();
                            }
                            return row
                                .map(reachable)
                                .hover(|r| r.bg(hover()).text_color(ink()))
                                .on_click(move |_, w, app| {
                                    owner.update(app, |s, cx| {
                                        s.show_object(studio::Target::show(ty, name.clone()), w, cx)
                                    })
                                })
                                .context_menu(move |menu, _, _| {
                                    Self::object_menu(menu, &menu_owner, ty, &menu_name)
                                })
                                .into_any_element();
                        }
                        row
                            // Set in both states, as in `choice_chip`, so that no old hover color
                            // stays.
                            .hover(move |s| {
                                if current {
                                    s.bg(selected()).text_color(accent())
                                } else {
                                    s.bg(hover()).text_color(ink())
                                }
                            })
                            .on_click(move |click, w, app| {
                                owner.update(app, |s, cx| {
                                    s.browse_table(&name, click.click_count() >= 2, w, cx);
                                });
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
                        .h(rems(1.625))
                        .pl(rems(2.))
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
            .relative()
            .px_1()
            .child(list)
            .child(scroll_fade(&scroll.0.borrow().base_handle, panel()))
    }

    /// What the active connection keeps: tables, collections or keys.
    pub(super) fn data_model(&self) -> Option<DataModel> {
        self.session
            .active
            .as_ref()
            .map(|active| active.config.kind.info().model)
    }

    fn object_info_strip(&self, low: bool, cx: &mut Context<Self>) -> Option<Div> {
        let schema = self.schema.lock().clone()?;
        let is_view = self.selected_table_is_view;
        let filtered =
            !self.visual_conditions.is_empty() || !self.fields.filter.read(cx).value().is_empty();
        let designable = self
            .session
            .active
            .as_ref()
            .is_some_and(|active| active.config.kind.engine().design().is_some());
        let model = self.data_model();
        // Each fact stays whole. The ones that do not fit go to the next line.
        let mut facts = Vec::with_capacity(4);
        if let Some(n) = self.grid_total_rows.filter(|_| !filtered) {
            facts.push(tf!("{} 行", "Rows: {}", count_text(n)));
        }
        // The columns of a key only say how its value is shown.
        if model != Some(DataModel::KeyValue) {
            facts.push(tf!("{} 字段", "Columns: {}", schema.columns.len()));
            if !is_view {
                facts.push(tf!("{} 索引", "Indexes: {}", schema.indexes.len()));
            }
            if !is_view && model != Some(DataModel::Document) && self.has_foreign_keys() {
                facts.push(tf!(
                    "{} 外键",
                    "Foreign keys: {}",
                    schema.foreign_keys.len()
                ));
            }
        }
        let table_name = schema.name.clone();
        let struct_name = table_name.clone();
        Some(
            column()
                .flex_shrink_0()
                .pl_4()
                .pr_3()
                .py_2()
                .gap_1()
                .bg(stripe())
                .border_t_1()
                .border_color(hairline())
                .child(
                    row()
                        .gap_2()
                        .child(glyph(object_icon(model, is_view), 13.).text_color(accent()))
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .font_semibold()
                                .text_size(px(12.))
                                .child(table_name),
                        )
                        .when(!is_view && designable, |r| {
                            r.child(table_command("info-design", tr("设计")).on_click(
                                cx.listener(|s, _, w, cx| s.open_ddl_designer(false, w, cx)),
                            ))
                        })
                        .child(
                            table_command("info-struct", tr("结构")).on_click(cx.listener(
                                move |s, _, w, cx| {
                                    s.open_structure_tab(&struct_name, is_view, w, cx)
                                },
                            )),
                        ),
                )
                .when(!low, |c| {
                    c.child(
                        row()
                            .flex_wrap()
                            .gap_x_3()
                            .text_size(px(11.))
                            .text_color(muted())
                            .children(
                                facts
                                    .into_iter()
                                    .map(|fact| div().flex_shrink_0().child(fact)),
                            ),
                    )
                }),
        )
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
            self.draft_changed(input.entity_id(), cx);
            *self.notice.lock() = tr("已插入代码片段").into();
            cx.notify();
        } else {
            self.open_sql_copy(snippet, w, cx);
        }
    }
    /// One query that ran, with `time` as the heading above it leaves it.
    fn history_row(&self, entry: &HistoryEntry, time: String, cx: &Context<Self>) -> Stateful<Div> {
        let id = entry.id;
        let marked = entry.favorite;
        let sql = entry.sql.clone();
        let (outcome_color, outcome) = outcome_label(&entry.status, entry.rows);
        let title = sql
            .lines()
            .find(|line| !line.trim().starts_with("--") && !line.trim().is_empty())
            .unwrap_or(&sql)
            .to_owned();
        let source = if matches!(entry.database.as_str(), "" | ":memory:") {
            entry.connection.clone()
        } else {
            // A database file is known by its name, not by its folders.
            let database = FilePath::new(&entry.database)
                .file_name()
                .map_or(entry.database.as_str().into(), |name| {
                    name.to_string_lossy()
                });
            format!("{} / {database}", entry.connection)
        };
        // What the row cuts stays readable here.
        let language = self.session.language();
        let excerpt = SharedString::from(sql_excerpt(&sql));
        let hint = SharedString::from(format!("{source} · {}", entry.created_at));
        let author = if entry.by_agent { "Agent · " } else { "" };
        let facts = format!(
            "{author}{outcome} · {} · {source}",
            duration_label(entry.elapsed_ms)
        );
        column()
            .id(format!("history-{id}"))
            .map(pressable)
            .flex_shrink_0()
            .px_2()
            .py_1p5()
            .gap(px(2.))
            .cursor_pointer()
            .rounded(px(7.))
            .hover(|s| s.bg(hover()))
            .tooltip(move |window, cx| {
                let (hint, excerpt) = (hint.clone(), excerpt.clone());
                Tooltip::element(move |_, _| {
                    let sql = SqlText::new(("history-sql", id as u64), language, excerpt.clone());
                    column()
                        .max_w(px(460.))
                        .py_1()
                        .gap(px(6.))
                        .child(div().text_size(px(12.)).text_color(ink()).child(sql))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(muted())
                                .child(hint.clone()),
                        )
                })
                .build(window, cx)
            })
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
                                s.edit_history(move |state| state.set_favorite(id, !marked), cx);
                            })),
                    ),
            )
            .child(
                row()
                    .gap(px(5.))
                    .text_size(px(11.))
                    .text_color(muted())
                    .child(dot(outcome_color))
                    .child(div().flex_1().min_w_0().truncate().child(facts))
                    .child(div().flex_shrink_0().child(time)),
            )
            .on_click(cx.listener(move |s, _, w, cx| s.open_sql_copy(&sql, w, cx)))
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
        let today = Local::now().date_naive();
        let mut runs = Vec::with_capacity(entries.len());
        let mut last_day = None;
        for entry in entries {
            let (day, time) = moment(&entry.created_at, today);
            let time = if favorites {
                // Favorites are few and from any day, so each says its own.
                day.to_string()
            } else {
                if last_day.as_ref() != Some(&day) {
                    runs.push(list_heading(day.clone()).into_any_element());
                    last_day = Some(day);
                }
                time
            };
            runs.push(self.history_row(entry, time, cx).into_any_element());
        }
        let active_kind = self.session.active.as_ref().map(|a| &a.config.kind);
        let needle = query.trim().to_lowercase();
        let wanted = |title: &str, sql: &str| {
            title.to_lowercase().contains(&needle) || sql.to_lowercase().contains(&needle)
        };
        let templates = builtin_snippets(active_kind)
            .iter()
            .enumerate()
            .filter(|(_, (title, sql))| wanted(tr(title), sql))
            .collect::<Vec<_>>();
        let saved = self
            .snippet_entries
            .iter()
            .filter(|snippet| wanted(&snippet.name, &snippet.sql))
            .collect::<Vec<_>>();
        let (has_templates, has_saved) = (!templates.is_empty(), !saved.is_empty());
        let builtins = templates.into_iter().map(|(i, &(title, sql))| {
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
        let snippets = saved.into_iter().map(|snippet| {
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
                        .child(readable(
                            div().truncate().child(name.clone()),
                            ("snippet-name", name.clone()),
                            &name,
                            125.,
                        ))
                        .child(
                            div()
                                .text_color(muted())
                                .text_size(px(11.))
                                .truncate()
                                .child({
                                    let (day, time) = moment(&snippet.updated_at, today);
                                    format!("{day} {time}")
                                }),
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
                .when(has_saved, |list| {
                    list.child(list_heading(tr("SQL 片段"))).children(snippets)
                })
                .when(has_templates, |list| {
                    list.child(list_heading(tr("常用模板")))
                })
                .children(builtins)
                .when(favorites || empty, |list| {
                    list.child(list_heading(if favorites {
                        tr("已收藏")
                    } else {
                        tr("最近执行")
                    }))
                })
                .when(empty, |list| {
                    list.child(div().p_3().text_xs().text_color(muted()).child(
                        if needle.is_empty() {
                            tr("没有查询记录")
                        } else {
                            tr("没有匹配的记录")
                        },
                    ))
                })
                .children(runs);
        column()
            .flex_1()
            .overflow_hidden()
            .child(
                div().p_3().child(
                    text_field(search)
                        .cleanable(true)
                        .prefix(glyph(I::Search, 14.).text_color(muted())),
                ),
            )
            .child(side_list(list, panel()))
            .child(
                row()
                    .flex_shrink_0()
                    .p_2()
                    .gap_1()
                    .border_t_1()
                    .border_color(line())
                    .child(div().flex_1().child(text_field(&self.fields.snippet_name)))
                    .child(
                        icon_btn("save-snippet", I::BookmarkPlus, tr("保存当前 SQL 为片段"))
                            .disabled(
                                !self
                                    .query_tabs
                                    .get(self.active_tab_index)
                                    .is_some_and(QueryTab::is_sql),
                            )
                            .on_click(cx.listener(|s, _, w, cx| {
                                let name = s.fields.snippet_name.read(cx).value().to_string();
                                let Some(tab) =
                                    s.query_tabs.get(s.active_tab_index).filter(|t| t.is_sql())
                                else {
                                    return;
                                };
                                let sql = tab.state.read(cx).value().to_string();
                                s.save_named_snippet(name, sql, w, cx);
                            })),
                    ),
            )
    }
}

fn builtin_snippets(kind: Option<&DatabaseKind>) -> &'static [(&'static str, &'static str)] {
    kind.map_or(&PLAIN, |kind| kind.engine().editor()).snippets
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

#[cfg(test)]
mod tests {
    use anyhow::Context as _;
    use chrono::NaiveDate;

    use super::{BTreeSet, Group, Node, TreeKey, moment, move_cursor, sql_excerpt, tr};

    #[test]
    fn test_should_cut_only_a_long_query_for_the_tooltip() {
        assert_eq!(sql_excerpt("\nSELECT 1;\n"), "SELECT 1;");
        let tall = sql_excerpt(&"SELECT 1;\n".repeat(20));
        assert_eq!(tall.lines().count(), 12);
        assert!(tall.ends_with(" …"));
        let wide = sql_excerpt(&"字".repeat(700));
        assert_eq!(wide.chars().count(), 602);
    }

    #[test]
    fn test_should_name_the_days_close_to_today() -> anyhow::Result<()> {
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).context("a valid day");
        let today = day(2027, 1, 1)?;
        let name = |stored: &str| moment(stored, today);
        assert_eq!(
            name("2027-01-01 08:05:59"),
            (tr("今天").into(), "08:05".into())
        );
        assert_eq!(
            name("2026-12-31 23:59:00"),
            (tr("昨天").into(), "23:59".into())
        );
        assert_eq!(
            name("2026-12-30 10:00:00"),
            ("2026-12-30".into(), "10:00".into())
        );
        assert_eq!(name("unknown"), ("unknown".into(), String::new()));
        Ok(())
    }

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
        let groups: [(Group, &[String], bool); 5] = [
            (Group::Table, &items, true),
            (Group::View, &items, true),
            (Group::Index, &indexes, true),
            (Group::Function, &[], true),
            (Group::Query, &[], true),
        ];
        let mut key = TreeKey {
            grouped: false,
            membership: 0,
            kind: None,
            revision: 1,
            loading: false,
            expanded: [false; 5],
            filter: String::new(),
            saved_queries: Vec::new(),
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

        key.filter.clear();
        key.saved_queries.push("monthly_revenue".into());
        key.expanded[Group::Query as usize] = true;
        let mut saved_queries = groups;
        saved_queries[Group::Query as usize].1 = &key.saved_queries;
        assert!(matches!(
            key.project(&views, saved_queries).as_slice(),
            [
                Node::Header(Group::Table, false, Some(500)),
                Node::Header(Group::View, false, Some(1)),
                Node::Header(Group::Index, false, Some(1)),
                Node::Header(Group::Function, false, Some(0)),
                Node::Header(Group::Query, true, Some(1)),
                Node::Object(Group::Query, name),
            ] if name == "monthly_revenue"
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

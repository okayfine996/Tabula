use gpui_kit::component::{Selectable as _, TitleBar, tooltip::Tooltip};

use super::*;
use crate::{
    engine::DataModel,
    i18n::{count_text, reads_as_failure, tf, tr},
};

/// The number in what a server says about its version, without the build that follows.
fn version_number<'a>(version: &'a str, engine: &str) -> &'a str {
    version
        .strip_prefix(engine)
        .unwrap_or(version)
        .split_whitespace()
        .next()
        .and_then(|number| number.split('-').next())
        .unwrap_or_default()
}

fn brand(size: f32) -> Svg {
    svg()
        .path("tabula-mark.svg")
        .flex_shrink_0()
        .size(px(size))
        .text_color(accent())
}

impl SqlEditorDockPanel {
    /// The connection that the tab runs on, and whether it is open. The name shows only when the
    /// tabs or the active connection leave a choice; repeated on every tab it only takes room.
    fn connection_label(&self, cx: &App) -> Option<Div> {
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        let id = self
            .grid_context
            .as_ref()
            .map(|grid| &grid.source)
            .or_else(|| self.structure_context.as_ref().map(|tab| &tab.source))
            .map(|source| &source.connection_id)
            .or(self.connection.as_ref())?;
        let config = workspace.configs.iter().find(|config| &config.id == id)?;
        let color = connection_color(config);
        let ambiguous = workspace
            .query_tabs
            .iter()
            .filter_map(QueryTab::connection)
            .chain(
                workspace
                    .session
                    .active
                    .as_ref()
                    .map(|active| active.config.id.as_str()),
            )
            .any(|other| other != id);
        Some(
            row()
                .gap(px(5.))
                .flex_shrink_0()
                .text_size(px(11.))
                .text_color(muted())
                .child(if workspace.session_for(id).is_some() {
                    dot(color)
                } else {
                    // Hollow as well as gray, so the state does not depend on telling colors apart.
                    dot(transparent_black())
                        .border_1()
                        .border_color(soft_icon())
                })
                .when(ambiguous, |label| {
                    label.child(div().max_w(px(90.)).truncate().child(config.name.clone()))
                }),
        )
    }

    pub(super) fn note_group_size(&mut self, group: &Entity<TabGroup>, cx: &mut Context<Self>) {
        let alone = group.read(cx).panels().len() == 1;
        if self.alone_in_group != alone {
            self.alone_in_group = alone;
            cx.notify();
        }
    }

    pub(super) fn tab_caption(&self, cx: &App) -> impl IntoElement + use<> {
        let (icon, title) = if let Some(grid) = &self.grid_context {
            (
                object_icon(grid.source.model(), grid.is_view),
                grid.source.qualified_title(&grid.table),
            )
        } else if let Some(schema) = &self.structure_context {
            (
                I::Columns3,
                tf!(
                    "{} · 结构",
                    "{} · Structure",
                    schema.source.qualified_title(&schema.table)
                ),
            )
        } else if let Some(name) = self.script_path.as_ref().and_then(|p| p.file_name()) {
            (I::FileCode, name.to_string_lossy().into_owned())
        } else if self.title == "Welcome" {
            (I::House, tr("开始").into())
        } else {
            (I::SquareTerminal, self.title.replace("Query ", tr("查询 ")))
        };
        let owner = self.workspace.clone();
        let menu_owner = self.workspace.clone();
        let id = self.editor.entity_id();
        row()
            .id(("tab-caption", id))
            // Opening a second document must not move the first one.
            .map(|tab| {
                if self.alone_in_group {
                    in_dock_title(tab)
                } else {
                    tab.pl_3()
                }
            })
            .gap(px(7.))
            .pr_1()
            .h(px(28.))
            .max_w(px(300.))
            .text_size(px(13.))
            .font_medium()
            .child(
                glyph(icon, 15.).text_color(if self.structure_context.is_some() {
                    info()
                } else {
                    accent()
                }),
            )
            .child(
                div()
                    .id(("tab-title", id))
                    .role(Role::Label)
                    .aria_label(title.clone())
                    .min_w_0()
                    .truncate()
                    .child(title),
            )
            .children(self.connection_label(cx))
            .when(self.title != "Welcome", |tab| {
                tab.child(
                    row()
                        .id(("close-editor", id))
                        .role(Role::Button)
                        .aria_label(tr("关闭标签"))
                        .ml_1()
                        .size(px(18.))
                        .flex_shrink_0()
                        .justify_center()
                        .rounded(px(4.))
                        .text_color(soft_icon())
                        .hover(|s| s.bg(hover()).text_color(ink()))
                        .cursor_pointer()
                        .child(glyph(I::X, 12.))
                        .on_mouse_down(MouseButton::Left, |_, _, app| app.stop_propagation())
                        .on_click(move |_, window, app| {
                            app.stop_propagation();
                            let _ = owner.update(app, |this, cx| {
                                if let Some(ix) = this.tab_index(id) {
                                    this.close_query_tab(ix, window, cx);
                                }
                            });
                        }),
                )
            })
            .context_menu(move |menu, _, cx| match menu_owner.upgrade() {
                Some(owner) => tab_menu(menu, &owner, id, cx),
                None => menu,
            })
    }
}

/// The commands of the tab with the editor `id`.
fn tab_menu(menu: PopupMenu, owner: &Entity<Workspace>, id: EntityId, cx: &App) -> PopupMenu {
    let state = owner.read(cx);
    let alone = state.query_tabs.len() < 2;
    let welcome = state
        .tab_index(id)
        .and_then(|index| state.query_tabs.get(index))
        .is_none_or(|tab| tab.is_welcome);
    let reopen = !state.closed_queries.is_empty();
    menu.item(
        item(owner, tr("关闭标签"), I::X, move |s, w, cx| {
            if let Some(index) = s.tab_index(id) {
                s.close_query_tab(index, w, cx);
            }
        })
        .disabled(welcome),
    )
    .item(
        item(
            owner,
            tr("关闭其他标签"),
            I::PanelTopClose,
            move |s, w, cx| s.close_tabs_except(Some(id), w, cx),
        )
        .disabled(alone),
    )
    .item(
        item(owner, tr("关闭全部标签"), I::CopyX, |s, w, cx| {
            s.close_tabs_except(None, w, cx)
        })
        .disabled(alone && welcome),
    )
    .separator()
    .item(
        item(
            owner,
            tr("重新打开已关闭的查询"),
            I::FolderClock,
            |s, w, cx| s.reopen_query(w, cx),
        )
        .disabled(!reopen),
    )
}

/// Names a status message without its numbers, so that a running count is the same message.
fn notice_key(message: &str) -> SharedString {
    let words = message.chars().filter(|c| !c.is_ascii_digit());
    format!("status-notice-{}", words.collect::<String>()).into()
}

impl Workspace {
    /// Never restore a stale panel ID as a second copy of another editor.
    pub(super) fn layout_matches_tabs(&self, saved: &DockAreaState) -> bool {
        fn collect(panel: &PanelState, names: &mut BTreeSet<String>) {
            if panel.panel_name == "sql_editor"
                && let PanelInfo::Panel(info) = &panel.info
                && let Some(name) = info.get("title").and_then(|v| v.as_str())
            {
                names.insert(name.to_owned());
            }
            for child in &panel.children {
                collect(child, names);
            }
        }
        let mut names = BTreeSet::new();
        collect(&saved.center, &mut names);
        for dock in [&saved.left_dock, &saved.right_dock, &saved.bottom_dock]
            .into_iter()
            .flatten()
        {
            collect(dock.panel(), &mut names);
        }
        names.len() == self.query_tabs.len()
            && self.query_tabs.iter().all(|tab| names.contains(&tab.title))
    }

    pub(super) fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.query_tabs.get(index) else {
            return;
        };
        let id = PanelId::from(tab.panel.entity_id());
        let edit = !tab.is_welcome && tab.grid_context.is_none() && tab.structure_context.is_none();
        let editor = tab.state.clone();
        self.activate_dock_tab(index, window, cx);
        if self.active_tab_index != index {
            return;
        }
        if let Some(area) = self.dock_area.clone() {
            area.update(cx, |area, cx| area.select_panel(id, window, cx));
        }
        if edit {
            window.focus(editor.read(cx).presentation().focus_handle(), cx);
        }
        cx.notify();
    }

    /// Focus is temporary. Keep the saved docks intact but persist changes
    /// to tabs and splits made while working in the center.
    pub(super) fn persisted_layout(&self, mut current: DockAreaState) -> DockAreaState {
        if let Some(saved) = &self.focus_layout {
            current.left_dock = saved.left_dock.clone();
            current.right_dock = saved.right_dock.clone();
            current.bottom_dock = saved.bottom_dock.clone();
        }
        studio::host::layout::persistent(current)
    }
    pub(super) fn toggle_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dock) = self.dock_area.clone() else {
            return;
        };
        let before = self.focus_layout.take();
        if before.is_none() {
            self.focus_layout = Some(dock.read(cx).dump(cx));
        }
        dock.update(cx, |area, cx| {
            for (position, desired) in [
                (
                    DockPlacement::Left,
                    before.as_ref().and_then(|s| s.left_dock.as_ref()),
                ),
                (
                    DockPlacement::Right,
                    before.as_ref().and_then(|s| s.right_dock.as_ref()),
                ),
                (
                    DockPlacement::Bottom,
                    before.as_ref().and_then(|s| s.bottom_dock.as_ref()),
                ),
            ] {
                if area.is_dock_open(position) != desired.is_some_and(|p| p.open()) {
                    area.toggle_dock(position, window, cx);
                }
            }
        });
        if self
            .query_tabs
            .get(self.active_tab_index)
            .is_some_and(QueryTab::is_sql)
            && let Some(input) = &self.input
        {
            window.focus(input.read(cx).presentation().focus_handle(), cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_panel(
        &mut self,
        position: DockPlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dock) = &self.dock_area {
            dock.update(cx, |area, cx| area.toggle_dock(position, window, cx));
        }
        cx.notify();
    }

    pub(super) fn is_open(&self, position: DockPlacement, cx: &App) -> bool {
        self.dock_area
            .as_ref()
            .is_some_and(|dock| dock.read(cx).is_dock_open(position))
    }

    pub(super) fn open_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.switch_blocker() {
            *self.notice.lock() = reason.into();
            cx.notify();
            return;
        }
        if let Some(index) = self
            .query_tabs
            .iter()
            .position(|tab| crate::db::demo::is_starter_sql(&tab.state.read(cx).value()))
        {
            self.select_tab(index, window, cx);
        } else {
            self.new_query_tab(window, cx);
            let Some(input) = &self.input else {
                return;
            };
            input.update(cx, |state, cx| {
                state.set_value(crate::db::demo::starter_sql(), window, cx)
            });
            self.persist_query_drafts(cx);
            if let Some(id) = self
                .configs
                .iter()
                .find(|config| config.is_demo)
                .map(|config| config.id.clone())
            {
                self.bind_tab(self.active_tab_index, &id, cx);
                self.bring_to_front(&id);
            }
        }
        if self
            .session
            .active
            .as_ref()
            .is_some_and(|active| active.config.is_current_demo())
        {
            self.run_query(
                cx,
                crate::db::demo::starter_sql().to_owned(),
                QueryIntent::Editor,
                false,
            );
        } else if let Some(config) = self.configs.iter().find(|config| config.is_demo) {
            self.connect_config(config.clone(), cx);
        }
    }

    /// Shows the sample store in the language that was just chosen. A store that the user has
    /// written to stays open, because opening it again would discard the changes.
    pub(super) fn translate_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for config in self.configs.iter_mut().filter(|config| config.is_demo) {
            config.name = ConnectionConfig::demo().name;
        }
        for tab in &self.query_tabs {
            if crate::db::demo::is_starter_sql(&tab.state.read(cx).value()) {
                tab.state.update(cx, |state, cx| {
                    state.set_value(crate::db::demo::starter_sql(), window, cx)
                });
            }
        }
        self.persist_query_drafts(cx);
        let Some(driver) = self
            .open_sessions()
            .filter_map(|session| session.active.as_ref())
            .find(|active| active.config.is_demo)
            .map(|active| active.driver.clone())
        else {
            return;
        };
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let untouched = runtime
                .run(async move {
                    // A query or a transaction in progress may still write.
                    driver.ensure_can_reopen()?;
                    crate::db::demo::is_untouched(driver.as_ref()).await
                })
                .await
                .and_then(|result| result)
                .unwrap_or(false);
            let _ = this.update(cx, |workspace, cx| {
                let outdated = workspace
                    .open_sessions()
                    .filter_map(|session| session.active.as_ref())
                    .any(|active| active.config.is_demo && !active.config.is_current_demo());
                if !outdated {
                    return;
                }
                if untouched
                    && let Some(config) = workspace.configs.iter().find(|config| config.is_demo)
                {
                    let config = config.clone();
                    let shown = workspace.session.id() == Some(config.id.as_str());
                    workspace.connect_config(config, cx);
                    if !shown {
                        workspace.wanted_connection = None;
                    }
                } else {
                    *workspace.notice.lock() = tr("示例商店有修改，重新打开后才会切换语言").into();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn titlebar(&self, window: &mut Window, cx: &mut Context<Self>) -> TitleBar {
        let compact = window.viewport_size().width < px(1070.);
        let owner = cx.entity();
        let db_owner = owner.clone();
        let active = self.session.active.as_ref().map(|a| &a.config);
        let left = self.is_open(DockPlacement::Left, cx);
        let right = self.is_open(DockPlacement::Right, cx);
        let bottom = self.is_open(DockPlacement::Bottom, cx);
        let focus = self.focus_layout.is_some();
        let connection = row()
            .gap(px(4.))
            .child(
                chip("switch-connection")
                    .max_w(px(if compact { 150. } else { 215. }))
                    .h(px(32.))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .child(dot(active.map(connection_color).unwrap_or_else(soft_icon)))
                    .child(
                        div().truncate().child(
                            self.shown_connection()
                                .map(|c| c.name.clone())
                                .unwrap_or_else(|| tr("选择连接").into()),
                        ),
                    )
                    .child(glyph(I::ChevronsUpDown, 13.).text_color(muted()))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_palette(true, window, cx)),
                    ),
            )
            .when_some(active, |bar, config| {
                let label = database_name(config).to_owned();
                let dbs = self.session.databases.clone();
                let schemas = self.session.schemas.clone();
                let schema = self.session.active_schema.clone();
                let name = if config.kind.info().model == DataModel::KeyValue {
                    format!("DB {label}")
                } else if let Some(schema) = &schema
                    && !schema.is_empty()
                    && schema != &label
                {
                    format!("{label} / {schema}")
                } else {
                    label.clone()
                };
                bar.child(glyph(I::ChevronRight, 13.).text_color(soft_icon()))
                    .child(
                        Button::new("database-switch")
                            .ghost()
                            .small()
                            .h(px(30.))
                            .max_w(px(if compact { 165. } else { 210. }))
                            .icon(glyph(I::Database, 15.).text_color(muted()))
                            .label(name)
                            .dropdown_caret(true)
                            .dropdown_menu(move |menu, _, _| {
                                let mut menu = menu
                                    .min_w(px(190.))
                                    .max_h(px(400.))
                                    .scrollable(true)
                                    .label(tr("数据库"));
                                for db in &dbs {
                                    let target = db.clone();
                                    menu = menu.item(
                                        option_item(&db_owner, db.clone(), move |this, _, cx| {
                                            this.select_database(&target, cx)
                                        })
                                        .checked(db == &label),
                                    );
                                }
                                if !schemas.is_empty() {
                                    menu = menu.separator().label("Schema");
                                    for sch in &schemas {
                                        let target = sch.clone();
                                        menu = menu.item(
                                            option_item(
                                                &db_owner,
                                                sch.clone(),
                                                move |this, _, cx| this.select_schema(&target, cx),
                                            )
                                            .checked(schema.as_ref() == Some(sch)),
                                        );
                                    }
                                }
                                menu.separator().item(item(
                                    &db_owner,
                                    tr("刷新对象"),
                                    I::RefreshCw,
                                    |this, _, cx| this.refresh_objects(cx),
                                ))
                            }),
                    )
            });

        let actions = row()
            .gap(px(4.))
            .flex_shrink_0()
            .pr(px(12.))
            .child(
                chip("palette-toggle")
                    .h(px(28.))
                    .mr(px(6.))
                    .px(px(9.))
                    .border_1()
                    .border_color(line())
                    .bg(paper())
                    .text_color(muted())
                    .text_size(px(12.))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .child(glyph(I::Search, 14.))
                    .when(!compact, |b| {
                        b.child(tr("搜索命令")).child(div().w(px(34.)))
                    })
                    .child(
                        div()
                            .font_medium()
                            .text_size(px(11.))
                            .child(self.shortcut_hint("command_palette", cx)),
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_palette(false, window, cx)),
                    ),
            )
            .when_some(
                active.and_then(|c| studio::Page::first(&c.kind)),
                |bar, page| {
                    bar.child(
                        (if compact {
                            icon_btn("studio", I::LayoutGrid, tr("数据库工具"))
                        } else {
                            tool("studio", I::LayoutGrid, tr("工具"))
                        })
                        .on_click(cx.listener(move |s, _, w, cx| s.show_tool(page, None, w, cx))),
                    )
                },
            )
            .when(self.offers_agent(), |bar| {
                bar.child(
                    (if compact {
                        icon_btn("workspace-agent", I::Bot, tr("新建 Agent 对话"))
                    } else {
                        tool("workspace-agent", I::Bot, "Agent")
                    })
                    .tooltip(tf!(
                        "新建 Agent 对话  {}",
                        "New agent conversation  {}",
                        self.shortcut_hint("new_agent", cx)
                    ))
                    .on_click(cx.listener(|s, _, w, cx| s.open_agent(None, w, cx))),
                )
            })
            .child(
                tool("workspace-new-query", I::Plus, tr("新建查询"))
                    .tooltip(tf!(
                        "新建查询  {}",
                        "New query  {}",
                        self.shortcut_hint("new_query", cx)
                    ))
                    .on_click(cx.listener(|this, _, window, cx| this.new_query_tab(window, cx))),
            )
            .child(separator())
            .when(!focus, |bar| {
                bar.children(
                    [
                        (
                            "left-dock",
                            I::PanelLeft,
                            tr("数据库与历史"),
                            DockPlacement::Left,
                            left,
                        ),
                        (
                            "bottom-dock",
                            I::PanelBottom,
                            tr("查询日志"),
                            DockPlacement::Bottom,
                            bottom,
                        ),
                        (
                            "right-dock",
                            I::PanelRight,
                            tr("单元格检查器"),
                            DockPlacement::Right,
                            right,
                        ),
                    ]
                    .into_iter()
                    .map(|(id, icon, label, pos, open)| {
                        let owner = owner.clone();
                        let t = motion::progress_bool(
                            SharedString::from(format!("dock-toggle-{id}")),
                            open,
                            window,
                            cx,
                        );
                        icon_btn(id, icon, label)
                            .selected(open)
                            .toggled(open)
                            .text_color(motion::mix_rgba(subtext(), accent(), t))
                            .bg(motion::mix_rgba(rgba(0), selected(), t))
                            .on_click(move |_, w, app| {
                                owner.update(app, |this, cx| this.toggle_panel(pos, w, cx))
                            })
                    }),
                )
            })
            .child({
                let t = motion::progress_bool("dock-toggle-focus-window", focus, window, cx);
                (if focus {
                    tool("focus-window", I::Minimize2, tr("退出专注"))
                } else {
                    icon_btn("focus-window", I::Maximize2, tr("专注模式"))
                })
                .tooltip(tf!(
                    "切换专注模式  {}",
                    "Toggle focus mode  {}",
                    self.shortcut_hint("focus_mode", cx)
                ))
                .selected(focus)
                .toggled(focus)
                .text_color(motion::mix_rgba(subtext(), accent(), t))
                .bg(motion::mix_rgba(rgba(0), selected(), t))
                .on_click(cx.listener(|s, _, w, cx| s.toggle_focus(w, cx)))
            })
            .child(separator())
            .child(
                icon_btn("preferences", I::Settings2, tr("设置"))
                    .on_click(cx.listener(|this, _, window, cx| this.preferences(0, window, cx))),
            );
        TitleBar::new()
            .h(px(48.))
            .bg(panel())
            .border_color(line())
            .on_close_window(cx.listener(|s, _, w, cx| {
                if s.request_close(w, cx) {
                    w.remove_window();
                }
            }))
            .child(
                row()
                    .gap(px(8.))
                    .pl(px(8.))
                    .child(brand(24.))
                    .child(div().text_size(px(16.)).font_semibold().child("Tabula"))
                    .child(separator().mx(px(9.)))
                    .child(connection),
            )
            .child(actions)
    }

    fn status_bar(&self, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        let config = self.session.active.as_ref().map(|a| &a.config);
        let status = self.notice.lock().clone();
        let running = self
            .session
            .query_started_at
            .map(|start| start.elapsed().as_millis());
        let exporting = self.session.export_cancel.is_some();
        let metrics = self.output.lock().clone();
        let caption = match status.as_str() {
            s if s == tr("未连接") || s == tr("查询完成") => String::new(),
            s if s.starts_with(tr("已连接 · ")) => String::new(),
            s if s.starts_with(tr("正在连接 ")) => tr("正在连接…").to_owned(),
            other => other.to_owned(),
        };
        let connecting = caption == tr("正在连接…");
        let read_only = config.is_some_and(|c| c.read_only);
        let safe = config.is_some_and(|c| c.safe_mode);
        row()
            .h(px(28.))
            .px_3()
            .gap_2()
            .flex_shrink_0()
            .bg(panel())
            .border_t_1()
            .border_color(line())
            .text_color(muted())
            .text_size(px(12.))
            .whitespace_nowrap()
            .child(dot(if config.is_some() {
                good()
            } else {
                soft_icon()
            }))
            .when(config.is_none(), |bar| bar.child(tr("未连接")))
            .when_some(config, |bar, c| {
                let is_prod = production(&c.environment);
                let env = if c.is_demo {
                    tr("内存示例").into()
                } else {
                    environment_label(&c.environment)
                };
                let engine = c.kind.info().name;
                let version = self
                    .session
                    .connection_server_version
                    .as_deref()
                    .unwrap_or_default();
                let label = format!("{engine} {}", version_number(version, engine));
                let full = SharedString::from(version.to_owned());
                bar.child(
                    div()
                        .id("server-version")
                        .max_w(px(175.))
                        // A long notice beside it gives way instead.
                        .flex_shrink_0()
                        .truncate()
                        .when(!full.is_empty(), |label| {
                            label.tooltip(move |w, cx| Tooltip::new(full.clone()).build(w, cx))
                        })
                        .child(label),
                )
                .child(
                    div()
                        .rounded(px(4.))
                        .px(px(6.))
                        .text_size(px(11.))
                        .font_medium()
                        .bg(if is_prod { rgb(0xb42e2b) } else { hover() })
                        .text_color(if is_prod { rgb(0xffffff) } else { subtext() })
                        .child(env),
                )
                .when(!c.is_demo, |bar| {
                    bar.child(duration_label(
                        self.session.connection_latency_ms.unwrap_or(0),
                    ))
                })
            })
            .when(self.editor_transaction().is_open(), |bar| {
                bar.child(self.transaction_menu("transaction-status", &self.session, cx))
            })
            .when(caption.is_empty(), |bar| bar.child(div().flex_1()))
            .when(!caption.is_empty(), |bar| {
                let failed = reads_as_failure(&caption);
                let id = notice_key(&caption);
                bar.child(separator())
                    .child(motion::notice_glow(
                        id,
                        if failed { faint_danger() } else { selected() },
                        row()
                            .id("status-detail")
                            .map(pressable)
                            .min_w_0()
                            .px(px(6.))
                            .h(px(22.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|s| s.bg(hover()))
                            .text_color(if failed { danger() } else { subtext() })
                            .child(div().truncate().min_w_0().child(one_line(&caption)))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.status_detail = Some(caption.clone());
                                cx.notify();
                            })),
                    ))
                    .child(div().flex_1())
            })
            .when_some(
                self.last_export
                    .clone()
                    .filter(|_| status.starts_with(tr("已导出"))),
                |bar, path| {
                    bar.child(
                        chip("reveal-export")
                            .h(px(22.))
                            .text_color(accent())
                            .child(glyph(I::FolderOpen, 14.))
                            .child(tr("显示文件"))
                            .on_click(move |_, _, cx| cx.reveal_path(&path)),
                    )
                },
            )
            .when(connecting, |bar| bar.child(motion::spinner(13., accent())))
            .when_some(running, |bar, ms| {
                bar.child(
                    row()
                        .gap_1()
                        .child(motion::spinner(13., accent()))
                        .child(tf!("正在执行  {}", "Running  {}", duration_label(ms))),
                )
            })
            .when(exporting, |bar| {
                bar.child(
                    row()
                        .gap_1()
                        .child(motion::spinner(13., accent()))
                        .child(tf!(
                            "已处理 {} 行",
                            "Rows processed: {}",
                            count_text(self.session.export_progress.load(Ordering::Relaxed))
                        )),
                )
            })
            .when(exporting || self.restore_cancel.is_some(), |bar| {
                bar.child(
                    chip("cancel-job")
                        .text_color(danger())
                        .h(px(21.))
                        .child(tr("取消"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.cancel_query();
                            cx.notify();
                        })),
                )
            })
            .when(
                !metrics.is_empty() && running.is_none() && self.grid_query,
                |bar| bar.child(div().max_w(px(225.)).truncate().child(metrics)),
            )
            .when(self.job_hub.active() > 0, |bar| self.active_jobs(bar, cx))
            .when(config.is_some(), |bar| {
                bar.child(
                    chip("toggle-safe")
                        .h(px(22.))
                        .text_size(px(12.))
                        .text_color(if safe { muted() } else { warning() })
                        .child(glyph(if safe { I::ShieldCheck } else { I::ShieldOff }, 14.))
                        .child(if safe {
                            tr("安全模式")
                        } else {
                            tr("安全模式已关")
                        })
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.set_active_safe_mode(!safe, cx)),
                        ),
                )
                .child(separator())
                .child(
                    chip("toggle-readonly")
                        .h(px(22.))
                        .text_size(px(12.))
                        .text_color(if read_only { accent() } else { muted() })
                        .child(glyph(
                            if read_only {
                                I::LockKeyhole
                            } else {
                                I::LockKeyholeOpen
                            },
                            13.,
                        ))
                        .child(if read_only {
                            tr("只读")
                        } else {
                            tr("可读写")
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_active_read_only(!read_only, cx)
                        })),
                )
            })
    }

    pub(super) fn desktop(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let is_prod = self
            .session
            .active
            .as_ref()
            .is_some_and(|a| production(&a.config.environment));
        let prod_h = motion::spring_height(
            "prod-banner",
            if is_prod { px(3.) } else { px(0.) },
            window,
            cx,
        );
        let overlay = self.overlay(window, cx);
        column()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(paper())
            .text_color(ink())
            .text_size(px(13.))
            .child(self.titlebar(window, cx))
            .when(prod_h > px(0.05), |root| {
                root.child(
                    div()
                        .flex_shrink_0()
                        .w_full()
                        .h(prod_h)
                        .opacity((f32::from(prod_h) / 3.0).clamp(0.0, 1.0))
                        .bg(danger()),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .children(self.dock_area.clone()),
            )
            .child(self.status_bar(window, cx))
            .children(overlay)
    }

    pub(super) fn render_welcome(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        if let Some(active) = &self.session.active {
            let config = &active.config;
            let creates = !config.read_only && config.kind.engine().design().is_some();
            let imports = creates && active.driver.supports_transactions();
            let count = self.session.objects.lock().len();
            let detail = if self.session.object_catalog_loading {
                tr("正在读取对象…").into()
            } else if count == 0 {
                if imports {
                    tr("数据库中还没有表。可以新建表，或从 Excel、CSV、JSON 等文件导入。").into()
                } else if creates {
                    tr("数据库中还没有表，可以新建一张。").into()
                } else {
                    tr("当前数据库中没有可浏览的对象。").into()
                }
            } else {
                tf!(
                    "共 {count} 个数据对象，在侧栏选择对象即可浏览数据。",
                    "Data objects: {count}. Select one in the sidebar to browse its data."
                )
            };
            let mut content = column()
                .max_w(px(560.))
                .w_full()
                .px_6()
                .gap_3()
                .child(
                    row()
                        .gap_2()
                        .text_color(good())
                        .child(dot(good()))
                        .child(tf!(
                            "已连接 · {}",
                            "Connected · {}",
                            config.kind.info().name
                        )),
                )
                .child(
                    row().gap_3().child(brand(34.)).child(
                        div()
                            .truncate()
                            .text_size(px(24.))
                            .font_semibold()
                            .child(config.name.clone()),
                    ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(muted())
                        .when(self.session.object_catalog_loading, |d| {
                            d.child(
                                row()
                                    .gap_2()
                                    .child(motion::spinner(14., accent()))
                                    .child(detail.clone()),
                            )
                        })
                        .when(!self.session.object_catalog_loading, |d| d.child(detail)),
                )
                .child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .mt_2()
                        .child(
                            action_btn("start-query", I::SquareTerminal, tr("新建查询"))
                                .on_click(cx.listener(|s, _, w, cx| s.new_query_tab(w, cx))),
                        )
                        .child(
                            tool("open-script", I::FolderOpen, tr("打开脚本"))
                                .on_click(cx.listener(|s, _, w, cx| s.open_script(w, cx))),
                        )
                        .when(creates, |r| {
                            r.child(tool("start-table", I::Table2, tr("新建表")).on_click(
                                cx.listener(|s, _, w, cx| s.open_ddl_designer(true, w, cx)),
                            ))
                        })
                        .when(imports, |r| {
                            r.child(tool("start-import", I::FileUp, tr("导入建表")).on_click(
                                cx.listener(|s, _, _, cx| {
                                    s.pick_data_file(grid::DataFileAction::Create, cx)
                                }),
                            ))
                        }),
                );
            if count > 0 {
                content = content
                    .child(rule().mt_2())
                    .child(div().text_xs().text_color(muted()).child(tr("快速打开")));
                let model = self.data_model();
                let views = self.session.object_views.lock();
                for (i, name) in self.session.objects.lock().iter().take(4).enumerate() {
                    let table = name.clone();
                    let is_view = views.contains(name);
                    content = content.child(
                        chip(("quick-object", i))
                            .h(px(30.))
                            .w_full()
                            .child(glyph(object_icon(model, is_view), 15.))
                            .child(div().truncate().flex_1().child(name.clone()))
                            // The icons of a table and a view look alike at this size.
                            .when(is_view, |r| {
                                r.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(muted())
                                        .child(tr("视图")),
                                )
                            })
                            .child(glyph(I::ArrowRight, 14.))
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.open_sidebar_table(&table, w, cx)),
                            ),
                    );
                }
            }
            return column()
                .size_full()
                .items_center()
                .justify_center()
                .bg(paper())
                .child(motion::enter_surface(
                    ("welcome-state", 1usize),
                    content,
                    window,
                    cx,
                ));
        }
        let mut recent = Vec::new();
        for entry in &self.history_entries {
            if let Some(index) = self
                .configs
                .iter()
                .position(|c| !c.is_demo && c.name == entry.connection)
                && !recent.contains(&index)
            {
                recent.push(index);
            }
        }
        for (i, config) in self.configs.iter().enumerate() {
            if !config.is_demo && !recent.contains(&i) {
                recent.push(i);
            }
        }
        let content = column()
            .w_full()
            .max_w(px(470.))
            .gap(px(12.))
            .px_5()
            .child(
                row()
                    .gap_3()
                    .child(brand(36.))
                    .child(div().text_size(px(25.)).font_semibold().child("Tabula")),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(muted())
                    .child(tr("打开数据库，或从一个新的 SQL 查询开始。")),
            )
            .child(
                row()
                    .gap_2()
                    .mt_2()
                    .child(
                        action_btn("welcome-connect", I::DatabasePlus, tr("新建连接"))
                            .on_click(cx.listener(|s, _, w, cx| s.new_connection(w, cx))),
                    )
                    .child(
                        tool("welcome-new-query", I::SquareTerminal, tr("新建查询"))
                            .on_click(cx.listener(|s, _, w, cx| s.new_query_tab(w, cx))),
                    )
                    .child(
                        tool("welcome-open-query", I::FolderOpen, tr("打开脚本"))
                            .on_click(cx.listener(|s, _, w, cx| s.open_script(w, cx))),
                    ),
            )
            .child(rule().mt_2())
            .when(!recent.is_empty(), |c| {
                c.child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(muted())
                        .child(tr("最近的连接")),
                )
            })
            .children(recent.into_iter().take(4).map(|i| {
                let config = &self.configs[i];
                chip(("welcome", i))
                    .w_full()
                    .h(px(32.))
                    .child(engine_icon(&config.kind))
                    .child(div().truncate().flex_1().child(config.name.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted())
                            .child(config.kind.info().name),
                    )
                    .child(glyph(I::ArrowRight, 14.))
                    .on_click(cx.listener(move |s, _, _, cx| s.connect(i, cx)))
            }))
            .child(
                chip("welcome-demo")
                    .h(px(36.))
                    .text_color(accent())
                    .child(glyph(I::Database, 16.))
                    .child(tr("打开示例商店"))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted())
                            .child(tr("SQLite · 仅保存在内存中")),
                    )
                    .child(glyph(I::ArrowRight, 14.))
                    .on_click(cx.listener(|s, _, w, cx| s.open_demo(w, cx))),
            );
        column()
            .size_full()
            .items_center()
            .justify_center()
            .bg(paper())
            .child(motion::enter_surface(
                ("welcome-state", 0usize),
                content,
                window,
                cx,
            ))
    }
}

impl Workspace {
    pub(super) fn reconnect_object(
        &self,
        source: &TabSource,
        table: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let config = self.configs.iter().find(|c| c.id == source.connection_id);
        let target = config.and_then(|config| source.reconnect_config(config));
        let failure = self.connection_errors.get(&source.connection_id);
        let connecting = self.is_opening(&source.connection_id);
        let name = config.map_or(tr("原连接已移除"), |c| c.name.as_str());
        let catalog = source.breadcrumb();
        let label = [name, &catalog, table]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("   /   ");
        let prompt = if connecting {
            tr("正在连接数据库…").into()
        } else if let Some(error) = failure {
            tf!("连接失败 · {error}", "Connection failed · {error}")
        } else if config.is_none() {
            tr("关闭此标签或选择其他连接").into()
        } else if target.is_none() {
            tr("连接地址已更改，请从侧栏重新打开对象").into()
        } else {
            tr("连接后重新加载该对象").into()
        };
        column()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .px_4()
            .child(glyph(I::Unplug, 26.).text_color(muted()))
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .text_size(px(16.))
                    .font_semibold()
                    .child(label),
            )
            .child(
                div()
                    .max_w(px(440.))
                    .text_sm()
                    .text_color(if failure.is_some() && !connecting {
                        danger()
                    } else {
                        muted()
                    })
                    .child(prompt),
            )
            .when(target.is_none(), |r| {
                r.child(
                    tool("choose-other", I::Database, tr("选择连接"))
                        .on_click(cx.listener(|s, _, w, cx| s.open_palette(true, w, cx))),
                )
            })
            .when_some(target, |r, config| {
                let edited = self
                    .configs
                    .iter()
                    .find(|saved| saved.id == config.id && !saved.is_demo)
                    .filter(|_| failure.is_some())
                    .cloned();
                r.when_some(edited, |r, saved| {
                    r.child(
                        tool("edit-failed-connection", I::Pencil, tr("编辑连接"))
                            .disabled(connecting)
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.edit_connection(&saved, w, cx)),
                            ),
                    )
                })
                .child(
                    action_btn("resume-object", I::Plug, tr("重新连接"))
                        .loading(connecting)
                        .disabled(connecting)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if s.session
                                .active
                                .as_ref()
                                .is_some_and(|a| a.config.id == config.id)
                            {
                                s.switch_catalog(
                                    config.database.clone(),
                                    config.schema.clone(),
                                    cx,
                                );
                            } else {
                                s.connect_config(config.clone(), cx);
                            }
                        })),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::version_number;

    #[test]
    fn test_should_show_only_the_number_of_a_server_version() {
        for (engine, version, number) in [
            ("MariaDB", "11.4.14-MariaDB-ubu2404", "11.4.14"),
            ("PostgreSQL", "PostgreSQL 17.12 on aarch64-linux", "17.12"),
            ("PostgreSQL", "17.12 (Debian 17.12-1)", "17.12"),
            ("SQLite", "3.54.1", "3.54.1"),
            ("MySQL", "", ""),
        ] {
            assert_eq!(version_number(version, engine), number);
        }
    }
}

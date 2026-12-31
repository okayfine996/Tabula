use gpui_kit::component::{TitleBar, tooltip::Tooltip};

use super::*;
use crate::{
    engine::DataModel,
    i18n::{tf, tr},
};

fn brand(size: f32) -> Svg {
    svg()
        .path("tabula-mark.svg")
        .flex_shrink_0()
        .size(px(size))
        .text_color(accent())
}

impl SqlEditorDockPanel {
    fn connection_id(&self) -> Option<&str> {
        self.grid_context
            .as_ref()
            .map(|grid| &grid.source)
            .or_else(|| self.structure_context.as_ref().map(|tab| &tab.source))
            .map(|source| source.connection_id.as_str())
            .or(self.connection.as_deref())
    }

    /// The connection that the tab runs on, and whether it is open. The name shows only when the
    /// tabs or the active connection leave a choice; repeated on every tab it only takes room.
    fn connection_label(workspace: &Workspace, config: &ConnectionConfig, show_name: bool) -> Div {
        let id = &config.id;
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
            .when(ambiguous && show_name, |label| {
                label.child(
                    div()
                        .max_w(rems(5.625))
                        .truncate()
                        .child(config.name.clone()),
                )
            })
    }

    pub(super) fn note_group_size(&mut self, group: &Entity<TabGroup>, cx: &mut Context<Self>) {
        let group = group.read(cx);
        let alone = group.panels().len() == 1;
        let peer = group
            .panels()
            .get(group.active_ix())
            .and_then(|panel| panel.view().downcast::<Self>().ok())
            .filter(|panel| panel.entity_id() != cx.entity_id())
            .map(|panel| panel.downgrade());
        if self.alone_in_group != alone || self.visible_peer != peer {
            self.alone_in_group = alone;
            self.visible_peer = peer;
            cx.notify();
        }
    }

    pub(super) fn document_label(&self) -> (I, String) {
        if let Some(grid) = &self.grid_context {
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
        }
    }

    /// Compact captions and pane controls together so a query, a table and
    /// a second query fit beside both docks at the minimum window width.
    pub(super) fn compact_title(&self, window: &Window, cx: &App) -> bool {
        let threshold = if self.alone_in_group { 14. } else { 26. };
        self.visible_peer
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|peer| peer.read(cx).panel_size)
            .or(self.panel_size)
            .is_some_and(|size| size.width < rems(threshold).to_pixels(window.rem_size()))
    }

    pub(super) fn tab_caption(&self, window: &Window, cx: &App) -> impl IntoElement + use<> {
        let (icon, title) = self.document_label();
        let compact = self.compact_title(window, cx);
        let show_name = !self.alone_in_group
            || self
                .panel_size
                .is_none_or(|size| size.width >= rems(20.).to_pixels(window.rem_size()));
        let workspace = self.workspace.upgrade();
        let state = workspace.as_ref().map(|owner| owner.read(cx));
        let current = state.is_some_and(|s| s.input.as_ref() == Some(&self.editor));
        let connection = state.and_then(|s| {
            let id = self.connection_id()?;
            s.configs.iter().find(|c| c.id == id)
        });
        let preview = state.is_some_and(|s| {
            s.tab_index(self.editor.entity_id())
                .and_then(|i| s.query_tabs.get(i))
                .is_some_and(|tab| tab.presentation.preview)
        });
        let tip = SharedString::from(match connection {
            Some(config) => format!("{title} · {}", config.name),
            None => title.clone(),
        });
        let tip = if preview {
            SharedString::from(tf!(
                "{tip} · 预览，双击保留",
                "{tip} · Preview, double-click to keep"
            ))
        } else {
            tip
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
                } else if compact {
                    tab
                } else {
                    tab.pl_3()
                }
            })
            .gap_1p5()
            .when(compact, |tab| tab.gap_1())
            .when(!compact, |tab| tab.pr_1())
            .h(rems(1.75))
            .max_w(if compact { rems(4.75) } else { rems(18.75) })
            .text_size(rems(0.8125))
            .when(current, |tab| tab.font_medium().text_color(ink()))
            .when(!current, |tab| tab.text_color(muted()))
            .when(!compact || self.structure_context.is_some(), |tab| {
                tab.child(
                    glyph(icon, 15.).text_color(if self.structure_context.is_some() {
                        info()
                    } else {
                        accent()
                    }),
                )
            })
            .child(
                div()
                    .id(("tab-title", id))
                    .role(Role::Label)
                    .test_support()
                    .aria_label(title.clone())
                    .when(preview, |t| t.italic())
                    .min_w_0()
                    .truncate()
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .child(title),
            )
            .when_some(
                state.zip(connection).filter(|_| !compact),
                |tab, (state, config)| tab.child(Self::connection_label(state, config, show_name)),
            )
            .when(self.title != "Welcome", |tab| {
                tab.child(
                    icon_btn(("close-editor", id), I::X, tr("关闭标签"))
                        .xsmall()
                        .size(rems(1.25))
                        .icon(glyph(I::X, 12.))
                        .text_color(soft_icon())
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
            .when(preview, |tab| {
                let target = self.workspace.clone();
                tab.on_click(move |event, _, app| {
                    if event.click_count() >= 2 {
                        let _ = target.update(app, |s, cx| s.keep_tab(id, cx));
                    }
                })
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
    let preview = state
        .tab_index(id)
        .and_then(|i| state.query_tabs.get(i))
        .is_some_and(|tab| tab.presentation.preview);
    menu.when(preview, |m| {
        m.item(item(
            owner,
            tf!("保留标签", "Keep tab"),
            I::Pin,
            move |s, _, cx| {
                s.keep_tab(id, cx);
            },
        ))
        .separator()
    })
    .item(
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

impl Workspace {
    fn keep_tab(&mut self, id: EntityId, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_index(id).and_then(|i| self.query_tabs.get_mut(i)) {
            tab.presentation.preview = false;
            cx.notify();
        }
    }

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
            if area.is_zoomed() {
                area.set_zoomed_out(window, cx);
            }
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
        let restoring = self.focus_layout.is_some();
        if restoring {
            self.toggle_focus(window, cx);
        }
        if let Some(dock) = &self.dock_area {
            dock.update(cx, |area, cx| {
                let zoomed = area.is_zoomed();
                if zoomed {
                    area.set_zoomed_out(window, cx);
                }
                if !(restoring || zoomed) || !area.is_dock_open(position) {
                    area.toggle_dock(position, window, cx);
                }
            });
        }
        cx.notify();
    }

    pub(super) fn is_open(&self, position: DockPlacement, cx: &App) -> bool {
        self.dock_area.as_ref().is_some_and(|dock| {
            let dock = dock.read(cx);
            !dock.is_zoomed() && dock.is_dock_open(position)
        })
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

    fn title_connection(&self, compact: bool, cx: &Context<Self>) -> Div {
        let db_owner = cx.entity();
        let active = self.session.active.as_ref().map(|a| &a.config);
        let name = self
            .shown_connection()
            .map_or_else(|| tr("选择连接").into(), |c| c.name.clone());
        row()
            .gap_0()
            .child(
                Button::new("switch-connection")
                    .ghost()
                    .small()
                    .max_w(rems(if compact { 9.375 } else { 13.4375 }))
                    .h(rems(1.75))
                    .accessibility_label(name.clone())
                    .tooltip(name.clone())
                    .child(dot(active.map(connection_color).unwrap_or_else(soft_icon)))
                    .child(div().ml_1().min_w_0().truncate().child(name))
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
                            .h(rems(1.75))
                            .max_w(rems(if compact { 10.3125 } else { 13.125 }))
                            .icon(glyph(I::Database, 15.).text_color(muted()))
                            .tooltip(name.clone())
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
            })
    }

    fn titlebar(&self, window: &mut Window, cx: &mut Context<Self>) -> TitleBar {
        let compact = window.viewport_size().width < rems(62.).to_pixels(window.rem_size());
        let focus = self.focus_layout.is_some();
        let scope = self.tool_scope();
        let actions = row()
            .gap_1()
            .flex_shrink_0()
            .pr_2()
            .child(
                Button::new("palette-toggle")
                    .ghost()
                    .small()
                    .h(rems(1.75))
                    .accessibility_label(tr("搜索命令"))
                    .tooltip(format!(
                        "{}  {}",
                        tr("命令面板"),
                        self.shortcut_hint("command_palette", cx)
                    ))
                    .icon(glyph(I::Search, 15.))
                    .when(!compact, |button| button.label(tr("搜索命令")))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted())
                            .child(self.shortcut_hint("command_palette", cx)),
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.open_palette(false, w, cx))),
            )
            .child(separator())
            .map(|bar| {
                let owner = cx.weak_entity();
                let button = if compact {
                    icon_btn("studio", I::LayoutGrid, tr("数据库工具"))
                } else {
                    tool("studio", I::LayoutGrid, tr("工具"))
                };
                bar.child(
                    button
                        .dropdown_caret(!compact)
                        .dropdown_menu(move |menu, w, cx| {
                            let owner = owner.clone();
                            studio::host::tool_menu(
                                menu,
                                w,
                                cx,
                                &scope,
                                None,
                                move |page, w, cx| {
                                    let _ = owner.update(cx, |s, cx| s.launch_tool(page, w, cx));
                                },
                            )
                        }),
                )
            })
            .child(self.layout_menu(cx))
            .when(focus, |bar| {
                bar.child(
                    switched(tool("focus-window", I::Minimize2, tr("退出专注")), true)
                        .tooltip(tf!(
                            "切换专注模式  {}",
                            "Toggle focus mode  {}",
                            self.shortcut_hint("focus_mode", cx)
                        ))
                        .on_click(cx.listener(|s, _, w, cx| s.toggle_focus(w, cx))),
                )
            })
            .child(
                icon_btn("preferences", I::Settings2, tr("设置")).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.preferences(preferences::Page::Appearance, window, cx)
                    },
                )),
            );
        TitleBar::new()
            .h(WINDOW_TITLE_HEIGHT)
            .bg(panel())
            .border_color(line())
            .on_close_window(cx.listener(|s, _, w, cx| {
                if s.request_close(w, cx) {
                    w.remove_window();
                }
            }))
            .child(
                row()
                    .pl_2()
                    .gap_1()
                    .child(brand(19.))
                    .child(self.navigation_buttons(cx))
                    .child(separator())
                    .child(self.title_connection(compact, cx)),
            )
            .child(actions)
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
        let connected = self.session.active.is_some();
        let content = self.welcome_content(cx).flex_shrink_0().py_4();
        column().size_full().bg(paper()).child(
            column()
                .id("welcome-actions")
                .size_full()
                .items_center()
                .overflow_y_scroll()
                .child(div().flex_1())
                .child(motion::enter_surface(
                    ("welcome-state", usize::from(connected)),
                    content,
                    window,
                    cx,
                ))
                .child(div().flex_1()),
        )
    }

    fn start_actions(&self, connected: bool, cx: &Context<Self>) -> Div {
        let action = |id: &'static str, icon, label: &'static str, shortcut| {
            Button::new(id)
                .ghost()
                .small()
                .w_full()
                .h(rems(2.))
                .px_2()
                .accessibility_label(label)
                .child(
                    row()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(glyph(icon, 15.).text_color(muted()))
                        .child(div().flex_1().truncate().child(label))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted())
                                .child(self.shortcut_hint(shortcut, cx)),
                        ),
                )
        };
        column()
            .mt_1()
            .w_full()
            .when(!connected, |menu| {
                menu.child(
                    action(
                        "welcome-connect",
                        I::DatabasePlus,
                        tr("新建连接"),
                        "new_connection",
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.new_connection(w, cx))),
                )
            })
            .child(
                action(
                    "welcome-new-query",
                    I::SquareTerminal,
                    tr("新建查询"),
                    "new_query",
                )
                .on_click(cx.listener(|s, _, w, cx| s.new_query_tab(w, cx))),
            )
            .child(
                action(
                    "welcome-open-query",
                    I::FolderOpen,
                    tr("打开脚本"),
                    "open_script",
                )
                .on_click(cx.listener(|s, _, w, cx| s.open_script(w, cx))),
            )
            .when(connected, |menu| {
                menu.child(
                    action(
                        "welcome-objects",
                        I::Database,
                        tr("搜索数据库对象"),
                        "search_objects",
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.search_objects(w, cx))),
                )
            })
            .child(
                action(
                    "welcome-commands",
                    I::Search,
                    tr("命令面板"),
                    "command_palette",
                )
                .on_click(cx.listener(|s, _, w, cx| s.open_palette(false, w, cx))),
            )
    }

    fn welcome_content(&self, cx: &Context<Self>) -> Div {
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
                .max_w(rems(29.))
                .w_full()
                .px_5()
                .gap_2()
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
                    row().gap_2().child(engine_icon(&config.kind)).child(
                        div()
                            .truncate()
                            .text_size(rems(1.25))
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
                .child(self.start_actions(true, cx))
                .when(creates, |parent| {
                    parent.child(
                        row()
                            .flex_wrap()
                            .gap_2()
                            .child(tool("start-table", I::Table2, tr("新建表")).on_click(
                                cx.listener(|s, _, w, cx| s.open_ddl_designer(true, w, cx)),
                            ))
                            .when(imports, |r| {
                                r.child(tool("start-import", I::FileUp, tr("导入建表")).on_click(
                                    cx.listener(|s, _, _, cx| {
                                        s.pick_data_file(grid::DataFileAction::Create, cx)
                                    }),
                                ))
                            }),
                    )
                });
            if count > 0 {
                content = content
                    .child(rule().mt_2())
                    .child(div().text_xs().text_color(muted()).child(tr("快速打开")));
                let model = self.data_model();
                let views = self.session.object_views.lock();
                for name in self.session.objects.lock().iter().take(4) {
                    let table = name.clone();
                    let is_view = views.contains(name);
                    content = content.child(
                        chip(format!("quick-object-{name}"))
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
            return content;
        }
        self.welcome_connections(cx)
    }

    fn welcome_connections(&self, cx: &Context<Self>) -> Div {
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
        column()
            .w_full()
            .max_w(rems(29.))
            .gap_2()
            .px_5()
            .child(
                row()
                    .gap_3()
                    .child(brand(25.))
                    .child(div().text_size(rems(1.375)).font_semibold().child("Tabula")),
            )
            .child(self.start_actions(false, cx))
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
                chip(format!("welcome-{}", config.id))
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
            )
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

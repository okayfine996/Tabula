use gpui_kit::base::Placement;
use tracing::info;

use super::*;
use crate::{
    db::demo::{is_starter_sql, starter_sql},
    i18n::tf,
    shortcuts::WORKSPACE_CONTEXT,
};

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.follow_system_theme {
            self.light_theme = matches!(
                window.appearance(),
                WindowAppearance::Light | WindowAppearance::VibrantLight
            );
            if self.light_theme != LIGHT_THEME.load(Ordering::Relaxed) {
                apply_theme(self.light_theme, cx);
            }
        }
        if self.input.is_none() {
            let saved_objects = self
                .dock_layout_state
                .as_ref()
                .map(saved_object_tabs)
                .unwrap_or_default();
            let mut drafts = std::mem::take(&mut self.restored_drafts);
            for draft in &mut drafts {
                if is_starter_sql(draft) {
                    *draft = starter_sql().to_owned();
                }
            }
            let perf = self.perf_scroll_config.is_some();
            if perf && drafts.is_empty() {
                drafts.push(String::new());
            }
            if !perf {
                self.install_close_handler(window, cx);
            }
            let demo = !perf
                && should_start_demo(
                    &self.configs,
                    &drafts,
                    &saved_objects,
                    self.dock_layout_state.is_some(),
                );
            if demo && drafts.is_empty() && saved_objects.is_empty() {
                drafts.push(starter_sql().to_owned());
            }
            let welcome = drafts.is_empty() && saved_objects.is_empty();
            if welcome {
                drafts.push(String::new());
            }
            let connections = self
                .dock_layout_state
                .as_ref()
                .map(saved_tab_connections)
                .unwrap_or_default();
            let numbers = restored_query_numbers(self.dock_layout_state.as_ref(), drafts.len());
            self.query_tabs.clear();
            for (index, draft) in drafts.into_iter().enumerate() {
                let sample = is_starter_sql(&draft);
                let state = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .searchable(true)
                        .default_value(draft)
                });
                let is_welcome = welcome && index == 0;
                if !is_welcome {
                    let editor = state.clone();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(250))
                            .await;
                        let _ = this.update(cx, |_, cx| {
                            editor.update(cx, |editor, cx| editor.set_highlighter("sql", cx));
                        });
                    })
                    .detach();
                }
                let title = if is_welcome {
                    "Welcome".to_owned()
                } else {
                    format!("Query {}", numbers[index])
                };
                let connection = self
                    .configs
                    .iter()
                    .find(|config| {
                        if sample {
                            config.is_demo
                        } else {
                            !is_welcome && connections.get(&title) == Some(&config.id)
                        }
                    })
                    .map(|config| config.id.clone());
                let panel = self.create_query_panel(title.clone(), state.clone(), None, None, cx);
                panel.update(cx, |panel, _| panel.connection.clone_from(&connection));
                let results = Arc::new(Mutex::new(Vec::new()));
                let output = Arc::new(Mutex::new(String::new()));
                let execution_plan = Arc::new(Mutex::new(None));
                self.query_tabs.push(QueryTab {
                    presentation: TabPresentation::new(cx),
                    edit_history: Default::default(),
                    title,
                    is_welcome,
                    connection,
                    grid_context: None,
                    structure_context: None,
                    state,
                    panel,
                    results,
                    output,
                    execution_plan,
                    selected_result: 0,
                    ai: Default::default(),
                });
            }
            for (title, mut grid_context, mut structure_context) in saved_objects {
                if let Some(grid) = &mut grid_context {
                    grid.source.bind_legacy(&self.configs);
                }
                if let Some(tab) = &mut structure_context {
                    tab.source.bind_legacy(&self.configs);
                }
                if self.query_tabs.iter().any(|tab| tab.title == title) {
                    continue;
                }
                let state = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language("sql")
                        .searchable(true)
                        .default_value("")
                });
                let panel = self.create_query_panel(
                    title.clone(),
                    state.clone(),
                    grid_context.clone(),
                    structure_context.clone(),
                    cx,
                );
                self.query_tabs.push(QueryTab {
                    presentation: TabPresentation::new(cx),
                    edit_history: Default::default(),
                    title,
                    is_welcome: false,
                    connection: None,
                    grid_context,
                    structure_context,
                    state,
                    panel,
                    results: Arc::new(Mutex::new(Vec::new())),
                    output: Arc::new(Mutex::new(String::new())),
                    execution_plan: Arc::new(Mutex::new(None)),
                    selected_result: 0,
                    ai: Default::default(),
                });
            }
            self.next_tab_number = if welcome {
                0
            } else {
                numbers.last().copied().unwrap_or(0)
            };
            self.restore_views(cx);
            if demo {
                self.connect(0, cx);
            } else if self.memory.output() == Output::Problems {
                self.analyze_missing_editors(cx);
            } else {
                self.analyze_editor(cx);
            }
            // Keep the flag set for the lifetime of the window. Neither a test
            // tab close nor a dock event should overwrite a normal session.
            if let Some(config) = self.perf_scroll_config.as_ref() {
                let row_count = config.rows;
                let column_count = config.columns;
                let interval = config.interval;
                let duration = config.duration;
                *self.results.lock() = vec![crate::perf_harness::synthetic_result(
                    row_count,
                    column_count,
                )];
                self.selected_result = 0;
                *self.output.lock() =
                    format!("Synthetic performance fixture · {row_count} × {column_count}");
                *self.notice.lock() = format!(
                    "Auto-scrolling {row_count} × {column_count} rows for {} s",
                    duration.as_secs()
                );
                info!("TABULA_PERF_SCROLL_FIXTURE rows={row_count} columns={column_count}");
                let scroll_started = std::time::Instant::now();
                // A scroll request needs another frame in this panel. Keep the
                // workload on its original grid, even if the user changes tabs.
                let panel = self.query_tabs[0].panel.downgrade();
                let scroll = self.grid_vertical_scroll.clone();
                cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    let started_at = std::time::Instant::now();
                    let mut iterations = 0usize;
                    while started_at.elapsed() < duration {
                        cx.background_executor().timer(interval).await;
                        if panel
                            .update(cx, |_, cx| {
                                let next_row = (iterations + 1) % row_count;
                                scroll.scroll_to_item_strict(next_row, ScrollStrategy::Top);
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                        iterations += 1;
                    }
                    info!(
                        "TABULA_PERF_SCROLL_COMPLETE iterations={iterations} elapsed_ms={:.1}",
                        scroll_started.elapsed().as_secs_f64() * 1000.0
                    );
                })
                .detach();
            }
        }
        if self.agent_plugins.has_scripts() {
            self.refresh_plugin_rows(cx);
        }
        if self.dock_area.is_none() && !self.query_tabs.is_empty() {
            let workspace = cx.entity().downgrade();
            let sidebar_panel = cx.new(|cx| SidebarDockPanel {
                workspace: workspace.clone(),
                focus_handle: cx.focus_handle(),
                object_scroll: UniformListScrollHandle::new(),
                connections: Default::default(),
                tree: Default::default(),
            });
            let source = cx.entity();
            sidebar_panel.update(cx, |_, cx| {
                cx.observe(&source, |_, _, cx| cx.notify()).detach()
            });
            self.sidebar_panel = Some(sidebar_panel.clone());
            let raw_log_panel = cx.new(|cx| RawLogDockPanel {
                workspace: workspace.clone(),
                buffers: buffers::Buffers::new(self.memory.output(), window, cx),
                state: self.state.clone(),
                focus_handle: cx.focus_handle(),
                watch_started: false,
                narrow: false,
                expanded: None,
            });
            raw_log_panel.update(cx, |_, cx| {
                cx.observe(&source, |s, _, cx| {
                    if s.buffers.mode != Output::Log {
                        cx.notify();
                    }
                })
                .detach();
            });
            self.raw_log_panel = Some(raw_log_panel.clone());
            let inspector_edit_input = cx.new(|cx| TextareaState::new(window, cx));
            let inspector_panel = cx.new(|cx| CellInspectorDockPanel {
                workspace: workspace.clone(),
                edit_input: inspector_edit_input,
                outline: inspector::columns::Outline::new(window, cx),
                symbols: inspector::symbols::Symbols::default(),
                locked: None,
                focus_handle: cx.focus_handle(),
                last_cell: None,
                page: 0,
                thumbnail: None,
                show_raw: false,
                collapsed_json: BTreeSet::new(),
            });
            let source = cx.entity();
            inspector_panel.update(cx, |_, cx| {
                cx.observe(&source, |_, _, cx| cx.notify()).detach()
            });
            self.inspector_panel = Some(inspector_panel.clone());
            let dock_area = dock::new_area(window, cx);
            let sql_panels = self
                .query_tabs
                .iter()
                .map(|tab| (tab.title.clone(), tab.panel.clone()))
                .collect::<HashMap<_, _>>();
            let fallback_sql_panel = self.query_tabs[0].panel.clone();
            let sidebar_panel_for_restore = sidebar_panel.clone();
            let raw_panel_for_restore = raw_log_panel.clone();
            let inspector_panel_for_restore = inspector_panel.clone();
            register_panel(cx, "sql_editor", move |context, _, _| {
                let title = match &context.state().info {
                    PanelInfo::Panel(info) => info
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default(),
                    _ => "",
                };
                let panel = sql_panels
                    .get(title)
                    .cloned()
                    .unwrap_or_else(|| fallback_sql_panel.clone());
                panel_handle(panel)
            });
            register_panel(cx, "workspace_sidebar", move |_, _, _| {
                panel_handle(sidebar_panel_for_restore.clone())
            });
            register_panel(cx, "raw_query_log", move |_, _, _| {
                panel_handle(raw_panel_for_restore.clone())
            });
            register_panel(cx, "cell_inspector", move |_, _, _| {
                panel_handle(inspector_panel_for_restore.clone())
            });
            let default_layout = self
                .query_tabs
                .iter()
                .fold(DockLayout::tabs(), |layout, tab| {
                    layout.panel_view(panel_handle(tab.panel.clone()), cx)
                })
                .active_index(self.active_tab_index);
            let fallback_layout = self
                .dock_layout_state
                .as_ref()
                .and_then(|saved| restore_dock_center_layout(&saved.center, &self.query_tabs))
                .unwrap_or(default_layout);
            let saved_layout = self
                .dock_layout_state
                .clone()
                .map(studio::host::layout::persistent);
            let restored = saved_layout.as_ref().is_some_and(|saved| {
                saved.version == Some(2)
                    && !dock_state_has_duplicate_sql_editor_titles(saved)
                    && self.layout_matches_tabs(saved)
                    && dock_area
                        .update(cx, |area, cx| area.load(saved.clone(), window, cx))
                        .is_ok()
            });
            if !restored {
                dock_area.update(cx, |area, cx| {
                    area.set_center(fallback_layout, window, cx);
                    area.set_dock(
                        DockPlacement::Left,
                        DockLayout::tabs().panel_view(panel_handle(sidebar_panel.clone()), cx),
                        window,
                        cx,
                    );
                    area.set_dock(
                        DockPlacement::Bottom,
                        DockLayout::tabs().panel_view(panel_handle(raw_log_panel), cx),
                        window,
                        cx,
                    );
                    area.set_dock(
                        DockPlacement::Right,
                        DockLayout::tabs().panel_view(panel_handle(inspector_panel), cx),
                        window,
                        cx,
                    );
                    for (placement, size) in [
                        (DockPlacement::Left, 250.),
                        (DockPlacement::Bottom, 178.),
                        (DockPlacement::Right, 288.),
                    ] {
                        area.set_dock_size(placement, px(size), window, cx);
                        if placement != DockPlacement::Left && area.is_dock_open(placement) {
                            area.toggle_dock(placement, window, cx);
                        }
                    }
                });
            }
            if restored
                && !saved_layout
                    .as_ref()
                    .is_some_and(|state| dock_state_contains_panel(state, "workspace_sidebar"))
            {
                dock_area.update(cx, |area, cx| {
                    area.set_dock(
                        DockPlacement::Left,
                        DockLayout::tabs().panel_view(panel_handle(sidebar_panel.clone()), cx),
                        window,
                        cx,
                    );
                });
            }
            self.dock_area = Some(dock_area);
            if self.dock_layout_state.is_some() {
                self.restore_active_panel(window, cx);
            }
        }
        if self.dock_layout_subscription.is_none()
            && let Some(area) = self.dock_area.clone()
        {
            self.dock_layout_subscription =
                Some(cx.subscribe(&area, |workspace, _, event: &DockEvent, cx| {
                    cx.notify();
                    if matches!(event, DockEvent::LayoutChanged) {
                        workspace.schedule_layout_save(cx);
                    }
                }));
        }
        self.start_sync_monitor(cx);
        if self.filter_subscription.is_none() {
            let filter_input = self.fields.filter.clone();
            self.filter_subscription = Some(cx.subscribe(
                &filter_input,
                move |state, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. })
                        && !state.has_grid_drafts()
                        && state.editing_cell.is_none()
                        && !state.has_overlay()
                    {
                        state.page_offset = 0;
                        state.grid_total_rows = None;
                        state.apply_filter(cx);
                    }
                },
            ));
        }
        if let Some((name, change)) = self.completed_table_change.take() {
            let owner = cx.weak_entity();
            window.defer(cx, move |w, cx| {
                let _ = owner.update(cx, |s, cx| s.finish_table_change(name, change, w, cx));
            });
        }
        self.prepare_file_dialog(window, cx);
        if let Some(name) = self
            .import_proposal
            .as_mut()
            .and_then(|p| p.initial_name.take())
        {
            self.fields
                .ddl_table
                .update(cx, |field, cx| field.set_value(name, window, cx));
        }
        if self.live_inputs.is_empty() {
            for input in [
                &self.fields.uri,
                &self.fields.connection_host,
                &self.fields.connection_user,
                &self.fields.connection_password,
                &self.fields.connection_port,
                &self.fields.connection_database,
                &self.fields.connection_schema,
                &self.fields.connection_ssl_ca,
                &self.fields.connection_ssl_cert,
                &self.fields.connection_ssl_key,
                &self.fields.connection_path,
            ] {
                connections::watch_form_input(input, cx);
            }
            let edit = self.fields.grid_edit.clone();
            self.live_inputs.push(cx.subscribe_in(
                &edit,
                window,
                |s, _, event: &InputEvent, w, cx| match event {
                    InputEvent::PressEnter { .. }
                        if s.editing_cell.is_some() && !s.has_overlay() =>
                    {
                        s.stage_grid_cell_edit(cx);
                        s.focus_grid(w, cx);
                    }
                    InputEvent::Change if s.cell_error.take().is_some() => {
                        s.notice.lock().clear();
                        cx.notify();
                    }
                    _ => {}
                },
            ));
            let find = self.fields.find.clone();
            self.live_inputs.push(cx.subscribe_in(
                &find,
                window,
                |s, _, event: &InputEvent, w, cx| match event {
                    InputEvent::PressEnter { shift, .. }
                        if s.active_find_editor().is_some() && !s.has_overlay() =>
                    {
                        s.find_next(
                            if *shift {
                                Direction::Back
                            } else {
                                Direction::Forward
                            },
                            false,
                            w,
                            cx,
                        )
                    }
                    InputEvent::Change | InputEvent::Blur => {
                        s.clear_found(cx);
                        cx.notify();
                    }
                    _ => {}
                },
            ));
            let value = self.fields.condition_value.clone();
            self.live_inputs.push(cx.subscribe_in(
                &value,
                window,
                |s, _, event: &InputEvent, w, cx| match event {
                    InputEvent::PressEnter { .. }
                        if s.grid_conditions_open && s.grid_query && !s.has_overlay() =>
                    {
                        s.add_visual_condition(w, cx);
                    }
                    InputEvent::Change if s.condition_incomplete => {
                        s.condition_incomplete = false;
                        cx.notify();
                    }
                    _ => {}
                },
            ));
            let entries = [
                &self.fields.text_skip,
                &self.fields.text_widths,
                &self.fields.ddl_column,
                &self.fields.ddl_type,
                &self.fields.ddl_default,
                &self.fields.ddl_index,
            ];
            for field in entries.into_iter().chain(self.ddl_form.entries()) {
                self.live_inputs
                    .push(cx.subscribe(field, |s, _, event: &InputEvent, cx| {
                        // A failed run stays on the preview page until the next one.
                        if matches!(event, InputEvent::Change)
                            && (s.file_dialog.is_some() || s.ddl_draft_open && s.ddl_section != 5)
                            && s.overlay_feedback.take().is_some()
                        {
                            cx.notify();
                        }
                    }));
            }
            for field in [
                &self.fields.object_filter,
                &self.fields.history_filter,
                &self.fields.palette,
                &self.fields.ddl_table,
                &self.fields.text_widths,
                &self.fields.text_skip,
                &self.fields.text_null,
                &self.fields.profile_name,
                &self.fields.filter,
            ] {
                let palette = &self.fields.palette == field;
                let objects = &self.fields.object_filter == field;
                self.live_inputs.push(cx.subscribe(
                    field,
                    move |this, _, event: &InputEvent, cx| {
                        if objects && matches!(event, InputEvent::Blur | InputEvent::Focus) {
                            this.object_cursor = None;
                            cx.notify();
                        }
                        if matches!(event, InputEvent::Change) {
                            if palette {
                                this.palette_index = 0;
                                this.palette_scroll.set_offset(point(px(0.), px(0.)));
                            }
                            if objects && let Some(panel) = &this.sidebar_panel {
                                this.object_cursor = None;
                                panel
                                    .read(cx)
                                    .object_scroll
                                    .scroll_to_item(0, ScrollStrategy::Top);
                            }
                            cx.notify();
                        }
                    },
                ));
            }
        }
        self.show_wanted_connection(window, cx);
        self.deliver_tool(window, cx);
        self.deliver_links(window, cx);
        let history_filter = self.fields.history_filter.read(cx).value().to_string();
        let requested = Some((history_filter.clone(), self.state.history_revision()));
        if self.requested_history != requested {
            self.requested_history = requested;
            let request_revision = self.history_load_revision.fetch_add(1, Ordering::Relaxed) + 1;
            let latest_revision = self.history_load_revision.clone();
            let history_state = self.state.clone();
            let history_runtime = self.runtime.clone();
            let filter = history_filter.clone();
            cx.spawn(async move |this, cx| {
                let result = history_runtime
                    .run_blocking(move || {
                        Ok((
                            history_state.search_history(&filter, 100)?,
                            history_state.favorites(12)?,
                            history_state.search_snippets(&filter, 100)?,
                        ))
                    })
                    .await;
                if latest_revision.load(Ordering::Relaxed) != request_revision {
                    return;
                }
                let _ = this.update(cx, |workspace, cx| {
                    match result {
                        Ok((history, favorites, snippets)) => {
                            workspace.history_entries = history;
                            workspace.favorite_entries = favorites;
                            workspace.snippet_entries = snippets;
                        }
                        Err(error) => {
                            *workspace.notice.lock() = tf!(
                                "加载查询历史失败 · {error}",
                                "Could not load the query history · {error}"
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        let saved_scope = self.session.active.as_ref().map(|a| {
            (
                a.config.id.clone(),
                a.config.database.clone().unwrap_or_default(),
                self.state.history_revision(),
            )
        });
        if self.requested_saved_queries != saved_scope {
            self.requested_saved_queries = saved_scope.clone();
            let request_revision = self
                .saved_queries_load_revision
                .fetch_add(1, Ordering::Relaxed)
                + 1;
            if let Some((connection_id, database_name, _)) = saved_scope {
                let latest_revision = self.saved_queries_load_revision.clone();
                let history_state = self.state.clone();
                let runtime = self.runtime.clone();
                cx.spawn(async move |this, cx| {
                    let result = runtime
                        .run_blocking(move || {
                            history_state.list_saved_queries(&connection_id, &database_name)
                        })
                        .await;
                    if latest_revision.load(Ordering::Relaxed) != request_revision {
                        return;
                    }
                    let _ = this.update(cx, |workspace, cx| {
                        match result {
                            Ok(queries) => workspace.saved_queries = queries,
                            Err(error) => {
                                *workspace.notice.lock() = tf!(
                                    "加载已保存查询失败 · {error}",
                                    "Could not load saved queries · {error}"
                                );
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            } else {
                self.saved_queries.clear();
            }
        }
        let focus = self
            .workspace_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let overlay = self.has_overlay();
        if window.focused(cx).is_none()
            || self.overlay_was_open
                && !overlay
                && !self.has_tool_focus(window, cx)
                && self.focused_agent_input(window, cx).is_none()
        {
            window.focus(&focus, cx);
            if !overlay && self.editing_cell.is_some() {
                window.focus(
                    self.fields.grid_edit.read(cx).presentation().focus_handle(),
                    cx,
                );
            } else if !overlay
                && let Some(tab) = self
                    .query_tabs
                    .get(self.active_tab_index)
                    .filter(|t| t.is_sql())
            {
                window.focus(tab.state.read(cx).presentation().focus_handle(), cx);
            }
        }
        if self.login_request.is_some() && !self.overlay_was_open {
            self.fields.connection_password.update(cx, |s, cx| {
                s.set_value("", window, cx);
                window.focus(s.presentation().focus_handle(), cx);
            });
        }
        self.overlay_was_open = overlay;
        let mut root = self
            .desktop(window, cx)
            .track_focus(&focus)
            .key_context(WORKSPACE_CONTEXT)
            .capture_key_down(cx.listener(Self::overlay_key))
            .on_action(
                cx.listener(|s, _: &NextDocument, w, cx| s.switch_document(false, true, w, cx)),
            )
            .on_action(
                cx.listener(|s, _: &PreviousDocument, w, cx| s.switch_document(true, true, w, cx)),
            )
            .on_modifiers_changed(cx.listener(Self::switch_on_release));
        #[cfg(target_os = "macos")]
        {
            root = root
                .on_action(|_: &crate::app_menu::Minimize, w, _| w.minimize_window())
                .on_action(|_: &crate::app_menu::Zoom, w, _| w.zoom_window())
                .on_action(|_: &crate::app_menu::Fullscreen, w, _| w.toggle_fullscreen());
        }
        root = root.on_action(cx.listener(|s, _: &QuitWorkspace, w, cx| {
            if s.request_close(w, cx) {
                w.remove_window();
            }
        }));
        root = root.on_action(cx.listener(|this, _: &ToggleCommandPalette, window, cx| {
            if this.palette_open {
                this.dismiss_overlay(window, cx);
            } else {
                this.open_palette(false, window, cx);
            }
        }));
        crate::startup_trace::render_tree_ready();
        if self.has_overlay() {
            return root
                .on_action(cx.listener(|this, _: &StopQuery, w, cx| this.dismiss_overlay(w, cx)));
        }
        #[cfg(target_os = "macos")]
        {
            root = root.on_action(cx.listener(|s, action: &crate::app_menu::OpenTool, w, cx| {
                s.launch_tool(action.0, w, cx);
            }));
        }
        root =
            root.on_action(cx.listener(|s, _: &OpenPreferences, w, cx| s.preferences(0, w, cx)))
                .on_action(cx.listener(|s, _: &ShowAbout, w, cx| {
                    s.preferences(preferences::about::PAGE, w, cx)
                }))
                .on_action(cx.listener(|s, _: &CheckForUpdates, w, cx| s.check_for_updates(w, cx)))
                .on_action(cx.listener(|s, _: &NewConnection, w, cx| s.new_connection(w, cx)))
                .on_action(cx.listener(|s, _: &ToggleQueryLog, w, cx| {
                    s.toggle_view(WorkspacePanel::Log, w, cx)
                }));
        root = root.on_action(
            cx.listener(|this, _: &OpenScript, window, cx| this.open_script(window, cx)),
        );
        root = root.on_action(cx.listener(|this, _: &NewQuery, window, cx| {
            this.new_query_tab(window, cx);
        }));
        root = root.on_action(cx.listener(|s, _: &ReopenQuery, w, cx| s.reopen_query(w, cx)));
        root = root.on_action(cx.listener(|s, _: &SearchObjects, w, cx| s.search_objects(w, cx)));
        root = root.on_action(cx.listener(|this, _: &CloseQueryTab, window, cx| {
            this.close_query_tab(this.active_tab_index, window, cx);
        }));
        root = root.on_action(cx.listener(|s, _: &ToggleFocus, w, cx| s.toggle_focus(w, cx)));
        root = root
            .on_action(cx.listener(|s, _: &ToggleSidebar, w, cx| {
                s.toggle_view(WorkspacePanel::Objects, w, cx)
            }))
            .on_action(cx.listener(|s, _: &ToggleHistory, w, cx| {
                s.toggle_view(WorkspacePanel::History, w, cx)
            }))
            .on_action(cx.listener(|s, _: &ShowOutline, w, cx| s.show_sql_outline(w, cx)))
            .on_action(
                cx.listener(|s, _: &SearchQueries, w, cx| s.show_output(Output::Search, w, cx)),
            )
            .on_action(
                cx.listener(|s, _: &ShowProblems, w, cx| s.show_output(Output::Problems, w, cx)),
            )
            .on_action(cx.listener(|s, _: &ToggleInspector, w, cx| {
                s.toggle_view(WorkspacePanel::Inspector, w, cx)
            }))
            .on_action(cx.listener(|s, _: &NavigateBack, w, cx| s.navigate(Direction::Back, w, cx)))
            .on_action(
                cx.listener(|s, _: &NavigateForward, w, cx| s.navigate(Direction::Forward, w, cx)),
            )
            .on_action(
                cx.listener(|s, _: &SplitQuery, w, cx| s.split_query(Placement::Right, w, cx)),
            );
        root = root.on_action(
            cx.listener(|this, _: &ExecuteQuery, window, cx| this.run_current_query(window, cx)),
        );
        root = root
            .on_action(cx.listener(|s, _: &EditWithAi, w, cx| s.edit_with_ai(w, cx)))
            .on_action(cx.listener(|s, _: &AddSqlToAgent, w, cx| s.quote_sql_in_agent(w, cx)))
            .on_action(cx.listener(|s, _: &ToggleAgentFocus, w, cx| s.toggle_agent_focus(w, cx)))
            .on_action(cx.listener(|s, _: &FocusAgentThreads, w, cx| s.focus_agent_threads(w, cx)))
            .on_action(cx.listener(|s, _: &NewAgent, w, cx| s.open_agent(None, w, cx)));
        root = root
            .on_action(cx.listener(|this, _: &ExecuteAllQuery, w, cx| this.run_all_query(w, cx)));
        root = root.on_action(cx.listener(|this, _: &CommitGridChanges, window, cx| {
            if this.grid_query && this.editing_cell.is_none() && this.has_grid_drafts() {
                this.review_grid_changes(window, cx);
            } else if this
                .query_tabs
                .get(this.active_tab_index)
                .is_some_and(QueryTab::is_sql)
            {
                this.save_active_query(window, cx);
            }
        }));
        root = root.on_action(cx.listener(|this, _: &RefreshObjects, _, cx| {
            if this.is_grid_tab() && this.selected_table.lock().is_some() {
                this.apply_filter(cx);
            } else if this
                .query_tabs
                .get(this.active_tab_index)
                .is_some_and(|tab| tab.structure_context.is_some())
                && this.selected_table.lock().is_some()
            {
                this.load_structure(cx);
                if this.structure_tab == 4 {
                    this.generate_er_diagram(cx);
                }
            } else {
                this.refresh_objects(cx);
            }
        }));
        root = root.on_action(cx.listener(|this, _: &StopQuery, window, cx| {
            if this.has_overlay() {
                this.dismiss_overlay(window, cx);
            } else if this.session.query_cancel.is_none()
                && this.session.export_cancel.is_none()
                && this.restore_cancel.is_none()
                && this
                    .fields
                    .object_filter
                    .focus_handle(cx)
                    .is_focused(window)
                && !this.fields.object_filter.read(cx).is_composing()
            {
                this.object_cursor = None;
                this.fields
                    .object_filter
                    .update(cx, |state, cx| state.set_value("", window, cx));
                cx.notify();
            } else if this.editing_cell.is_some() {
                this.cancel_grid_cell_edit(cx);
                this.focus_grid(window, cx);
            } else if this.active_find_editor().is_some() {
                this.set_find_open(false, window, cx);
            } else {
                this.cancel_query();
            }
        }));
        root
    }
}

fn should_start_demo(
    configs: &[ConnectionConfig],
    drafts: &[String],
    objects: &[(String, Option<GridTabContext>, Option<ObjectTabContext>)],
    has_layout: bool,
) -> bool {
    matches!(configs, [config] if config.is_demo)
        && drafts.is_empty()
        && objects.is_empty()
        && !has_layout
}

// Drafts are saved in creation order. Dock traversal order changes when a
// panel is dragged, and closing tabs can leave gaps in their numeric IDs.
fn restored_query_numbers(layout: Option<&DockAreaState>, count: usize) -> Vec<usize> {
    fn collect(panel: &PanelState, ids: &mut BTreeSet<usize>) {
        if panel.panel_name == "sql_editor"
            && let PanelInfo::Panel(info) = &panel.info
            && let Some(id) = info
                .get("title")
                .and_then(|v| v.as_str())
                .and_then(|s| s.strip_prefix("Query "))
                .and_then(|s| s.parse::<usize>().ok())
            && id > 0
            && id < usize::MAX
        {
            ids.insert(id);
        }
        for child in &panel.children {
            collect(child, ids);
        }
    }
    let mut ids = BTreeSet::new();
    if let Some(layout) = layout {
        collect(&layout.center, &mut ids);
        for dock in [&layout.left_dock, &layout.right_dock, &layout.bottom_dock]
            .into_iter()
            .flatten()
        {
            collect(dock.panel(), &mut ids);
        }
    }
    if ids.len() == count {
        ids.into_iter().collect()
    } else {
        (1..=count).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ConnectionConfig, DockAreaState, restored_query_numbers, should_start_demo, starter_sql,
    };
    #[test]
    fn restore_drafts_in_creation_order_after_a_split_or_close() {
        let state: DockAreaState = serde_json::from_value(serde_json::json!({
            "version":2,"center":{"panel_name":"TabPanel","children":[
                {"panel_name":"sql_editor","children":[],"info":{"panel":{"title":"Query 8"}}},
                {"panel_name":"sql_editor","children":[],"info":{"panel":{"title":"Data · orders"}}},
                {"panel_name":"sql_editor","children":[],"info":{"panel":{"title":"Query 3"}}}
            ],"info":{"tabs":{"active_index":0}}}
        })).unwrap();
        assert_eq!(restored_query_numbers(Some(&state), 2), [3, 8]);
        assert_eq!(restored_query_numbers(Some(&state), 1), [1]);
    }
    #[test]
    fn never_auto_connect_a_saved_profile_or_evaluate_restored_user_sql() {
        let demo = ConnectionConfig::demo();
        let mut real = demo.clone();
        real.id = "my-local-db".into();
        real.is_demo = false;
        let starter = starter_sql().to_owned();
        assert!(should_start_demo(
            std::slice::from_ref(&demo),
            &[],
            &[],
            false
        ));
        assert!(!should_start_demo(
            std::slice::from_ref(&demo),
            &[],
            &[],
            true
        ));
        assert!(!should_start_demo(
            std::slice::from_ref(&demo),
            &[format!("{starter} DELETE FROM orders;")],
            &[],
            true
        ));
        assert!(!should_start_demo(
            std::slice::from_ref(&demo),
            std::slice::from_ref(&starter),
            &[],
            true
        ));
        assert!(!should_start_demo(&[demo, real], &[starter], &[], true));
    }
}

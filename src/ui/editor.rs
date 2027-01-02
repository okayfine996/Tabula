use gpui_kit::component::{
    ActiveTheme as _,
    button::ButtonCustomVariant,
    input::{Escape, Position, Replace, Search},
    tooltip::Tooltip,
};

use super::{
    editor_commands::MAX_FIND_BYTES, editor_menu::EditorMenu, results::minimum_result_height, *,
};
use crate::{
    db::explain::can_profile,
    i18n::{by_locale, count_text, tf, tr},
    shortcuts::PrefillPrompt,
};

gpui_kit::actions!([InlineAssist]);

/// The longest text, in bytes, whose matches are counted on every redraw.
const COUNTED_TEXT: usize = 1024 * 1024;
const EDITOR_LINE_HEIGHT: f32 = 1.6;
const RESIZE_HANDLE_HEIGHT: f32 = 5.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunLabel {
    Icon,
    Text,
    TextAndShortcut,
}

impl RunLabel {
    fn for_width(width: f32) -> Self {
        if width < 210. {
            Self::Icon
        } else if width < 620. {
            Self::Text
        } else {
            Self::TextAndShortcut
        }
    }
}

/// Keep the two inputs editable when a query shares the center with other panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindLayout {
    Inline,
    TwoRows,
    ThreeRows,
}

impl FindLayout {
    fn for_width(width: f32) -> Self {
        if width < 320. {
            Self::ThreeRows
        } else if width < 650. {
            Self::TwoRows
        } else {
            Self::Inline
        }
    }

    fn height(self) -> f32 {
        match self {
            Self::Inline => 44.,
            Self::TwoRows => 74.,
            Self::ThreeRows => 106.,
        }
    }
}

impl Workspace {
    pub(super) fn active_find_editor(&self) -> Option<&Entity<EditorState>> {
        self.input
            .as_ref()
            .filter(|editor| self.find_editor == Some(editor.entity_id()))
    }

    pub(super) fn set_find_open(&mut self, open: bool, w: &mut Window, cx: &mut Context<Self>) {
        if open && self.awaits_review(cx) {
            return;
        }
        self.clear_found(cx);
        let Some(input) = &self.input else {
            return;
        };
        if open {
            let state = input.read(cx);
            let range = state.selected_range();
            // Preserve the native Find gesture. A selection seeds the query,
            // and invoking Find again lets typing replace the previous term.
            let selection = (!range.is_empty() && range.len() <= MAX_FIND_BYTES)
                .then(|| state.selected_text().to_string())
                .filter(|s| !s.contains(['\r', '\n', '\t']))
                .map(|s| {
                    if self.find_regex {
                        regex::escape(&s)
                    } else {
                        s
                    }
                })
                .filter(|s| s.len() <= MAX_FIND_BYTES);
            self.find_editor = Some(input.entity_id());
            self.fields.find.update(cx, |field, cx| {
                if let Some(selection) = selection {
                    field.set_value(selection, w, cx);
                }
                field.focus(w, cx);
                field.select_all(w, cx);
            });
        } else if self.find_editor == Some(input.entity_id()) {
            self.find_editor = None;
            w.focus(input.read(cx).presentation().focus_handle(), cx);
        }
        cx.notify();
    }

    /// How many matches the open find bar has, shown at the end of its field.
    fn find_count(&self, tab: &QueryTab, compact: bool, cx: &Context<Self>) -> Option<Div> {
        if self.find_editor != Some(tab.state.entity_id())
            || self.fields.find.read(cx).value().is_empty()
        {
            return None;
        }
        let text = tab.state.read(cx).value();
        if text.len() > COUNTED_TEXT {
            return None;
        }
        let (label, color) = match self.find_pattern(cx).map(|p| p.find_iter(&text).count()) {
            Ok(0) => (
                if compact { "0" } else { tr("没有匹配项") }.to_owned(),
                warning(),
            ),
            Ok(count) => (count_text(count), muted()),
            Err(_) if compact => {
                return Some(
                    div().child(
                        div()
                            .id("invalid-search")
                            .child(glyph(I::CircleAlert, 14.).text_color(danger()))
                            .tooltip(|w, cx| Tooltip::new(tr("表达式无效")).build(w, cx)),
                    ),
                );
            }
            Err(_) => (tr("表达式无效").to_owned(), danger()),
        };
        Some(
            div()
                .flex_shrink_0()
                .text_size(px(12.))
                .text_color(color)
                .child(label),
        )
    }

    fn render_find_replace_dock(
        &self,
        tab: &QueryTab,
        layout: FindLayout,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = self.find_count(tab, layout != FindLayout::Inline, cx);
        let find = text_field(&self.fields.find)
            .aria_label(tr("查找"))
            .when_some(count, Input::suffix);
        let replace = text_field(&self.fields.replace).aria_label(tr("替换为"));
        let close = icon_btn("close-find", I::X, tr("关闭"))
            .on_click(cx.listener(|s, _, w, cx| s.set_find_open(false, w, cx)));
        let action =
            |id: &'static str, icon, label: &'static str| icon_btn(id, icon, label).size(rems(1.5));
        let search_actions = row()
            .gap(rems(0.125))
            .flex_shrink_0()
            .child(
                switched(
                    action("case-sensitive", I::CaseSensitive, tr("区分大小写")),
                    self.find_case_sensitive,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    s.find_case_sensitive = !s.find_case_sensitive;
                    s.clear_found(cx);
                    cx.notify();
                })),
            )
            .child(
                switched(
                    action("find-regex", I::Regex, tr("正则表达式")),
                    self.find_regex,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    s.find_regex = !s.find_regex;
                    s.clear_found(cx);
                    cx.notify();
                })),
            )
            .child(
                switched(
                    action("find-word", I::WholeWord, tr("全词匹配")),
                    self.find_whole_word,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    s.find_whole_word = !s.find_whole_word;
                    s.clear_found(cx);
                    cx.notify();
                })),
            )
            .child(
                action("find-previous", I::ArrowUp, tr("上一个匹配"))
                    .on_click(cx.listener(|s, _, w, cx| s.find_next(Direction::Back, true, w, cx))),
            )
            .child(
                action("find-next", I::ArrowDown, tr("下一处")).on_click(
                    cx.listener(|s, _, w, cx| s.find_next(Direction::Forward, true, w, cx)),
                ),
            )
            .child(
                action("find-all", I::ListChecks, tr("选择所有匹配"))
                    .on_click(cx.listener(|s, _, w, cx| s.select_all_matches(w, cx))),
            );
        let replace_row = row()
            .gap_1()
            .child(div().min_w_0().flex_1().child(replace))
            .child(
                icon_btn("replace", I::Replace, tr("替换"))
                    .on_click(cx.listener(|s, _, w, cx| s.replace_current(w, cx))),
            )
            .child(
                icon_btn("replace-all", I::ReplaceAll, tr("全部替换"))
                    .on_click(cx.listener(|s, _, w, cx| s.replace_all(w, cx))),
            );
        let bar = match layout {
            FindLayout::ThreeRows => column()
                .gap_1()
                .px_2()
                .justify_center()
                .child(
                    row()
                        .gap_1()
                        .child(div().min_w_0().flex_1().child(find))
                        .child(close),
                )
                .child(search_actions.justify_between())
                .child(replace_row),
            FindLayout::TwoRows | FindLayout::Inline => {
                let search_row = row()
                    .gap_1()
                    .child(div().min_w_0().flex_1().child(find))
                    .child(search_actions);
                let replace_row = replace_row.child(close);
                if layout == FindLayout::Inline {
                    row()
                        .gap_1()
                        .px_3()
                        .child(search_row.flex_1())
                        .child(replace_row.flex_1())
                } else {
                    column()
                        .gap_1()
                        .px_2()
                        .justify_center()
                        .child(search_row)
                        .child(replace_row)
                }
            }
        };
        bar.on_action(cx.listener(|s, _: &Search, window, cx| s.set_find_open(true, window, cx)))
            .h(px(layout.height()))
            .flex_shrink_0()
            .bg(panel())
            .border_b_1()
            .border_color(line())
    }

    fn run_button(&self, running: bool, label: RunLabel, cx: &Context<Self>) -> Button {
        let compact = label == RunLabel::Icon;
        if running {
            return Button::new("stop")
                .danger()
                .small()
                .h(rems(1.625))
                .px_2()
                .text_size(rems(0.8125))
                .icon(glyph(I::Square, 15.))
                .accessibility_label(tr("停止"))
                .tooltip(tr("停止"))
                .when(!compact, |b| b.label(tr("停止")))
                .on_click(cx.listener(|s, _, _, cx| {
                    s.cancel_query();
                    cx.notify();
                }));
        }
        let shortcut = self.shortcut_hint("execute_query", cx);
        let tint = cx.theme().primary;
        Button::new("dock-sql-run-current")
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(tint.opacity(0.64))
                    .foreground(cx.theme().ring)
                    .hover(tint.opacity(0.20))
                    .active(tint.opacity(0.28)),
            )
            .small()
            .h(rems(1.625))
            .px_2()
            .icon(glyph(I::Play, 15.))
            .accessibility_label(tr("运行"))
            .tooltip(tf!(
                "执行选区或当前语句  {shortcut}",
                "Run selection or current statement  {shortcut}"
            ))
            .when(!compact, |b| b.label(tr("运行")))
            .when(
                label == RunLabel::TextAndShortcut && !shortcut.is_empty(),
                |b| b.child(key_hint(shortcut).ml_1()),
            )
            .on_click(cx.listener(|s, _, w, cx| s.run_current_query(w, cx)))
    }

    fn editor_bar(
        &self,
        tab: &QueryTab,
        width: f32,
        inline: Option<Div>,
        cx: &mut Context<Self>,
    ) -> Div {
        let owner = cx.entity();
        let vim = self.vim_mode_enabled;
        let finding = self.find_editor == Some(tab.state.entity_id());
        // The tab may be in a split beside a tab of another connection.
        let session = match tab.connection() {
            Some(id) => self.session_for(id),
            None => Some(&self.session),
        };
        let active = session.and_then(|session| session.active.as_ref());
        let running = session.is_some_and(|session| session.is_running);
        let find = switched(
            icon_btn("editor-find", I::Search, tr("查找和替换")),
            finding,
        )
        .on_click(cx.listener(move |s, _, w, cx| s.set_find_open(!finding, w, cx)));
        // With both the log and a vertical split, one line of SQL and one
        // complete row of data fit only if the toolbar shares the editor row.
        if let Some(editor) = inline {
            return row()
                .flex_1()
                .min_h_0()
                .px_1()
                .gap_0p5()
                .child(if active.is_some() || running {
                    self.run_button(running, RunLabel::Icon, cx)
                } else {
                    self.connect_button(tab, width, cx)
                })
                .when(width >= 300. && !self.configs.is_empty(), |bar| {
                    bar.child(self.connection_picker(tab, width, true, cx))
                })
                .child(editor.h_full())
                .when(!finding, |bar| bar.child(find));
        }
        let controls = session.filter(|session| session.has_transaction_controls());
        let can_begin = controls.is_some_and(|session| !session.editor_transaction().is_open());
        let session_busy = self.grid_locked();
        let tables = active.is_some_and(|a| a.config.kind.has_tables());
        let tools = active.is_some_and(|a| studio::Page::Query.supported(&a.config.kind));
        let explain = active.is_some_and(|a| {
            a.dialect()
                .engine()
                .explain()
                .is_some_and(|plan| a.config.kind == *a.dialect() || !plan.needs_driver())
        });
        let dialect = self.editor_dialect(tab);
        let sql_editor = dialect.is_some() || tab.connection().is_none();
        let profile = active.is_some_and(|a| can_profile(a.dialect()));
        // Keep the primary row stable across widths. Secondary execution commands
        // live together in the menu. An open transaction stays within reach.
        let can_format = width >= 340.;
        let active_transaction = controls.filter(|_| !can_begin);
        let commands = EditorMenu {
            owner,
            explain,
            profile,
            begin: can_begin,
            format: !can_format,
            sql: sql_editor,
            ai: sql_editor && self.settings_snapshot.ai.preferences.enabled,
            navigate: dialect.is_some(),
            tables,
            tools,
            running,
            locked: session_busy,
            vim,
        };
        let extra = icon_btn("query-more", I::Ellipsis, tr("更多查询工具"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                commands.build(tall_menu(menu, 125., window))
            });
        let format = compact_tool("format-sql", I::Wand, tr("格式化"), width < 590.)
            .tooltip(tr("格式化选区或全文"))
            .on_click(cx.listener(|s, _, w, cx| s.format_active_query(w, cx)));
        row()
            .w_full()
            .h(DOCUMENT_TOOLBAR_HEIGHT)
            .px_2()
            .gap_0p5()
            .border_b_1()
            .border_color(hairline())
            .overflow_hidden()
            .flex_shrink_0()
            .when(active.is_none(), |bar| {
                bar.child(self.connect_button(tab, width, cx)).when_some(
                    self.connection_failure(tab),
                    |bar, error| {
                        bar.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(danger())
                                .child(error),
                        )
                    },
                )
            })
            .when(active.is_some() || running, |bar| {
                bar.child(self.run_button(running, RunLabel::for_width(width), cx))
            })
            .when(!self.configs.is_empty(), |bar| {
                let compact = width < 390. || (active_transaction.is_some() && width < 600.);
                bar.when(width >= 520., |bar| bar.child(separator()))
                    .child(self.connection_picker(tab, width, compact, cx))
            })
            .when_some(
                active_transaction.filter(|_| width >= 340.),
                |bar, session| bar.child(self.transaction_menu("editor-transaction", session, cx)),
            )
            .child(div().flex_1().min_w_0())
            .when(can_format, |bar| bar.child(format))
            .when(sql_editor && width > 360., |bar| {
                bar.child(
                    icon_btn("save-sql", I::Save, tr("保存查询"))
                        .tooltip(tf!(
                            "保存查询  {}",
                            "Save query  {}",
                            self.shortcut_hint("commit_grid", cx)
                        ))
                        .on_click(cx.listener(|s, _, w, cx| s.save_active_query(w, cx))),
                )
            })
            .when(
                width > 430.
                    && self.settings_snapshot.ai.preferences.enabled
                    && self.settings_snapshot.ai.preferences.inline_button
                    && active.is_some_and(|a| a.config.kind.is_sql()),
                |bar| {
                    bar.child(
                        icon_btn("edit-with-ai", I::Sparkles, tr("用 AI 编写或修改 SQL"))
                            .tooltip(tf!(
                                "用 AI 编写或修改 SQL  {}",
                                "Write or change SQL with AI  {}",
                                self.shortcut_hint("edit_with_ai", cx)
                            ))
                            .on_click(cx.listener(|s, _, w, cx| s.edit_with_ai(w, cx))),
                    )
                },
            )
            .when(self.vim_mode_enabled && width >= 620., |bar| {
                bar.child(
                    div()
                        .text_xs()
                        .text_color(accent())
                        .child(if self.vim_insert_mode {
                            tr("Vim · 插入")
                        } else {
                            tr("Vim · 普通")
                        }),
                )
            })
            .when(width >= 520., |bar| bar.child(separator()))
            .child(find)
            .child(extra)
    }

    /// Opens the connection of the tab, or lets the user choose one.
    fn connect_button(&self, tab: &QueryTab, width: f32, cx: &Context<Self>) -> Button {
        let connect = |title: String| {
            if width < 320. {
                icon_btn("connect-editor", I::Plug, title).primary()
            } else {
                action_btn("connect-editor", I::Plug, by_locale(tr("连接"), "Connect"))
                    .h(rems(1.625))
                    .px_2()
                    .accessibility_label(title.clone())
                    .tooltip(title)
            }
        };
        let Some((index, config)) = tab.connection().and_then(|id| {
            self.configs
                .iter()
                .enumerate()
                .find(|(_, config)| config.id == id)
        }) else {
            return connect(tr("连接数据库").to_owned())
                .on_click(cx.listener(|s, _, w, cx| s.open_palette(true, w, cx)));
        };
        let connecting = self.is_opening(&config.id);
        let id = config.id.clone();
        connect(tf!("连接 {}", "Connect to {}", config.name))
            .loading(connecting)
            .disabled(connecting)
            .on_click(cx.listener(move |s, _, _, cx| {
                // The list may have changed since the last frame.
                if s.configs.get(index).is_some_and(|config| config.id == id) {
                    s.connect(index, cx);
                }
            }))
    }

    fn connection_failure(&self, tab: &QueryTab) -> Option<String> {
        let id = tab.connection()?;
        let error = self.connection_errors.get(id)?;
        Some(tf!("连接失败 · {error}", "Connection failed · {error}"))
    }

    /// Shows the connection of the tab and moves the tab to another one.
    fn connection_picker(
        &self,
        tab: &QueryTab,
        width: f32,
        compact: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let owner = cx.entity();
        let selected = tab.connection().map(str::to_owned);
        let current = self
            .configs
            .iter()
            .find(|config| Some(config.id.as_str()) == selected.as_deref());
        let choices = self
            .configs
            .iter()
            .map(|config| {
                (
                    config.id.clone(),
                    config.name.clone(),
                    self.session_for(&config.id).is_some(),
                )
            })
            .collect::<Vec<_>>();
        let name = current.map_or_else(|| tr("选择连接").to_owned(), |config| config.name.clone());
        let hint = tf!("查询连接：{name}", "Query connection: {name}");
        // With a single live target its name is already in the title bar.
        // Disambiguate by name whenever the target can differ across panes.
        let label = current
            .filter(|config| {
                self.configs.len() == 1 && self.session.id() == Some(config.id.as_str())
            })
            .map_or(name, |config| config.kind.info().name.to_owned());
        Button::new("editor-connection")
            .ghost()
            .small()
            .h_7()
            .max_w(px((width * 0.32).clamp(72., 190.)))
            .icon(
                glyph(I::Database, 14.).text_color(
                    current
                        .filter(|config| {
                            self.configs.len() > 1
                                || config.color.is_some()
                                || production(&config.environment)
                        })
                        .map_or_else(muted, connection_color),
                ),
            )
            .dropdown_caret(!compact)
            .accessibility_label(hint.clone())
            .tooltip(hint)
            .when(!compact, |button| button.label(label))
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu
                    .min_w(px(210.))
                    .max_h(px(400.))
                    .scrollable(true)
                    .label(tr("将此查询移到"));
                for (id, name, open) in &choices {
                    let target = id.clone();
                    let current = selected.as_ref() == Some(id);
                    menu = menu.item(
                        item(
                            &owner,
                            name.clone(),
                            if current {
                                I::Check
                            } else if *open {
                                I::Plug
                            } else {
                                I::Unplug
                            },
                            move |s, w, cx| s.move_tab_to_connection(&target, w, cx),
                        )
                        .checked(current),
                    );
                }
                menu
            })
    }

    fn result_resize_handle(
        &self,
        result_height: f32,
        minimum: f32,
        height_limit: f32,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let resize_drag = PanelHeightResizeDrag {
            initial_height: result_height,
            start_y: Arc::new(Mutex::new(None)),
            local_offset_y: Arc::new(Mutex::new(None)),
        };
        let resize_owner = cx.entity();
        div()
            .id("sql-results-resize-handle")
            .h(px(RESIZE_HANDLE_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .cursor_row_resize()
            .bg(cx.theme().background)
            .border_b_1()
            .border_color(line())
            .hover(|s| s.bg(selected()).border_color(accent()))
            .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                if e.click_count() == 2 {
                    s.result_panel_height = 0.;
                    s.save_display_settings(s.follow_system_theme, tr("无法保存面板布局"), cx);
                    cx.notify();
                }
            }))
            .on_drag(resize_drag, move |drag, offset, _, cx| {
                *drag.local_offset_y.lock() = Some(f32::from(offset.y));
                cx.new(|_| Empty)
            })
            .on_drag_move(
                move |event: &DragMoveEvent<PanelHeightResizeDrag>, _, app| {
                    let drag = event.drag(app);
                    let start = {
                        let mut start = drag.start_y.lock();
                        *start.get_or_insert_with(|| {
                            f32::from(event.bounds.origin.y)
                                + drag.local_offset_y.lock().unwrap_or(0.)
                        })
                    };
                    let height = (drag.initial_height - f32::from(event.event.position.y) + start)
                        .clamp(minimum, height_limit);
                    resize_owner.update(app, |workspace, cx| {
                        workspace.result_panel_height = height;
                        workspace.save_display_settings(
                            workspace.follow_system_theme,
                            tr("无法保存面板布局"),
                            cx,
                        );
                        cx.notify();
                    });
                },
            )
    }

    /// Keep the destination and cancellation available without offering commands on the
    /// hidden original. Review never changes the saved split, search or result presentation.
    fn review_bar(&self, tab: &QueryTab, width: f32, cx: &Context<Self>) -> Div {
        let session = tab.connection().and_then(|id| self.session_for(id));
        let running = session.is_some_and(|s| s.is_running);
        let label = if width >= 340. {
            RunLabel::Text
        } else {
            RunLabel::Icon
        };
        row()
            .w_full()
            .h(DOCUMENT_TOOLBAR_HEIGHT)
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(hairline())
            .overflow_hidden()
            .flex_shrink_0()
            .child(
                self.run_button(running, label, cx)
                    .when(!running, |button| {
                        button.disabled(true).tooltip(tr("请先接受或放弃 AI 建议"))
                    }),
            )
            .when_some(session.and_then(|s| s.active.as_ref()), |bar, active| {
                let config = &active.config;
                let database = config.target_name();
                let name = if database.is_empty() || database == config.name {
                    config.name.clone()
                } else {
                    format!("{} · {database}", config.name)
                };
                bar.child(glyph(I::Database, 14.).text_color(connection_color(config)))
                    .child(div().truncate().min_w_0().text_sm().child(name))
            })
            .child(div().flex_1())
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted())
                    .child(by_locale("只读预览", "Read-only preview")),
            )
    }

    fn editor_line_height(&self) -> f32 {
        (f32::from(self.editor_font_size) * EDITOR_LINE_HEIGHT).ceil()
    }

    pub(super) fn render_sql_console(
        &self,
        tab: &QueryTab,
        viewport_width: f32,
        viewport_height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let editor = tab.state.clone();
        if let Some(panel) = &tab.ai.panel
            && let Some(diff) = panel.read(cx).diff(cx)
        {
            return column()
                .size_full()
                .bg(paper())
                .overflow_hidden()
                .child(self.review_bar(tab, viewport_width, cx))
                .child(inline::anchored(
                    self.sql_field(tab, false, Some(diff.clone()), cx),
                    diff,
                    px(self.editor_line_height()),
                    panel,
                    cx,
                ));
        }
        let find_open = self.find_editor == Some(editor.entity_id());
        let find_layout = FindLayout::for_width(viewport_width);
        let find_height = if find_open { find_layout.height() } else { 0. };
        let remaining = viewport_height - find_height;
        let minimum = minimum_result_height(self.grid_row_height);
        let toolbar = f32::from(DOCUMENT_TOOLBAR_HEIGHT.to_pixels(window.rem_size()));
        // Reserve a toolbar, the splitter, and at least one padded editor line.
        let line_height = self.editor_line_height();
        // Reserve room for the request preview and buttons, including on a tab with results.
        // Keep the user's result height and expansion choice for after the assistant closes.
        let has_assistant = tab.ai.panel.is_some();
        let assistant_room = if has_assistant {
            f32::from(window.rem_size()) * 22.
        } else {
            0.
        };
        let short = remaining - assistant_room
            < minimum + toolbar + RESIZE_HANDLE_HEIGHT + line_height + 32.;
        let plan = tab.execution_plan.lock().is_some();
        let has_output = plan
            || self.session.running_editor == Some(editor.entity_id())
            || !tab.results.lock().is_empty()
            || !tab.output.lock().is_empty();
        let collapsed = !plan
            && match tab.presentation.results_mode {
                ResultsMode::Auto => short,
                ResultsMode::Collapsed => true,
                ResultsMode::Expanded => false,
            };
        // Hide secondary surfaces during search without changing the tab's
        // saved expansion mode or the user's preferred result height.
        let search_only = find_open && remaining < minimum + line_height + 8.;
        let show_results = has_output && !search_only && !(has_assistant && short);
        let inline = !has_assistant && (search_only || (show_results && short && !collapsed));
        let field = self.sql_field(tab, inline, None, cx).when(inline, |field| {
            let room = if search_only {
                remaining
            } else {
                remaining - minimum - 1.
            };
            // Center a single line. A taller field can show additional lines.
            field.py(px(((room - line_height - 4.) / 2.).clamp(0., 8.)))
        });
        let mut body = column()
            .size_full()
            .bg(paper())
            .overflow_hidden()
            .when(!inline, |body| {
                body.child(self.editor_bar(tab, viewport_width, None, cx))
            })
            .child(motion::reveal(
                ("find-replace", editor.entity_id()),
                find_open,
                self.render_find_replace_dock(tab, find_layout, cx),
                window,
                cx,
            ))
            .child(match &tab.ai.panel {
                _ if inline => self
                    .editor_bar(tab, viewport_width, Some(field), cx)
                    .into_any_element(),
                Some(panel) => inline::anchored(field, editor.clone(), px(line_height), panel, cx)
                    .into_any_element(),
                None => field.into_any_element(),
            });
        if !show_results {
            return body;
        }
        let limit = (remaining - assistant_room - 145.).clamp(minimum, 800.);
        let height = if collapsed {
            f32::from(TAB_STRIP_HEIGHT)
        } else if inline {
            minimum
        } else {
            let preferred = if self.result_panel_height > 0. {
                self.result_panel_height
            } else {
                (remaining * 0.58).min(410.)
            };
            preferred.clamp(minimum, limit)
        };
        body = if !collapsed && limit > minimum {
            body.child(self.result_resize_handle(height, minimum, limit, cx))
        } else {
            body.child(rule())
        };
        body.child(
            div()
                .h(px(height))
                .flex_shrink_0()
                .overflow_hidden()
                .child(self.render_results(collapsed, tab, viewport_width, window, cx)),
        )
    }

    fn sql_field(
        &self,
        tab: &QueryTab,
        tight: bool,
        diff: Option<Entity<EditorState>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let editor = tab.state.clone();
        let reviewing = diff.is_some();
        let vim_editor = editor.clone();
        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(!tight, |editor| editor.py_1())
            .when_some(
                tab.ai.panel.as_ref().filter(|_| reviewing),
                inline::review_keys,
            )
            .when(!reviewing, |body| {
                body.key_context("TabulaSqlEditor")
                    .on_action(cx.listener(|s, prompt: &PrefillPrompt, window, cx| {
                        if s.input
                            .as_ref()
                            .is_some_and(|input| !input.read(cx).is_composing())
                        {
                            s.prefill_assistant(&prompt.0, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|s, _: &InlineAssist, window, cx| {
                        if !s
                            .input
                            .as_ref()
                            .is_some_and(|input| input.read(cx).is_composing())
                        {
                            s.edit_with_ai(window, cx);
                        }
                    }))
                    .capture_action(cx.listener(|s, _: &Replace, window, cx| {
                        cx.stop_propagation();
                        s.set_find_open(true, window, cx);
                    }))
                    .capture_action(cx.listener(|s, _: &Search, window, cx| {
                        cx.stop_propagation();
                        s.set_find_open(true, window, cx);
                    }))
            })
            .overflow_hidden()
            .when(self.vim_mode_enabled && !reviewing, |body| {
                if self.vim_insert_mode {
                    // Let editor popups handle Escape before leaving insert mode.
                    body.on_action(cx.listener(|s, _: &Escape, _, cx| {
                        s.vim_insert_mode = false;
                        cx.notify();
                    }))
                } else {
                    body.capture_key_down(cx.listener(move |s, event, w, cx| {
                        s.vim_key(&vim_editor, event, w, cx);
                    }))
                }
            })
            .child(
                Editor::new(diff.as_ref().unwrap_or(&editor))
                    .when(tight, |e| e.small())
                    .readonly(reviewing)
                    .h(relative(1.))
                    .aria_label(if reviewing {
                        tr("SQL 修改建议")
                    } else {
                        tr("SQL 编辑器")
                    })
                    .bordered(false)
                    .appearance(false)
                    .when(self.editor_font_family != "monospace", |editor| {
                        editor.font_family(self.editor_font_family.clone())
                    })
                    .text_size(px(self.editor_font_size as f32))
                    .line_height(relative(EDITOR_LINE_HEIGHT)),
            )
            .on_key_up(cx.listener(|s, _: &KeyUpEvent, _, cx| {
                s.update_bracket_highlight(cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _: &MouseUpEvent, _, cx| {
                    s.update_bracket_highlight(cx);
                }),
            )
    }

    fn vim_key(
        &mut self,
        input: &Entity<EditorState>,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw_key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let shifted_command = modifiers.shift
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && !modifiers.function;
        let key = if shifted_command {
            event.keystroke.key_char.as_deref().unwrap_or(raw_key)
        } else {
            raw_key
        };
        if modifiers.modified() && !shifted_command {
            return;
        }
        let insert = matches!(key, "i" | "a" | "o" | "A" | "O" | "I");
        if insert || matches!(key, "h" | "l" | "j" | "k" | "0" | "$" | "x") {
            input.update(cx, |editor, cx| {
                Self::apply_vim_key(editor, key, window, cx)
            });
            if insert {
                self.vim_insert_mode = true;
                cx.notify();
            }
        }
        if key.len() == 1 || matches!(key, "enter" | "tab" | "escape") {
            cx.stop_propagation();
        }
    }

    fn apply_vim_key(
        editor: &mut EditorState,
        key: &str,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let position = editor.cursor_position();
        let line = position.line as usize;
        let column = position.character as usize;
        let text = editor.value().to_string();
        let lines = text
            .split('\n')
            .map(|line| line.trim_end_matches('\r'))
            .collect::<Vec<_>>();
        let line_count = lines.len();
        let line_units = |row: usize| lines.get(row).map_or(0, |line| line.encode_utf16().count());
        let line_end = line_units(line).saturating_sub(1);
        let next = match key {
            "h" => Some((line, column.saturating_sub(1))),
            "l" => Some((line, (column + 1).min(line_end))),
            "j" => Some(((line + 1).min(line_count.saturating_sub(1)), column)),
            "k" => Some((line.saturating_sub(1), column)),
            "0" => Some((line, 0)),
            "$" => Some((line, line_end)),
            _ => None,
        };
        if let Some((row, col)) = next {
            let row_chars = line_units(row).saturating_sub(1);
            editor.set_cursor_position(
                Position {
                    line: row as u32,
                    character: col.min(row_chars) as u32,
                },
                window,
                cx,
            );
        } else if matches!(key, "i" | "a" | "o" | "A" | "O" | "I") {
            let row_chars = line_units(line);
            match key {
                "a" => editor.set_cursor_position(
                    Position::new(line as u32, (column + 1).min(row_chars) as u32),
                    window,
                    cx,
                ),
                "A" => editor.set_cursor_position(
                    Position::new(line as u32, row_chars as u32),
                    window,
                    cx,
                ),
                "o" => {
                    editor.set_cursor_position(
                        Position::new(line as u32, row_chars as u32),
                        window,
                        cx,
                    );
                    editor.insert("\n", window, cx);
                }
                "O" => {
                    editor.set_cursor_position(Position::new(line as u32, 0), window, cx);
                    editor.insert("\n", window, cx);
                    editor.set_cursor_position(Position::new(line as u32, 0), window, cx);
                }
                "I" => editor.set_cursor_position(Position::new(line as u32, 0), window, cx),
                _ => {}
            }
        } else if key == "x" {
            let cursor = editor.cursor();
            if let Some(ch) = text.get(cursor..).and_then(|tail| tail.chars().next()) {
                editor.replace_ranges(
                    [(cursor..cursor.saturating_add(ch.len_utf8()), "")],
                    window,
                    cx,
                );
                editor.set_cursor_position(position, window, cx);
            }
        }
    }
}

use gpui_kit::component::Side;

use super::*;
use crate::{
    db::explain::can_profile,
    i18n::{tf, tr},
    studio::assistant::inline::Task,
};

impl Workspace {
    fn toggle_find(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.find_replace_open = !self.find_replace_open;
        if self.find_replace_open {
            w.focus(self.fields.find.read(cx).presentation().focus_handle(), cx);
        } else if let Some(input) = &self.input {
            w.focus(input.read(cx).presentation().focus_handle(), cx);
        }
        cx.notify();
    }
    fn render_find_replace_dock(&self, cx: &mut Context<Self>) -> Div {
        row()
            .h(px(44.))
            .flex_shrink_0()
            .gap_1()
            .px_3()
            .bg(panel())
            .border_b_1()
            .border_color(line())
            .child(
                div()
                    .flex_1()
                    .child(text_field(&self.fields.find).aria_label(tr("查找"))),
            )
            .child(
                icon_btn("case-sensitive", I::CaseSensitive, tr("区分大小写"))
                    .when(self.find_case_sensitive, |b| {
                        b.text_color(accent()).bg(selected())
                    })
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.find_case_sensitive = !s.find_case_sensitive;
                        cx.notify();
                    })),
            )
            .child(
                icon_btn("find-regex", I::Regex, tr("正则表达式"))
                    .when(self.find_regex, |b| b.text_color(accent()).bg(selected()))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.find_regex = !s.find_regex;
                        cx.notify();
                    })),
            )
            .child(
                icon_btn("find-next", I::ArrowDown, tr("下一处"))
                    .on_click(cx.listener(|s, _, w, cx| s.find_next(w, cx))),
            )
            .child(
                icon_btn("find-all", I::ListChecks, tr("选择所有匹配"))
                    .on_click(cx.listener(|s, _, w, cx| s.select_all_matches(w, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .child(text_field(&self.fields.replace).aria_label(tr("替换为"))),
            )
            .child(
                icon_btn("replace", I::Replace, tr("替换"))
                    .on_click(cx.listener(|s, _, w, cx| s.replace_current(w, cx))),
            )
            .child(
                icon_btn("replace-all", I::ReplaceAll, tr("全部替换"))
                    .on_click(cx.listener(|s, _, w, cx| s.replace_all(w, cx))),
            )
            .child(
                icon_btn("close-find", I::X, tr("关闭"))
                    .on_click(cx.listener(|s, _, w, cx| s.toggle_find(w, cx))),
            )
    }

    fn editor_bar(&self, tab: &QueryTab, width: f32, cx: &mut Context<Self>) -> Div {
        let owner = cx.entity();
        let vim = self.vim_mode_enabled;
        // The tab may be in a split beside a tab of another connection.
        let session = match tab.connection() {
            Some(id) => self.session_for(id),
            None => Some(&self.session),
        };
        let active = session.and_then(|session| session.active.as_ref());
        let controls = session.filter(|session| session.has_transaction_controls());
        let can_begin = controls.is_some_and(|session| !session.editor_transaction().is_open());
        let session_busy = self.grid_locked();
        let tools = active.is_some_and(|a| studio::Page::Query.supported(&a.config.kind));
        let explain = active.is_some_and(|a| {
            a.dialect()
                .engine()
                .explain()
                .is_some_and(|plan| a.config.kind == *a.dialect() || !plan.needs_driver())
        });
        let sql_editor = active.is_none_or(|a| a.config.kind.is_sql());
        let profile = active.is_some_and(|a| can_profile(a.dialect()));
        let extra = icon_btn("query-more", I::Ellipsis, tr("更多查询工具"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                // Every command has an icon, so the check mark of a switch goes on the other side.
                menu.check_side(Side::Right)
                    .item(item(
                        &owner,
                        tr("执行全部语句"),
                        I::FilePlay,
                        |s, w, cx| s.run_all_query(w, cx),
                    ))
                    .when(explain, |m| {
                        m.item(item(
                            &owner,
                            tr("执行并分析 · EXPLAIN ANALYZE"),
                            I::ChartNoAxesColumn,
                            |s, w, cx| s.run_explain(true, w, cx),
                        ))
                    })
                    .when(profile, |m| {
                        m.item(item(
                            &owner,
                            tr("剖析执行阶段 · SHOW PROFILE"),
                            I::Clock,
                            |s, w, cx| s.run_profile(w, cx),
                        ))
                    })
                    .when(tools, |menu| {
                        menu.item(item(
                            &owner,
                            tr("跳转到声明"),
                            I::ArrowRight,
                            |s, w, cx| s.select_usages(true, w, cx),
                        ))
                        .item(item(
                            &owner,
                            tr("选择全部引用"),
                            I::ListChecks,
                            |s, w, cx| s.select_usages(false, w, cx),
                        ))
                        .item(item(&owner, tr("重构 SQL…"), I::Braces, |s, w, cx| {
                            s.show_tool(studio::Page::Refactor, None, w, cx)
                        }))
                        .item(item(
                            &owner,
                            tr("可视化查询生成器"),
                            I::Workflow,
                            |s, w, cx| s.show_tool(studio::Page::Query, None, w, cx),
                        ))
                        .item(item(
                            &owner,
                            tr("新建参数查询"),
                            I::Braces,
                            |s, w, cx| {
                                let sql = if s
                                    .session
                                    .active
                                    .as_ref()
                                    .is_some_and(|a| a.config.is_demo)
                                {
                                    tr("-- 运行时填写参数。同名参数只需填写一次。\nSELECT id, \
                                        amount, status, ordered_at\nFROM orders\nWHERE status = \
                                        :status AND amount >= :minimum\nORDER BY ordered_at DESC;")
                                } else {
                                    tr("-- 使用 :参数名 \
                                        引用值，点击运行时选择类型并填写。\nSELECT :value AS \
                                        example_value;")
                                };
                                s.open_sql_copy(sql, w, cx)
                            },
                        ))
                    })
                    .when(can_begin && width <= 760., |m| {
                        m.item(
                            item(&owner, tr("开启事务"), I::GitBranch, |s, _, cx| {
                                s.transaction_action(TransactionAction::Begin, cx)
                            })
                            .disabled(session_busy),
                        )
                    })
                    .separator()
                    .item(item(
                        &owner,
                        tr("打开 SQL 脚本…"),
                        I::FolderOpen,
                        |s, w, cx| s.open_script(w, cx),
                    ))
                    .item(item(
                        &owner,
                        tr("另存 SQL 脚本…"),
                        I::Save,
                        |s, _, cx| s.save_script_as(cx),
                    ))
                    .separator()
                    .when(sql_editor, |menu| {
                        menu.item(item(
                            &owner,
                            tr("格式化 · 紧凑"),
                            I::Wand,
                            |s, w, cx| {
                                s.format_with_profile(
                                    crate::db::sql_splitter::FormatProfile::compact(),
                                    w,
                                    cx,
                                )
                            },
                        ))
                        .item(item(
                            &owner,
                            tr("格式化 · 展开（前置逗号）"),
                            I::Wand,
                            |s, w, cx| {
                                s.format_with_profile(
                                    crate::db::sql_splitter::FormatProfile::expanded(),
                                    w,
                                    cx,
                                )
                            },
                        ))
                        .item(item(
                            &owner,
                            tr("压缩 SQL 选区或全文"),
                            I::FileCode,
                            |s, w, cx| s.reformat(true, w, cx),
                        ))
                    })
                    .item(item(
                        &owner,
                        tr("定位配对括号"),
                        I::Braces,
                        |s, _, cx| s.highlight_matching_bracket(cx),
                    ))
                    .when(sql_editor, |m| {
                        m.item(item(
                            &owner,
                            tr("用 AI 解释语句"),
                            I::Sparkles,
                            |s, w, cx| s.ai_task(Task::Explain, w, cx),
                        ))
                    })
                    .item(
                        item(&owner, tr("Vim 模式"), I::Keyboard, |s, _, cx| {
                            s.vim_mode_enabled = !s.vim_mode_enabled;
                            s.vim_insert_mode = false;
                            if let Err(error) =
                                crate::config::settings::set_vim_mode_enabled(s.vim_mode_enabled)
                            {
                                *s.notice.lock() = tf!(
                                    "无法保存 Vim 设置 · {error}",
                                    "Could not save the Vim setting · {error}"
                                );
                            }
                            cx.notify();
                        })
                        .checked(vim),
                    )
                    .separator()
                    .item(item(
                        &owner,
                        tr("编辑器设置"),
                        I::SlidersHorizontal,
                        |s, w, cx| s.preferences(0, w, cx),
                    ))
            });
        let running = session.is_some_and(|session| session.is_running);
        let format = tool("format-sql", I::Wand, tr("格式化"))
            .tooltip(tr("格式化选区或全文"))
            .on_click(cx.listener(|s, _, w, cx| s.format_active_query(w, cx)));
        row()
            .w_full()
            .h(px(46.))
            .px_3()
            .gap_1()
            .overflow_hidden()
            .flex_shrink_0()
            .border_b_1()
            .border_color(hairline())
            .when(active.is_none(), |bar| {
                bar.child(self.connect_button(tab, cx)).when_some(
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
            .when(active.is_some() && !running, |bar| {
                bar.child(
                    action_btn("dock-sql-run-current", I::Play, tr("运行"))
                        .tooltip(tf!(
                            "执行选区或当前语句  {}",
                            "Run selection or current statement  {}",
                            self.shortcut_hint("execute_query", cx)
                        ))
                        .on_click(cx.listener(|s, _, w, cx| s.run_current_query(w, cx))),
                )
                .when(width > 640., |bar| {
                    bar.child(
                        tool("run-all", I::FilePlay, tr("运行全部"))
                            .tooltip(tf!(
                                "执行全部语句  {}",
                                "Run all statements  {}",
                                self.shortcut_hint("execute_all", cx)
                            ))
                            .on_click(cx.listener(|s, _, w, cx| s.run_all_query(w, cx))),
                    )
                })
            })
            .when(running, |bar| {
                bar.child(
                    Button::new("stop")
                        .danger()
                        .small()
                        .h(px(30.))
                        .px(px(11.))
                        .text_size(px(13.))
                        .icon(glyph(I::Square, 15.))
                        .label(tr("停止"))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.cancel_query();
                            cx.notify();
                        })),
                )
            })
            .when(width > 362., |bar| bar.child(separator()).child(format))
            .when(width > 495. && explain, |bar| {
                bar.child(
                    tool("explain", I::ListTree, tr("执行计划"))
                        .disabled(active.is_none() || running)
                        .on_click(cx.listener(|s, _, w, cx| s.run_explain(false, w, cx))),
                )
            })
            .when_some(controls.filter(|_| width > 760.), |bar, session| {
                if can_begin {
                    bar.child(
                        tool("begin-transaction", I::GitBranch, tr("开启事务"))
                            .disabled(session_busy)
                            .tooltip(tr("此连接的所有 SQL 标签页共用一个事务"))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.transaction_action(TransactionAction::Begin, cx)
                            })),
                    )
                } else {
                    bar.child(self.transaction_menu("editor-transaction", session, cx))
                }
            })
            .when(
                width > 430. && active.is_some_and(|a| a.config.kind.is_sql()),
                |bar| {
                    bar.child(
                        tool("edit-with-ai", I::Sparkles, "AI")
                            .tooltip(tf!(
                                "用 AI 编写或修改 SQL  {}",
                                "Write or change SQL with AI  {}",
                                self.shortcut_hint("edit_with_ai", cx)
                            ))
                            .on_click(cx.listener(|s, _, w, cx| s.edit_with_ai(w, cx))),
                    )
                },
            )
            .child(div().flex_1())
            .when(self.vim_mode_enabled, |bar| {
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
            .when(width > 480., |bar| {
                bar.child(self.connection_picker(tab, cx))
            })
            .child(
                icon_btn("editor-find", I::Search, tr("查找和替换"))
                    .when(self.find_replace_open, |b| {
                        b.bg(selected()).text_color(accent())
                    })
                    .on_click(cx.listener(|s, _, w, cx| s.toggle_find(w, cx))),
            )
            .child(extra)
    }

    /// Opens the connection of the tab, or lets the user choose one.
    fn connect_button(&self, tab: &QueryTab, cx: &Context<Self>) -> Button {
        let Some((index, config)) = tab.connection().and_then(|id| {
            self.configs
                .iter()
                .enumerate()
                .find(|(_, config)| config.id == id)
        }) else {
            return action_btn("connect-editor", I::Plug, tr("连接数据库"))
                .on_click(cx.listener(|s, _, w, cx| s.open_palette(true, w, cx)));
        };
        let connecting = self.is_opening(&config.id);
        let id = config.id.clone();
        action_btn(
            "connect-editor",
            I::Plug,
            tf!("连接 {}", "Connect to {}", config.name),
        )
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
    fn connection_picker(&self, tab: &QueryTab, cx: &Context<Self>) -> impl IntoElement + use<> {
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
        Button::new("editor-connection")
            .ghost()
            .small()
            .h(px(28.))
            .max_w(px(190.))
            .icon(glyph(I::Database, 14.).text_color(current.map_or_else(muted, connection_color)))
            .label(current.map_or_else(|| tr("选择连接").to_owned(), |config| config.name.clone()))
            .dropdown_caret(true)
            .tooltip(tr("此查询运行在哪个连接上"))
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

    pub(super) fn render_sql_console(
        &self,
        tab: &QueryTab,
        viewport_width: f32,
        viewport_height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let editor = tab.state.clone();
        let find_open = self.find_replace_open && self.input.as_ref() == Some(&editor);
        let height_limit = (viewport_height - if find_open { 197. } else { 153. }).clamp(85., 800.);
        let result_height = if self.result_panel_height > 0. {
            self.result_panel_height.clamp(85., height_limit)
        } else {
            (viewport_height * 0.58).clamp(70., 410.).min(height_limit)
        };
        let resize_drag = PanelHeightResizeDrag {
            initial_height: result_height,
            start_y: Arc::new(Mutex::new(None)),
            local_offset_y: Arc::new(Mutex::new(None)),
        };
        let resize_owner = cx.entity();
        let resize_handle = div()
            .id("sql-results-resize-handle")
            .h(px(5.))
            .w_full()
            .flex_shrink_0()
            .cursor_row_resize()
            .bg(panel())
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
                        .clamp(85., height_limit);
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
            );
        let results = self.render_results(tab, viewport_width, window, cx);
        let owner = cx.entity();
        column()
            .size_full()
            .bg(paper())
            .overflow_hidden()
            .child(self.editor_bar(tab, viewport_width, cx))
            .child(motion::reveal(
                ("find-replace", editor.entity_id()),
                find_open,
                self.render_find_replace_dock(cx),
                window,
                cx,
            ))
            .children(tab.ai.panel.clone())
            .child({
                let diff = tab
                    .ai
                    .panel
                    .as_ref()
                    .and_then(|panel| panel.read(cx).diff(cx));
                let reviewing = diff.is_some();
                let vim_owner = owner.clone();
                let bracket_owner = owner.clone();
                let bracket_mouse_owner = owner.clone();
                let vim_editor = editor.clone();
                let vim_enabled = self.vim_mode_enabled;
                let vim_insert = self.vim_insert_mode;
                div()
                    .flex_1()
                    .min_h_0()
                    .py_2()
                    .px_1()
                    .overflow_hidden()
                    .capture_key_down(
                        move |event: &KeyDownEvent, window: &mut Window, app: &mut App| {
                            if !vim_enabled || reviewing {
                                return;
                            }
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
                            let plain = !modifiers.modified() || shifted_command;
                            if vim_insert {
                                if key == "escape" {
                                    vim_owner.update(app, |workspace, cx| {
                                        workspace.vim_insert_mode = false;
                                        cx.notify();
                                    });
                                    app.stop_propagation();
                                }
                                return;
                            }
                            if !plain {
                                return;
                            }
                            let mut handled = true;
                            let mut enter_insert = false;
                            vim_editor.update(app, |editor, cx| {
                                let position = editor.cursor_position();
                                let line = position.line as usize;
                                let column = position.character as usize;
                                let text = editor.value().to_string();
                                let lines = text
                                    .split('\n')
                                    .map(|line| line.trim_end_matches('\r').to_owned())
                                    .collect::<Vec<_>>();
                                let line_count = lines.len();
                                let line_units = |row: usize| {
                                    lines[row.min(line_count - 1)].encode_utf16().count()
                                };
                                let line_end = line_units(line).saturating_sub(1);
                                let next = match key {
                                    "h" => Some((line, column.saturating_sub(1))),
                                    "l" => Some((line, (column + 1).min(line_end))),
                                    "j" => {
                                        Some(((line + 1).min(line_count.saturating_sub(1)), column))
                                    }
                                    "k" => Some((line.saturating_sub(1), column)),
                                    "0" => Some((line, 0)),
                                    "$" => Some((line, line_end)),
                                    _ => None,
                                };
                                if let Some((row, col)) = next {
                                    let row_chars = line_units(row).saturating_sub(1);
                                    editor.set_cursor_position(
                                        gpui_kit::component::input::Position {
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
                                            gpui_kit::component::input::Position::new(
                                                line as u32,
                                                (column + 1).min(row_chars) as u32,
                                            ),
                                            window,
                                            cx,
                                        ),
                                        "A" => editor.set_cursor_position(
                                            gpui_kit::component::input::Position::new(
                                                line as u32,
                                                row_chars as u32,
                                            ),
                                            window,
                                            cx,
                                        ),
                                        "o" => {
                                            editor.set_cursor_position(
                                                gpui_kit::component::input::Position::new(
                                                    line as u32,
                                                    row_chars as u32,
                                                ),
                                                window,
                                                cx,
                                            );
                                            editor.insert("\n", window, cx);
                                        }
                                        "O" => {
                                            editor.set_cursor_position(
                                                gpui_kit::component::input::Position::new(
                                                    line as u32,
                                                    0,
                                                ),
                                                window,
                                                cx,
                                            );
                                            editor.insert("\n", window, cx);
                                            editor.set_cursor_position(
                                                gpui_kit::component::input::Position::new(
                                                    line as u32,
                                                    0,
                                                ),
                                                window,
                                                cx,
                                            );
                                        }
                                        "I" => editor.set_cursor_position(
                                            gpui_kit::component::input::Position::new(
                                                line as u32,
                                                0,
                                            ),
                                            window,
                                            cx,
                                        ),
                                        _ => {}
                                    }
                                    enter_insert = true;
                                } else if key == "x" {
                                    let text = editor.value().to_string();
                                    let cursor = editor.cursor();
                                    if cursor < text.len() {
                                        let char_len = text[cursor..]
                                            .chars()
                                            .next()
                                            .map(char::len_utf8)
                                            .unwrap_or(0);
                                        if char_len > 0 {
                                            let mut updated = text;
                                            updated.replace_range(cursor..cursor + char_len, "");
                                            editor.replace_all(updated, window, cx);
                                            editor.set_cursor_position(
                                                gpui_kit::component::input::Position::new(
                                                    line as u32,
                                                    column as u32,
                                                ),
                                                window,
                                                cx,
                                            );
                                        }
                                    }
                                } else if key == "escape" {
                                    // Escape stays in normal mode.
                                } else if matches!(key, "up" | "down" | "left" | "right") {
                                    // Let the editor handle native arrow movement.
                                    handled = false;
                                } else {
                                    handled = key.len() == 1 || key == "enter" || key == "tab";
                                }
                            });
                            if enter_insert {
                                vim_owner.update(app, |workspace, cx| {
                                    workspace.vim_insert_mode = true;
                                    cx.notify();
                                });
                            }
                            if handled {
                                app.stop_propagation();
                            }
                        },
                    )
                    .child(
                        Editor::new(diff.as_ref().unwrap_or(&editor))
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
                            .line_height(relative(1.6)),
                    )
                    .on_key_up(move |_: &KeyUpEvent, _: &mut Window, app: &mut App| {
                        bracket_owner.update(app, |workspace, cx| {
                            workspace.update_bracket_highlight(cx);
                        });
                    })
                    .on_mouse_up(
                        MouseButton::Left,
                        move |_: &MouseUpEvent, _: &mut Window, app: &mut App| {
                            bracket_mouse_owner.update(app, |workspace, cx| {
                                workspace.update_bracket_highlight(cx);
                            });
                        },
                    )
            })
            .child(resize_handle)
            .child(
                div()
                    .h(px(result_height))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .child(results),
            )
    }
}

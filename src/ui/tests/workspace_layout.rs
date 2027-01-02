//! Interactions between the window controls, the dock tree, and real SQLite results.
use std::time::Duration;

use anyhow::Context as _;
use gpui_kit::{
    AppContext as _, EntityId, InputEvent as _, Modifiers, Role, ScrollDelta, ScrollEvent,
    TestAppContext, Window,
    component::dock::{DockPlacement, PaneRef, PanelId},
    point, px, size,
    test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _},
};
use rusqlite::Connection;

use super::{App, click_position, with_cities};
use crate::ui::Direction;

#[gpui_kit::test]
async fn test_should_raise_one_settings_window_without_losing_the_current_page(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-add", cx)?;
        app.act(cx, |w, cx| w.input("临时模型", cx))?;
        let host = app
            .workspace
            .read_with(cx, |s, _| s.settings_ui.window())
            .context("settings")?;
        cx.update_window(app.window, |_, w, cx| {
            w.render_frame(cx);
            assert!(!app.workspace.read(cx).has_overlay());
            assert!(w.try_find("settings-window").is_none());
            assert!(w.find("preferences").visible());
            w.click("preferences", cx);
        })?;
        cx.run_until_parked();
        assert_eq!(
            app.workspace.read_with(cx, |s, _| s.settings_ui.window()),
            Some(host)
        );
        app.wait_for("临时模型", cx)?;
        app.keys(&["secondary-w"], cx)?;
        assert!(app.workspace.read_with(cx, |s, _| !s.settings_ui.is_open()));
        app.click("preferences", cx)?;
        let reopened = app
            .workspace
            .read_with(cx, |s, _| s.settings_ui.window())
            .context("reopened settings")?;
        assert_ne!(host, reopened);
        app.wait_for("动态效果", cx)?;
        app.keys(&["escape"], cx)?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_align_setting_controls_and_start_each_page_at_the_top(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        let settings = app
            .workspace
            .read_with(cx, |s, _| s.settings_ui.window())
            .context("settings")?;
        for (width, height) in [(900., 750.), (760., 460.)] {
            cx.simulate_window_resize(settings, size(px(width), px(height)));
            app.act(cx, |w, _| {
                let search = w.find("settings-search").bounds();
                assert_eq!(search.left(), px(10.));
                assert_eq!(search.size.height, px(28.));
                let edge = w.find("edit-settings-file").bounds().right();
                assert_eq!(edge, px(width - 32.));
                for id in ["pref-theme", "pref-motion", "pref-language"] {
                    let field = w.find(id);
                    assert!(field.visible(), "{id}");
                    assert_eq!(field.bounds().right(), edge, "{id}");
                }
            })?;
        }
        app.act(cx, |w, cx| {
            let position = w.find("pref-motion").bounds().center();
            w.pointer_move(position, None, cx);
            let scroll = ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.), px(-700.))),
                ..Default::default()
            };
            w.dispatch_event(scroll.to_platform_input(), cx);
        })?;
        app.wait("last SQL formatting option", cx, |w, _| {
            w.find("pref-formatter-indent").visible() && !w.find("pref-theme").visible()
        })?;
        app.click("settings-page-shortcuts", cx)?;
        app.wait("first shortcut", cx, |w, _| {
            w.find("record-shortcut-command_palette").visible()
        })?;
        app.click("record-shortcut-command_palette", cx)?;
        app.keys(&["secondary-,"], cx)?;
        app.wait_for("快捷键冲突", cx)?;
        app.act(cx, |w, _| {
            let error = w.find("shortcut-error").bounds();
            let save = w.find("save-bindings").bounds();
            assert!(error.bottom() <= save.top());
            assert_eq!(error.right(), save.right());
        })?;
        app.click("settings-search", cx)?;
        app.act(cx, |w, cx| {
            assert!(app.workspace.read(cx).shortcut_capture.is_none());
            w.input("row height", cx);
        })?;
        app.wait_for("表格行高 紧凑", cx)?;
        app.keys(&["secondary-shift-e"], cx)?;
        app.act(cx, |w, cx| {
            let search = app.workspace.read(cx).fields.settings_search.read(cx);
            assert!(!search.presentation().focus_handle().is_focused(w));
        })?;
        app.keys(&["escape"], cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_restore_settings_focus_after_editing_a_font(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("choose-font", cx)?;
        app.point_at("输入字体名称…", cx, click_position)?;
        app.act(cx, |w, cx| {
            w.press("secondary-a", cx);
            w.input("TabulaMissingFont", cx);
            w.press("enter", cx);
        })?;
        app.act(cx, |w, cx| {
            assert!(w.find("apply-font").visible());
            assert!(
                app.workspace
                    .read(cx)
                    .fields
                    .font_family
                    .read(cx)
                    .presentation()
                    .focus_handle()
                    .is_focused(w)
            );
            w.press("secondary-a", cx);
            w.input("monospace", cx);
            w.press("enter", cx);
        })?;
        app.wait("font menu regains focus", cx, |w, _| {
            w.try_find("choose-font")
                .is_some_and(|b| b.focused() == Some(true))
        })?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("theme", cx))?;
        app.act(cx, |w, _| {
            assert!(w.find("pref-theme").visible());
            assert!(w.try_find("choose-font").is_none());
        })?;
        app.keys(&["escape"], cx)?;
        assert!(app.workspace.read_with(cx, |s, _| !s.settings_ui.is_open()));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_only_cancel_a_font_edit_when_the_font_field_has_focus(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("choose-font", cx)?;
        app.point_at("输入字体名称…", cx, click_position)?;
        app.keys(&["escape"], cx)?;
        app.wait("cancelled font edit", cx, |w, _| {
            w.try_find("choose-font")
                .is_some_and(|b| b.focused() == Some(true))
        })?;

        app.click("choose-font", cx)?;
        app.point_at("输入字体名称…", cx, click_position)?;
        app.act(cx, |w, cx| {
            w.press("secondary-a", cx);
            w.input("TabulaMissingFont", cx);
            w.press("enter", cx);
        })?;
        app.wait_for("未找到该字体", cx)?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("shortcut", cx))?;
        app.act(cx, |w, _| {
            assert!(w.find("record-shortcut-command_palette").visible());
            assert!(w.try_find("shortcut-error").is_none());
            assert!(w.try_find("apply-font").is_none());
        })?;
        app.click("settings-search-clear", cx)?;
        app.wait_for("未找到该字体", cx)?;
        app.act(cx, |w, cx| {
            assert_eq!(
                app.workspace.read(cx).fields.font_family.read(cx).value(),
                "TabulaMissingFont"
            );
            w.input("theme", cx);
        })?;
        app.act(cx, |w, _| {
            assert!(w.find("pref-theme").visible());
            assert!(w.try_find("apply-font").is_none());
        })?;
        app.keys(&["escape"], cx)?;
        assert!(app.workspace.read_with(cx, |s, _| !s.settings_ui.is_open()));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_navigate_visible_settings_with_the_keyboard(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.act(cx, |w, cx| w.input("motion", cx))?;
        app.act(cx, |w, _| {
            assert!(w.find("pref-motion").visible());
            assert!(w.try_find("pref-theme").is_none());
        })?;
        app.click("settings-search-clear", cx)?;
        app.keys(&["down", "right", "down"], cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("settings-sub-appearance").focused(), Some(true));
        })?;
        app.keys(&["left", "left"], cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("settings-page-display").focused(), Some(true));
            assert!(w.try_find("settings-sub-appearance").is_none());
        })?;
        app.keys(&["down", "enter"], cx)?;
        app.wait("key bindings page", cx, |w, _| {
            w.try_find("record-shortcut-command_palette").is_some()
        })?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("vim", cx))?;
        app.keys(&["down", "down", "enter"], cx)?;
        app.act(cx, |w, _| {
            assert!(w.find("pref-vim-mode").visible());
            assert!(w.try_find("pref-theme").is_none());
        })?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("motion", cx))?;
        app.click("pref-motion", cx)?;
        app.keys(&["escape"], cx)?;
        assert!(app.workspace.read_with(cx, |s, _| s.settings_ui.is_open()));
        app.keys(&["escape"], cx)?;
        assert!(app.workspace.read_with(cx, |s, _| !s.settings_ui.is_open()));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_show_the_settings_that_match_the_filtered_navigation(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        let settings = app
            .workspace
            .read_with(cx, |s, _| s.settings_ui.window())
            .context("settings window")?;
        assert_ne!(settings, app.window);
        cx.simulate_window_resize(settings, size(px(900.), px(600.)));
        app.click("settings-chevron-display", cx)?;
        app.click("settings-sub-editor", cx)?;
        app.wait_for("SQL 编辑器字体", cx)?;
        assert!(app.act(cx, |w, cx| {
            app.workspace
                .read(cx)
                .settings_ui
                .root_focus
                .contains_focused(w, cx)
        })?);
        app.click("settings-toggle-focus", cx)?;
        for (query, destination, control) in [
            ("appearance", "settings-sub-appearance", "动态效果 跟随系统"),
            ("表格行高", "settings-sub-editor", "表格行高 紧凑"),
            ("permission", "ai-plugins-show", "Agent 权限"),
            ("OpenAI", "ai-providers-show", "添加模型"),
        ] {
            app.act(cx, |w, cx| {
                w.press("secondary-a", cx);
                w.input(query, cx);
            })?;
            app.wait(destination, cx, |w, _| {
                w.try_find(destination).is_some_and(|item| item.visible())
            })?;
            app.wait_for(control, cx)?;
        }
        app.act(cx, |w, cx| {
            w.press("secondary-a", cx);
            w.input("no-matching-section", cx);
        })?;
        app.click("settings-empty-clear", cx)?;
        app.wait_for("SQL 编辑器字体", cx)?;
        app.act(cx, |w, _| {
            assert!(
                w.try_find("pref-theme").is_none(),
                "the editor subsection stays selected"
            );
        })?;
        assert!(app.act(cx, |w, cx| {
            app.workspace
                .read(cx)
                .fields
                .settings_search
                .read(cx)
                .presentation()
                .focus_handle()
                .is_focused(w)
        })?);
        app.click("settings-page-display", cx)?;
        app.wait_for("动态效果 跟随系统", cx)?;
        app.act(cx, |w, cx| w.press("escape", cx))?;
        app.workspace
            .read_with(cx, |s, _| assert!(!s.settings_ui.is_open()));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_the_selected_command_visible_and_its_identity_when_filtered(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.click("palette-toggle", cx)?;
        let connection = app.act(cx, |w, cx| {
            let options = w.find_all_by_role(Role::ListBoxOption);
            let entry = options
                .iter()
                .find(|row| row.label() == Some("新建连接"))
                .context("new connection command missing")?;
            assert_eq!(entry.selected(), Some(false));
            w.press("up", cx);
            anyhow::Ok(entry.path().to_vec())
        })??;
        app.wait("keyboard wrap reveals the last command", cx, |w, _| {
            let list = w.find("command-list").bounds();
            w.find_all_by_role(Role::ListBoxOption)
                .last()
                .is_some_and(|row| {
                    row.selected() == Some(true) && list.contains(&row.bounds().center())
                })
        })?;
        app.act(cx, |w, cx| w.input("new connection", cx))?;
        app.wait("the same command moves to the top", cx, |w, _| {
            w.find_all_by_role(Role::ListBoxOption)
                .first()
                .is_some_and(|row| {
                    row.path() == connection && row.visible() && row.selected() == Some(true)
                })
        })?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        app.wait("new connection form opens", cx, |w, _| {
            w.try_find("connection-page-general")
                .is_some_and(|tab| tab.visible())
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_focus_on_connection_tabs_when_the_name_field_disappears(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.click("new-connection", cx)?;
        let tabs = [
            "connection-page-general",
            "connection-page-ssh",
            "connection-page-tls",
            "connection-page-tunnel",
            "connection-page-advanced",
            "connection-page-agent",
        ];
        app.act(cx, |w, _| {
            let first = w.find(tabs[0]).bounds();
            let mut edge = first.left();
            for id in tabs {
                let tab = w.find(id);
                assert!(tab.visible(), "{id}");
                assert_eq!(tab.bounds().top(), first.top(), "{id}");
                assert!(tab.bounds().left() >= edge, "{id}");
                edge = tab.bounds().right();
            }
            assert!(edge < w.viewport_size().width);
        })?;
        app.click("connection-page-ssh", cx)?;
        app.act(cx, |w, cx| {
            let tab = w.find("connection-page-ssh");
            assert_eq!(tab.focused(), Some(true));
            assert_eq!(tab.selected(), Some(true));
            w.press("right", cx);
        })?;
        app.act(cx, |w, cx| {
            let tab = w.find("connection-page-tls");
            assert_eq!(tab.focused(), Some(true));
            assert_eq!(tab.selected(), Some(false));
            w.press("enter", cx);
        })?;
        app.act(cx, |w, cx| {
            assert_eq!(w.find("connection-page-tls").selected(), Some(true));
            w.press("escape", cx);
        })?;
        app.act(cx, |w, cx| {
            let workspace = app.workspace.read(cx);
            assert!(!workspace.has_overlay());
            let editor = workspace.input.as_ref().context("no editor")?;
            assert!(editor.read(cx).presentation().focus_handle().is_focused(w));
            anyhow::Ok(())
        })?
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_connection_tabs_in_place_when_settings_change(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.click("new-connection", cx)?;
        app.click("connection-page-ssh", cx)?;
        let tabs = [
            "connection-page-general",
            "connection-page-ssh",
            "connection-page-tls",
            "connection-page-tunnel",
            "connection-page-advanced",
            "connection-page-agent",
        ];
        let positions = |w: &Window| tabs.map(|id| w.find(id).bounds());
        let initial = app.act(cx, |w, _| positions(w))?;
        app.click("ssh-enabled", cx)?;
        app.act(cx, |w, _| {
            assert_eq!(positions(w), initial, "enabling SSH moved the tab strip");
            assert_eq!(
                w.find("connection-page-ssh").label(),
                Some("SSH 隧道 · 已启用")
            );
        })?;
        app.click("connection-page-tls", cx)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |ws, cx| {
                ws.connection_ssl_mode = 3;
                cx.notify();
            });
        })?;
        app.act(cx, |w, cx| {
            assert_eq!(
                positions(w),
                initial,
                "switching to TLS moved the tab strip"
            );
            assert_eq!(
                w.find("connection-page-tls").label(),
                Some("SSL / TLS · 完整校验")
            );
            w.press("escape", cx);
        })?;
        app.workspace
            .read_with(cx, |s, _| assert!(!s.has_overlay()));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_status_controls_reachable_beside_a_long_notice(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1", cx)?;
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        let detail = format!("连接错误\n{}", "示例错误消息 ".repeat(80));
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                *s.notice.lock() = detail.clone();
                cx.notify();
            });
        })?;
        app.act(cx, |w, _| {
            let bar = w.find("workspace-status").bounds();
            let mut edge = bar.left();
            for id in [
                "left-dock",
                "history-dock",
                "palette-toggle",
                "status-detail",
                "editor-position",
                "toggle-safe",
                "toggle-readonly",
                "workspace-layout",
                "preferences",
                "bottom-dock",
                "right-dock",
                "workspace-agent",
            ] {
                let button = w.find(id);
                let bounds = button.bounds();
                assert!(button.visible(), "{id} is clipped");
                assert!(
                    bounds.left() >= edge && bounds.right() <= bar.right(),
                    "{id}: {bounds:?}"
                );
                assert!(bounds.size.width >= px(20.), "{id}: {bounds:?}");
                edge = bounds.right();
            }
        })?;
        app.click("status-detail", cx)?;
        app.click("copy-status", cx)?;
        app.act(cx, |w, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|v| v.text()),
                Some(detail)
            );
            w.press("escape", cx);
        })?;
        app.act(cx, |w, cx| {
            assert_eq!(w.find("status-detail").focused(), Some(true));
            w.press("enter", cx);
        })?;
        app.click("dismiss-status", cx)?;
        app.click("editor-position", cx)?;
        app.workspace.read_with(cx, |s, _| assert!(s.palette_open));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_fit_document_titles_and_message_tabs_in_a_narrow_split(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT id, name FROM city", cx)?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| {
                let editor = s.query_tabs[s.active_tab_index].state.entity_id();
                s.close_tabs_except(Some(editor), w, cx);
            });
        })?;
        app.click("dock-sql-run-current", cx)?;
        app.wait("three rows", cx, |_, cx| {
            super::names(app.workspace.read(cx)).len() == 3
        })?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("split-query", cx)?;
        let titles = app.act(cx, |w, cx| {
            app.workspace
                .read(cx)
                .query_tabs
                .iter()
                .map(|tab| {
                    let id = tab.state.entity_id();
                    (id, w.find(("tab-title", id)).bounds().size.width)
                })
                .collect::<Vec<_>>()
        })?;
        assert_eq!(titles.len(), 2);
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.act(cx, |w, _| {
            for (id, natural) in titles {
                let title = w.find(("tab-title", id));
                assert!(natural > px(0.) && title.visible());
                assert_eq!(title.bounds().size.width, natural);
            }
            let results = w.find_by_label("结果");
            let messages = w.find_by_label("消息");
            assert!(results.visible() && messages.visible());
            assert!(results.bounds().right() <= messages.bounds().left());
            assert!(messages.bounds().right() <= w.find("result-more").bounds().left());
        })?;
        app.point_at("消息", cx, click_position)?;
        app.workspace.read_with(cx, |s, _| assert!(s.show_messages));
        app.point_at("结果", cx, click_position)?;
        app.workspace
            .read_with(cx, |s, _| assert!(!s.show_messages));
        app.click("result-more", cx)?;
        app.point_at("固定当前结果", cx, click_position)?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.query_tabs[s.active_tab_index].presentation.pins.len(), 1);
        });
        app.act(cx, |w, _| {
            assert_ne!(w.find_by_label("结果").selected(), Some(true));
            assert!(w.find("pins").visible());
        })?;
        app.point_at("结果", cx, click_position)?;
        app.workspace
            .read_with(cx, |s, _| assert_eq!(s.selected_result, 0));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_copy_the_error_from_a_narrow_query(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT * FROM missing_in_this_pane", cx)?;
        let editor = app.workspace.read_with(cx, |s, _| {
            s.query_tabs[s.active_tab_index].state.entity_id()
        });
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("split-query", cx)?;
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        let pane = ("document-pane", editor);
        app.act(cx, |w, cx| w.within(pane).click("dock-sql-run-current", cx))?;
        app.wait("database error in the left split", cx, |w, _| {
            w.within(pane)
                .try_find("copy-message")
                .is_some_and(|button| button.visible())
        })?;
        app.act(cx, |w, cx| {
            let frame = w.find(pane).bounds();
            let button = w.within(pane).find("copy-message").bounds();
            assert!(button.left() >= frame.left() && button.right() <= frame.right());
            w.within(pane).click("copy-message", cx);
            let clipboard = cx.read_from_clipboard().and_then(|item| item.text());
            assert!(
                clipboard.is_some_and(|msg| msg.contains("no such table: missing_in_this_pane"))
            );
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_replace_only_in_the_chosen_split_and_return_focus(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT name, name FROM city", cx)?;
        let source = app
            .workspace
            .read_with(cx, |s, _| s.query_tabs[s.active_tab_index].state.clone());
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("split-query", cx)?;
        app.act(cx, |w, cx| {
            w.input("SELECT name FROM city", cx);
            w.press("escape", cx);
        })?;
        let other = app
            .workspace
            .read_with(cx, |s, _| s.query_tabs[s.active_tab_index].state.clone());
        let pane = ("document-pane", source.entity_id());
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.act(cx, |w, cx| w.within(pane).click("editor-find", cx))?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.wait("the search field", cx, |w, _| {
            w.try_find("find-next").is_some_and(|e| e.visible())
        })?;
        app.act(cx, |w, cx| {
            let bounds = w.find(pane).bounds();
            for id in [
                "case-sensitive",
                "find-regex",
                "find-word",
                "find-previous",
                "find-next",
                "find-all",
                "replace",
                "replace-all",
                "close-find",
            ] {
                let action = w.find(id);
                let rect = action.bounds();
                assert!(
                    action.visible()
                        && rect.left() >= bounds.left()
                        && rect.right() <= bounds.right(),
                    "{id} {rect:?} in {bounds:?}"
                );
            }
            let search = w.within(pane).find_by_label("查找");
            let replacement = w.within(pane).find_by_label("替换为");
            assert!(
                search.bounds().size.width >= px(90.) && replacement.bounds().size.width >= px(70.)
            );
            w.input("name", cx);
            click_position(w, replacement.bounds().center(), cx);
            w.input("id", cx);
        })?;
        // Changing the active pane must not move a pending replacement.
        let other_pane = ("document-pane", other.entity_id());
        app.act(cx, |w, cx| {
            let other_editor = w.within(other_pane).find_by_label("SQL 编辑器").bounds();
            click_position(w, other_editor.center(), cx);
        })?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.act(cx, |w, cx| {
            assert_eq!(app.workspace.read(cx).input.as_ref(), Some(&other));
            assert!(w.within(other_pane).try_find("replace-all").is_none());
            assert!(w.within(pane).find("replace-all").visible());
        })?;
        app.click("replace-all", cx)?;
        app.act(cx, |w, cx| {
            assert_eq!(
                source.read(cx).value().to_string(),
                "SELECT id, id FROM city"
            );
            assert_eq!(other.read(cx).value().to_string(), "SELECT name FROM city");
            let search = w.within(pane).find_by_label("查找").bounds();
            click_position(w, search.center(), cx);
            w.press("escape", cx);
            assert!(source.read(cx).presentation().focus_handle().is_focused(w));
            assert!(app.workspace.read(cx).find_editor.is_none());
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_the_current_query_visible_when_the_inspector_narrows_three_tabs(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.open_demo(cx)?;
        let original = app.workspace.read_with(cx, |s, _| {
            s.query_tabs[s.active_tab_index].state.entity_id()
        });
        app.act(cx, |w, cx| {
            app.workspace
                .update(cx, |s, cx| s.close_tabs_except(Some(original), w, cx));
        })?;
        app.open_table("customers", cx)?;
        app.write_query("SELECT name FROM customers", cx)?;
        let current = app.workspace.read_with(cx, |s, _| {
            s.query_tabs[s.active_tab_index].state.entity_id()
        });
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        assert_tab_in_view(app, current, cx)?;
        app.act(cx, |w, cx| w.click(("close-editor", current), cx))?;
        app.workspace
            .read_with(cx, |s, _| assert!(s.tab_index(current).is_none()));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_short_tab_titles_in_view_when_a_third_tab_opens_in_a_narrow_pane(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.open_demo(cx)?;
        let original = app.workspace.read_with(cx, |s, _| {
            s.query_tabs[s.active_tab_index].state.entity_id()
        });
        app.act(cx, |w, cx| {
            app.workspace
                .update(cx, |s, cx| s.close_tabs_except(Some(original), w, cx));
        })?;
        app.open_table("orders", cx)?;
        let preview = app.workspace.read_with(cx, |s, _| {
            s.query_tabs[s.active_tab_index].state.entity_id()
        });
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.click("workspace-new-query", cx)?;
        let current = app.workspace.read_with(cx, |s, _| {
            s.query_tabs[s.active_tab_index].state.entity_id()
        });
        for _ in 0..4 {
            cx.executor().advance_clock(Duration::from_millis(100));
            app.act(cx, |_, _| ())?;
        }
        assert_tab_in_view(app, current, cx)?;
        app.act(cx, |w, cx| {
            let pane = w.find(("document-pane", current)).bounds();
            let end = w.find("workspace-new-query").bounds().left();
            for id in [original, preview, current] {
                let title = w.find(("tab-title", id));
                assert!(
                    title.visible()
                        && title.bounds().left() >= pane.left()
                        && title.bounds().right() <= end,
                    "tab {id:?} title {:?} outside {:?}..{end:?}",
                    title.bounds(),
                    pane.left(),
                );
            }
            w.click(("tab-title", original), cx);
        })?;
        let target = app.act(cx, |w, cx| {
            let center = w.find(("tab-title", preview)).bounds().center();
            click_position(w, center, cx);
            center
        })?;
        assert_tab_in_view(app, preview, cx)?;
        app.act(cx, |w, cx| {
            assert!(
                w.find(("tab-title", preview)).bounds().contains(&target),
                "activating the preview must not put Close under a second click"
            );
            w.double_click(("tab-title", preview), cx);
        })?;
        app.workspace.read_with(cx, |s, _| {
            let tab = &s.query_tabs[s.active_tab_index];
            assert_eq!(tab.state.entity_id(), preview);
            assert!(!tab.presentation.preview);
        });
        app.act(cx, |w, cx| w.click(("tab-title", current), cx))?;
        assert_tab_in_view(app, current, cx)?;
        app.act(cx, |w, cx| w.click(("close-editor", current), cx))?;
        app.workspace
            .read_with(cx, |s, _| assert!(s.tab_index(current).is_none()));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reveal_the_previous_pane_selection_after_splitting_a_full_strip(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        cx.simulate_window_resize(app.window, size(px(1440.), px(900.)));
        for i in 1..=4 {
            app.write_query(&format!("SELECT {i}"), cx)?;
        }
        let (editor, title) = app.workspace.read_with(cx, |s, _| {
            let tab = &s.query_tabs[s.active_tab_index];
            (tab.state.entity_id(), tab.title.clone())
        });
        app.click("split-query", cx)?;
        let selected = app.selected_title(cx);
        assert_ne!(selected, title);
        assert!(displayed(app, cx).contains(&title));
        assert_tab_in_view(app, editor, cx)?;
        // An ordinary redraw must respect a user scrolling back to earlier
        // documents. A subsequent resize reveals the selection again.
        let before = app.act(cx, |w, cx| {
            let position = w.find(("tab-title", editor)).bounds().center();
            w.pointer_move(position, None, cx);
            let event = ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(260.), px(0.))),
                ..Default::default()
            };
            w.dispatch_event(event.to_platform_input(), cx);
            position.x
        })?;
        app.act(cx, |_, cx| app.workspace.update(cx, |_, cx| cx.notify()))?;
        app.act(cx, |w, _| {
            let after = w.find(("tab-title", editor)).bounds().center();
            assert!(after.x > before);
        })?;
        cx.simulate_window_resize(app.window, size(px(1320.), px(860.)));
        assert_tab_in_view(app, editor, cx)?;
        assert_eq!(app.selected_title(cx), selected);
        Ok(())
    })
    .await;
}

fn assert_tab_in_view(app: &App, current: EntityId, cx: &mut TestAppContext) -> anyhow::Result<()> {
    for _ in 0..4 {
        cx.executor().advance_clock(Duration::from_millis(100));
        app.act(cx, |_, _| ())?;
    }
    app.act(cx, |w, _| {
        let pane = w.find(("document-pane", current)).bounds();
        let mut end = pane.right();
        for id in ["more", "workspace-new-query"] {
            for control in w.find_all(id) {
                let bounds = control.bounds();
                if control.visible()
                    && bounds.bottom() <= pane.top()
                    && bounds.left() >= pane.left()
                {
                    end = end.min(bounds.left());
                }
            }
        }
        let title = w.find(("tab-title", current));
        let close = w.find(("close-editor", current));
        assert!(
            title.visible()
                && title.bounds().left() >= pane.left()
                && title.bounds().right() <= end,
            "title {:?}, tab strip {:?}..{end:?}",
            title.bounds(),
            pane.left()
        );
        assert!(
            close.visible() && close.bounds().right() <= end,
            "active tab extends to {:?}, controls start at {end:?}",
            close.bounds().right()
        );
    })
}

#[gpui_kit::test]
async fn test_should_show_document_titles_in_the_overflow_menu_and_close_by_id(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1", cx)?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("split-query", cx)?;
        let query = app.workspace.read_with(cx, |s, _| {
            s.query_tabs[s.active_tab_index].state.entity_id()
        });
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.open_table("city", cx)?;
        let table = app.workspace.read_with(cx, |s, _| {
            s.query_tabs[s.active_tab_index].state.entity_id()
        });
        let menu = app
            .act(cx, |w, _| {
                let pane = w.find(("document-pane", table)).bounds();
                w.find_all("more").into_iter().find(|item| {
                    item.visible()
                        && item.bounds().left() >= pane.left()
                        && item.bounds().right() <= pane.right()
                })
            })?
            .context("document menu in the right split")?;
        app.act(cx, |w, cx| click_position(w, menu.bounds().center(), cx))?;
        let title = |id, w: &Window| {
            w.find_all(("tab-title", id))
                .into_iter()
                .find(|item| item.visible() && item.bounds().top() >= menu.bounds().bottom())
        };
        app.wait("two named menu items", cx, |w, _| {
            title(query, w).is_some() && title(table, w).is_some()
        })?;
        app.act(cx, |w, cx| {
            let caption = title(query, w).context("query title")?;
            assert!(caption.label().is_some_and(|name| name.starts_with("查询")));
            assert_eq!(
                title(table, w)
                    .and_then(|caption| caption.label().map(str::to_owned))
                    .as_deref(),
                Some("city")
            );
            click_position(w, caption.bounds().center(), cx);
            anyhow::Ok(())
        })??;
        app.wait("selected query scrolled into view", cx, |w, cx| {
            let Some(pane) = w.try_find(("document-pane", query)) else {
                return false;
            };
            app.workspace
                .read(cx)
                .input
                .as_ref()
                .is_some_and(|input| input.entity_id() == query)
                && w.find_all(("close-editor", query)).iter().any(|button| {
                    button.visible()
                        && button.bounds().left() >= pane.bounds().left()
                        && button.bounds().bottom() <= menu.bounds().bottom()
                        && button.bounds().right() <= menu.bounds().left()
                })
        })?;
        // The tab strip scrolls to the selection with a spring. Let its target
        // settle before sending the down and up events at one position.
        for _ in 0..4 {
            cx.executor().advance_clock(Duration::from_millis(100));
            app.act(cx, |_, _| ())?;
        }
        app.act(cx, |w, cx| {
            w.click(("close-editor", query), cx);
        })?;
        app.workspace.read_with(cx, |s, _| {
            assert!(s.tab_index(query).is_none());
            assert_eq!(s.tab_index(table), Some(s.active_tab_index));
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_table_actions_inside_a_narrow_pane(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1", cx)?;
        app.click("split-query", cx)?;
        app.open_table("city", cx)?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        let check = |cx: &mut TestAppContext, ids: &[&'static str]| {
            app.act(cx, |w, cx| {
                let state = app.workspace.read(cx);
                let id = state.query_tabs[state.active_tab_index].state.entity_id();
                let pane = w.find(("document-pane", id)).bounds();
                assert!(pane.size.width < px(224.), "{pane:?}");
                let mut edge = pane.left();
                for &id in ids {
                    let item = w.find(id);
                    let bounds = item.bounds();
                    assert!(
                        item.visible() && bounds.size.width >= px(20.),
                        "{id}: {bounds:?}"
                    );
                    assert!(
                        bounds.left() >= edge && bounds.right() <= pane.right(),
                        "{id}: {bounds:?}"
                    );
                    edge = bounds.right();
                }
            })
        };
        check(
            cx,
            &[
                "refresh-table",
                "show-structure",
                "insert-row",
                "result-more",
                "grid-more",
            ],
        )?;
        check(cx, &["run-filter", "toggle-filter", "saved-filters"])?;
        check(
            cx,
            &[
                "toggle-form-view",
                "first-page",
                "prev-page",
                "page-size",
                "next-page",
            ],
        )?;
        app.act(cx, |w, cx| {
            let field = w.find_by_label("WHERE 条件").bounds();
            let state = app.workspace.read(cx);
            let id = state.query_tabs[state.active_tab_index].state.entity_id();
            let pane = w.find(("document-pane", id)).bounds();
            // The editable part excludes the WHERE prefix and input padding.
            assert!(
                field.size.width >= pane.size.width * 0.5 && field.right() <= pane.right(),
                "{field:?} in {pane:?}"
            );
            click_position(w, field.center(), cx);
            w.input("id = 3", cx);
        })?;
        app.click("run-filter", cx)?;
        app.wait("one matching row", cx, |_, cx| {
            super::names(app.workspace.read(cx)) == ["深圳"]
        })?;
        check(
            cx,
            &[
                "clear-grid-filter",
                "run-filter",
                "toggle-filter",
                "saved-filters",
            ],
        )?;
        app.click("clear-grid-filter", cx)?;
        app.wait("all rows", cx, |_, cx| {
            super::names(app.workspace.read(cx)).len() == 3
        })?;
        app.click("toggle-filter", cx)?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.wait("the condition builder", cx, |w, _| {
            w.try_find("add-condition").is_some_and(|e| e.visible())
        })?;
        check(cx, &["filter-column", "filter-operator"])?;
        check(cx, &["add-condition"])?;
        app.click("toggle-filter", cx)?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.click("cell-0-0-0", cx)?;
        app.click("grid-more", cx)?;
        app.point_at("标记删除行", cx, click_position)?;
        check(
            cx,
            &["undo-grid", "redo-grid", "discard-grid", "preview-grid"],
        )?;
        app.workspace
            .read_with(cx, |s, _| assert!(s.has_grid_drafts()));
        app.click("undo-grid", cx)?;
        app.workspace
            .read_with(cx, |s, _| assert!(!s.has_grid_drafts()));
        assert_eq!(app.stored()?, ["北京", "上海", "深圳"]);
        app.click("show-structure", cx)?;
        app.wait("structure actions", cx, |w, _| {
            w.try_find("inspect-field-name").is_some()
        })?;
        check(
            cx,
            &[
                "refresh-structure",
                "data-from-structure",
                "copy-ddl",
                "edit-structure",
            ],
        )?;
        app.click("data-from-structure", cx)?;
        app.wait("back to the data", cx, |w, _| {
            w.try_find("grid-more").is_some()
        })?;
        Ok(())
    })
    .await;
}

fn panes(app: &App, cx: &TestAppContext) -> [bool; 3] {
    app.workspace.read_with(cx, |ws, cx| {
        [
            DockPlacement::Left,
            DockPlacement::Right,
            DockPlacement::Bottom,
        ]
        .map(|position| ws.is_open(position, cx))
    })
}

fn displayed(app: &App, cx: &TestAppContext) -> Vec<String> {
    app.workspace.read_with(cx, |ws, cx| {
        let Some(tree) = ws
            .dock_area
            .as_ref()
            .and_then(|a| a.read(cx).layout(DockPlacement::Center))
        else {
            return Vec::new();
        };
        tree.node_ids()
            .into_iter()
            .filter_map(|id| {
                let PaneRef::Tabs { panels, active_ix } = tree.find_node(id)?.kind() else {
                    return None;
                };
                let panel = *panels.get(active_ix)?;
                ws.query_tabs
                    .iter()
                    .find(|t| PanelId::from(t.panel.entity_id()) == panel)
                    .map(|t| t.title.clone())
            })
            .collect()
    })
}

#[gpui_kit::test]
async fn test_should_follow_live_visits_and_forget_the_forward_branch(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1", cx)?;
        let first = app.selected_title(cx);
        app.write_query("SELECT 2", cx)?;
        let second = app.selected_title(cx);
        app.write_query("SELECT 3", cx)?;
        let third = app.selected_title(cx);
        app.click("workspace-back", cx)?;
        assert_eq!(app.selected_title(cx), second);
        app.act(cx, |w, cx| w.press("ctrl-shift--", cx))?;
        assert_eq!(app.selected_title(cx), third);
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| {
                let index = s
                    .query_tabs
                    .iter()
                    .position(|t| t.title == second)
                    .context("second query")?;
                s.close_query_tab(index, w, cx);
                anyhow::Ok(())
            })
        })??;
        app.act(cx, |w, cx| w.press("ctrl--", cx))?;
        assert_eq!(app.selected_title(cx), first);
        app.click("workspace-forward", cx)?;
        assert_eq!(app.selected_title(cx), third);
        app.click("workspace-back", cx)?;
        app.write_query("SELECT 4", cx)?;
        app.workspace.read_with(cx, |s, _| {
            assert!(s.destination(Direction::Forward).is_none());
        });
        app.click("workspace-back", cx)?;
        assert_eq!(app.selected_title(cx), first);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_restore_the_grid_selection_per_tab_only_for_the_same_rows(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        app.click("cell-0-0-0", cx)?;
        for key in ["shift-right", "shift-down"] {
            app.act(cx, |w, cx| w.press(key, cx))?;
        }
        let revision = app.workspace.read_with(cx, |s, _| {
            let range = s.selected_grid_range.as_ref().context("table selection")?;
            assert_eq!((range.first, range.last), (0, 1));
            assert_eq!(range.columns, [0, 1]);
            anyhow::Ok(s.selection_revision)
        })?;
        app.write_query(
            "SELECT id AS field, name AS field FROM city ORDER BY id DESC",
            cx,
        )?;
        app.workspace.read_with(cx, |s, _| {
            assert!(s.selected_cell.is_none() && s.selected_grid_range.is_none());
        });
        app.click("dock-sql-run-current", cx)?;
        app.wait("the query result", cx, |w, _| {
            w.try_find("cell-0-0-1").is_some()
        })?;
        app.click("cell-0-0-1", cx)?;
        app.click("workspace-back", cx)?;
        app.workspace.read_with(cx, |s, _| {
            let pick = s.selected_cell.as_ref().context("restored table cell")?;
            assert_eq!((pick.row, pick.col), (1, 1));
            assert_eq!(pick.values.values()[1].display(), "上海");
            assert_ne!(s.selection_revision, revision);
            assert_eq!(s.selected_grid_anchor, Some((0, 0)));
            anyhow::Ok(())
        })?;
        app.act(cx, |w, cx| w.press("shift-down", cx))?;
        app.workspace.read_with(cx, |s, _| {
            let range = s
                .selected_grid_range
                .as_ref()
                .context("extended selection")?;
            assert_eq!((range.first, range.last), (0, 2));
            assert_eq!(range.columns, [0, 1]);
            anyhow::Ok(())
        })?;
        app.click("workspace-forward", cx)?;
        let query = app.workspace.read_with(cx, |s, _| {
            let pick = s.selected_cell.as_ref().context("restored query cell")?;
            assert_eq!(pick.columns[pick.col], "field (2)");
            assert_eq!(pick.values.values()[pick.col].display(), "深圳");
            anyhow::Ok(s.results.clone())
        })?;
        app.click("workspace-back", cx)?;
        // Replacement results can have exactly the same dimensions and column names.
        {
            let mut sets = query.lock();
            let result = sets.first_mut().context("background result")?;
            result.rows = result.rows.iter().rev().cloned().collect::<Vec<_>>().into();
        }
        app.click("workspace-forward", cx)?;
        app.workspace.read_with(cx, |s, _| {
            assert!(s.selected_cell.is_none());
            assert!(s.selected_grid_range.is_none());
            assert!(s.selected_grid_anchor.is_none());
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_the_original_document_and_open_new_tabs_in_the_active_split(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1", cx)?;
        let first = app.selected_title(cx);
        app.write_query("SELECT 2", cx)?;
        app.select_tab(&first, cx)?;
        app.click("split-query", cx)?;
        let right = app.selected_title(cx);
        assert_ne!(first, right);
        assert_eq!(displayed(app, cx), [first.clone(), right.clone()]);
        app.act(cx, |w, cx| w.press("secondary-n", cx))?;
        let next = app.selected_title(cx);
        assert_ne!(right, next);
        assert_eq!(displayed(app, cx), [first.clone(), next]);
        app.click("workspace-back", cx)?;
        assert_eq!(app.selected_title(cx), right);
        assert_eq!(displayed(app, cx), [first.clone(), right]);
        app.act(cx, |w, cx| w.press("secondary-w", cx))?;
        assert_eq!(displayed(app, cx).len(), 2);
        app.act(cx, |w, cx| w.press("secondary-w", cx))?;
        assert_eq!(app.selected_title(cx), first);
        assert_eq!(displayed(app, cx), [first]);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_switch_panel_presets_and_restore_them_after_focus(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 42", cx)?;
        let title = app.selected_title(cx);
        app.click("workspace-layout", cx)?;
        app.point_at("数据浏览布局", cx, click_position)?;
        assert_eq!(panes(app, cx), [true, true, false]);
        app.click("history-dock", cx)?;
        app.workspace
            .read_with(cx, |s, _| assert!(s.sidebar_history_tab));
        app.click("left-dock", cx)?;
        app.workspace
            .read_with(cx, |s, _| assert!(!s.sidebar_history_tab));
        assert_eq!(panes(app, cx), [true, true, false]);
        app.act(cx, |w, cx| w.press("secondary-shift-1", cx))?;
        assert_eq!(panes(app, cx), [false, false, false]);
        app.click("focus-window", cx)?;
        assert_eq!(panes(app, cx), [true, true, false]);
        app.act(cx, |w, cx| w.press("secondary-shift-m", cx))?;
        app.wait("diagnostics", cx, |w, _| {
            w.try_find("workspace-findings").is_some()
        })?;
        app.act(cx, |w, cx| w.press("secondary-shift-p", cx))?;
        app.act(cx, |w, cx| w.input("查询日志布局", cx))?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        assert_eq!(panes(app, cx), [true, false, true]);
        app.act(cx, |w, _| {
            assert!(w.try_find("workspace-findings").is_none())
        })?;
        assert_eq!(app.selected_title(cx), title);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_find_duplicate_columns_and_move_with_the_grid_keyboard(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query(
            "SELECT id AS field, name AS field FROM city ORDER BY id",
            cx,
        )?;
        app.click("dock-sql-run-current", cx)?;
        app.wait("both aliases", cx, |_, cx| {
            super::names(app.workspace.read(cx)).len() == 3
        })?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("inspector-column-field (2)", cx)?;
        app.act(cx, |w, cx| w.press("down", cx))?;
        app.workspace.read_with(cx, |s, _| {
            let cell = s.selected_cell.as_ref().context("selected alias")?;
            assert_eq!((cell.row, cell.col), (1, 1));
            assert_eq!(cell.values.values()[1].display(), "上海");
            anyhow::Ok(())
        })?;
        app.click("inspector-back", cx)?;
        app.act(cx, |w, cx| w.input("FIELD", cx))?;
        app.act(cx, |w, cx| w.press("down", cx))?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(
                s.selected_cell.as_ref().map(|p| (p.row, p.col)),
                Some((0, 1))
            );
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reveal_an_empty_column_without_inventing_a_cell(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT id, name FROM city WHERE 0", cx)?;
        app.click("dock-sql-run-current", cx)?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("inspector-column-name", cx)?;
        app.workspace
            .read_with(cx, |s, _| assert!(s.selected_cell.is_none()));
        app.act(cx, |w, cx| {
            assert!(w.try_find("inspector-column-name").is_some());
            app.workspace.update(cx, |s, cx| s.open_messages(cx));
        })?;
        app.act(cx, |w, _| {
            assert!(w.try_find("inspector-column-name").is_none())
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_open_an_existing_document_and_jump_to_a_unicode_column(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1;\n-- 茶🍵\nSELECT 3", cx)?;
        let first = app.selected_title(cx);
        let label = app.workspace.read_with(cx, |s, cx| {
            s.query_tabs[s.active_tab_index]
                .panel
                .read(cx)
                .document_label()
                .1
        });
        app.write_query("SELECT 2", cx)?;
        app.act(cx, |w, cx| w.press("secondary-shift-p", cx))?;
        app.act(cx, |w, cx| w.input(&label, cx))?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        assert_eq!(app.selected_title(cx), first);
        app.click("editor-position", cx)?;
        let location = |cx: &TestAppContext| {
            app.workspace.read_with(cx, |s, cx| {
                s.query_tabs[s.active_tab_index]
                    .state
                    .read(cx)
                    .cursor_position()
            })
        };
        let previous = location(cx);
        app.act(cx, |w, cx| w.input("2:6", cx))?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        app.workspace.read_with(cx, |s, cx| {
            assert!(!s.palette_open);
            let editor = s.input.as_ref().context("selected query")?.read(cx);
            let position = editor.cursor_position();
            assert_eq!((position.line, position.character), (1, 5));
            assert_eq!(editor.value().as_ref(), "SELECT 1;\n-- 茶🍵\nSELECT 3");
            anyhow::Ok(())
        })?;
        app.act(cx, |w, cx| w.press("secondary-k", cx))?;
        app.act(cx, |w, cx| w.press("escape", cx))?;
        app.click("workspace-back", cx)?;
        assert_eq!(location(cx), previous);
        app.click("workspace-forward", cx)?;
        assert_eq!(location(cx).line, 1);
        app.act(cx, |w, cx| w.press("secondary-k", cx))?;
        app.act(cx, |w, cx| w.input(":4294967296:2", cx))?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        app.workspace.read_with(cx, |s, _| assert!(s.palette_open));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_only_expand_results_for_an_executed_query(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT id, name FROM city", cx)?;
        app.act(cx, |w, _| assert!(w.try_find("toggle-results").is_none()))?;
        let query = app.selected_title(cx);
        app.click("dock-sql-run-current", cx)?;
        app.wait("three cities", cx, |_, cx| {
            super::names(app.workspace.read(cx)).len() == 3
        })?;
        app.click("toggle-results", cx)?;
        app.act(cx, |w, _| assert!(w.try_find("cell-0-0-1").is_none()))?;
        app.write_query("SELECT 1", cx)?;
        app.select_tab(&query, cx)?;
        app.workspace.read_with(cx, |s, _| {
            assert!(
                s.query_tabs[s.active_tab_index].presentation.results_mode
                    == crate::ui::ResultsMode::Collapsed
            )
        });
        app.click("dock-sql-run-current", cx)?;
        app.wait("the expanded results", cx, |w, _| {
            w.try_find("cell-0-0-1").is_some()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_preserve_navigation_during_an_edit_and_inspect_the_staged_value(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1", cx)?;
        let first = app.selected_title(cx);
        app.open_table("city", cx)?;
        app.act(cx, |w, cx| w.double_click("cell-0-0-1", cx))?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| {
                assert!(s.editing_cell.is_some());
                let before = s.destination(Direction::Back);
                assert!(before.is_some());
                s.navigate(Direction::Back, w, cx);
                assert_eq!(s.destination(Direction::Back), before);
                assert!(s.editing_cell.is_some());
                assert!(s.is_grid_tab());
            })
        })?;
        app.act(cx, |w, cx| {
            w.press("secondary-a", cx);
            w.input("天津", cx);
            w.press("enter", cx);
        })?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("inspector-back", cx)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                s.frozen_columns.insert("id".to_owned());
                s.toggle_column("name", cx);
            })
        })?;
        app.click("inspector-column-name", cx)?;
        app.workspace.read_with(cx, |s, _| {
            assert!(s.has_grid_drafts());
            assert!(s.frozen_columns.contains("id"));
            assert!(!s.hidden_columns.contains("name"));
            let cell = s.selected_cell.as_ref().context("the unhidden cell")?;
            assert_eq!(cell.values.values()[cell.col].display(), "天津");
            anyhow::Ok(())
        })?;
        assert_eq!(app.stored()?, ["北京", "上海", "深圳"]);
        app.click("workspace-back", cx)?;
        assert_eq!(app.selected_title(cx), first);
        app.click("workspace-forward", cx)?;
        app.workspace.read_with(cx, |s, _| {
            let cell = s.selected_cell.as_ref().context("restored staged value")?;
            assert_eq!(cell.values.values()[cell.col].display(), "天津");
            assert!(s.editing_cell.is_none() && s.grid_drag.is_none());
            anyhow::Ok(())
        })?;
        assert_eq!(app.stored()?, ["北京", "上海", "深圳"]);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_inspect_a_structure_field_only_in_its_own_document(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        app.click("show-structure", cx)?;
        if panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("inspect-field-name", cx)?;
        assert!(panes(app, cx)[1]);
        app.wait("the field definition", cx, |w, _| {
            w.try_find("copy-field").is_some()
        })?;
        let structure = app.selected_title(cx);
        app.write_query("SELECT name FROM city", cx)?;
        assert!(app.act(cx, |w, _| w.try_find("copy-field").is_none())?);
        app.add_archive(cx)?;
        app.open_table("city", cx)?;
        app.click("show-structure", cx)?;
        app.wait("the other structure", cx, |w, _| {
            w.try_find("inspect-field-name").is_some()
        })?;
        assert!(app.act(cx, |w, _| w.try_find("copy-field").is_none())?);
        app.click("inspect-field-id", cx)?;
        app.select_tab(&structure, cx)?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(
                s.query_tabs[s.active_tab_index]
                    .presentation
                    .inspected_field
                    .as_deref(),
                Some("name")
            );
        });
        app.click("inspector-table", cx)?;
        app.workspace.read_with(cx, |s, _| {
            assert!(
                s.query_tabs[s.active_tab_index]
                    .presentation
                    .inspected_field
                    .is_none()
            );
        });
        assert!(app.act(cx, |w, _| w.try_find("copy-field").is_none())?);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_split_the_welcome_page_into_two_editors(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |ws, cx| {
                ws.close_tabs_except(None, w, cx);
            });
        })?;
        app.workspace.read_with(cx, |ws, _| {
            assert!(ws.query_tabs[ws.active_tab_index].is_welcome);
        });
        app.click("workspace-layout", cx)?;
        app.point_at("向下新建查询", cx, click_position)?;
        assert_eq!(displayed(app, cx).len(), 2);
        app.workspace.read_with(cx, |ws, _| {
            assert!(ws.query_tabs.iter().all(|t| t.is_sql()))
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reset_the_column_filter_for_a_changed_projection(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT id, name FROM city", cx)?;
        let query = app.selected_title(cx);
        app.click("dock-sql-run-current", cx)?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("inspector-column-name", cx)?;
        app.click("inspector-back", cx)?;
        app.act(cx, |w, cx| w.input("name", cx))?;
        app.wait("one matching column", cx, |w, _| {
            w.try_find("inspector-column-id").is_none()
                && w.try_find("inspector-column-name").is_some()
        })?;
        app.select_tab(&query, cx)?;
        app.act(cx, |w, cx| {
            w.press("secondary-a", cx);
            w.input("SELECT id AS number FROM city", cx);
            w.press("escape", cx);
        })?;
        app.click("dock-sql-run-current", cx)?;
        app.click("inspector-column-number", cx)?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.selected_cell.as_ref().map(|cell| cell.col), Some(0));
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_use_the_sql_find_bar_for_keyboard_search_and_replace(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT name, username, name", cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.query_tabs[s.active_tab_index].state.clone());
        app.act(cx, |w, cx| w.press("secondary-f", cx))?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.wait("SQL search", cx, |w, _| {
            w.try_find("find-word").is_some_and(|e| e.visible())
        })?;
        app.act(cx, |w, cx| w.input("name", cx))?;
        app.click("find-word", cx)?;
        app.act(cx, |w, cx| {
            let center = w.find_by_label("查找").bounds().center();
            click_position(w, center, cx);
            w.press("enter", cx);
        })?;
        assert_eq!(editor.read_with(cx, |s, _| s.selected_range()), 7..11);
        app.act(cx, |w, cx| w.press("shift-enter", cx))?;
        assert_eq!(editor.read_with(cx, |s, _| s.selected_range()), 23..27);
        app.click("find-previous", cx)?;
        assert_eq!(editor.read_with(cx, |s, _| s.selected_range()), 7..11);
        app.act(cx, |w, cx| {
            w.press("escape", cx);
            w.press(
                if cfg!(target_os = "macos") {
                    "cmd-shift-f"
                } else {
                    "ctrl-h"
                },
                cx,
            );
        })?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.act(cx, |w, cx| {
            assert_eq!(app.workspace.read(cx).find_editor, Some(editor.entity_id()));
            let rect = w.find_by_label("替换为").bounds();
            click_position(w, rect.center(), cx);
            w.input("id", cx);
            editor.update(cx, |s, cx| s.set_selected_range(17..21, cx));
        })?;
        app.click("replace", cx)?;
        assert_eq!(
            editor.read_with(cx, |s, _| s.value().to_string()),
            "SELECT name, username, name"
        );
        app.click("replace-all", cx)?;
        assert_eq!(
            editor.read_with(cx, |s, _| s.value().to_string()),
            "SELECT id, username, id"
        );
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_sql_editable_above_the_log_in_a_vertical_split(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1", cx)?;
        app.click("workspace-layout", cx)?;
        app.point_at("向下新建查询", cx, click_position)?;
        app.act(cx, |w, cx| {
            w.input("SELECT id, name FROM city", cx);
            w.press("escape", cx);
        })?;
        let state = app
            .workspace
            .read_with(cx, |s, _| s.query_tabs[s.active_tab_index].state.clone());
        let pane = ("document-pane", state.entity_id());
        app.act(cx, |w, cx| w.within(pane).click("dock-sql-run-current", cx))?;
        app.wait("query results", cx, |w, _| {
            w.try_find("cell-0-0-1").is_some()
        })?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("bottom-dock", cx)?;
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.wait("compact result strip", cx, |w, _| {
            w.try_find("toggle-results").is_some() && w.try_find("cell-0-0-1").is_none()
        })?;
        app.click("toggle-results", cx)?;
        app.wait("expanded results", cx, |w, _| {
            w.try_find("cell-0-0-1").is_some()
        })?;
        cx.executor().advance_clock(Duration::from_millis(500));
        for (font, row) in [(14, 36), (18, 44)] {
            app.act(cx, |_, cx| {
                app.workspace.update(cx, |s, cx| {
                    s.editor_font_size = font;
                    s.grid_row_height = row;
                    cx.notify();
                })
            })?;
            app.act(cx, |w, cx| {
                let frame = w.find(pane).bounds();
                let cell = w.within(pane).find("cell-0-0-1").bounds();
                let editor = w.within(pane).find_by_label("SQL 编辑器").bounds();
                let sql = state.read(cx);
                let line = sql.line_height().context("laid out SQL line")?;
                let text = sql.input_bounds();
                assert!(cell.bottom() <= frame.bottom(), "{cell:?} in {frame:?}");
                assert_eq!(cell.size.height, px(f32::from(row)));
                assert!(text.size.height >= line, "{text:?} needs {line:?}");
                assert!(editor.top() >= frame.top() && editor.bottom() <= cell.top());
                for action in ["dock-sql-run-current", "editor-connection", "editor-find"] {
                    assert!(w.within(pane).find(action).visible());
                }
                assert!(sql.presentation().focus_handle().is_focused(w));
                anyhow::Ok(())
            })??;
        }
        app.act(cx, |w, cx| w.press("secondary-f", cx))?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.wait("compact search", cx, |w, _| {
            w.try_find("close-find")
                .is_some_and(|button| button.visible())
        })?;
        app.act(cx, |w, cx| {
            let bar = w.within(pane).find_by_label("替换为").bounds();
            let pane = w.find(pane).bounds();
            assert!(pane.bottom() - bar.bottom() >= px(32.), "{pane:?} {bar:?}");
            w.press("escape", cx);
        })?;
        app.wait("restored results", cx, |w, _| {
            w.try_find("cell-0-0-1").is_some()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_sql_parameters_literal_and_undo_each_replacement(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let original = "SELECT 名称, 名称 FROM city";
        app.write_query(original, cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.query_tabs[s.active_tab_index].state.clone());
        let sql = |cx: &TestAppContext| editor.read_with(cx, |s, _| s.value().to_string());
        app.act(cx, |w, cx| {
            editor.update(cx, |s, cx| s.set_selected_range(7..13, cx));
            w.press("secondary-f", cx);
        })?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.act(cx, |w, cx| {
            let search = app.workspace.read(cx).fields.find.read(cx);
            assert_eq!(search.value().as_ref(), "名称");
            assert_eq!(search.selected_range(), 0..6);
            let replacement = w.find_by_label("替换为").bounds();
            click_position(w, replacement.center(), cx);
            w.input("$1", cx);
        })?;
        app.click("replace", cx)?;
        assert_eq!(sql(cx), "SELECT $1, 名称 FROM city");
        app.act(cx, |w, cx| w.press("secondary-z", cx))?;
        assert_eq!(sql(cx), original);
        app.click("replace-all", cx)?;
        assert_eq!(sql(cx), "SELECT $1, $1 FROM city");
        app.act(cx, |w, cx| w.press("secondary-z", cx))?;
        assert_eq!(sql(cx), original);
        app.click("find-regex", cx)?;
        app.act(cx, |w, cx| {
            let search = w.find_by_label("查找").bounds();
            click_position(w, search.center(), cx);
            w.press("secondary-a", cx);
            w.input("(名)称", cx);
        })?;
        app.click("replace-all", cx)?;
        assert_eq!(sql(cx), "SELECT 名, 名 FROM city");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_vim_commands_in_the_editor_and_out_of_find(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("茶SELECT 1", cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.query_tabs[s.active_tab_index].state.clone());
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                s.vim_mode_enabled = true;
                cx.notify();
            })
        })?;
        app.act(cx, |w, cx| {
            w.press("0", cx);
            w.press("x", cx);
        })?;
        assert_eq!(
            editor.read_with(cx, |s, _| s.value().to_string()),
            "SELECT 1"
        );
        app.act(cx, |w, cx| w.press("secondary-f", cx))?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.act(cx, |w, cx| {
            w.input("x", cx);
            w.press("escape", cx);
        })?;
        app.act(cx, |w, cx| {
            assert!(editor.read(cx).presentation().focus_handle().is_focused(w));
            w.press("i", cx);
        })?;
        app.act(cx, |w, cx| {
            w.input("茶", cx);
            w.press("escape", cx);
        })?;
        assert_eq!(
            editor.read_with(cx, |s, _| s.value().to_string()),
            "茶SELECT 1"
        );
        app.workspace
            .read_with(cx, |s, _| assert!(!s.vim_insert_mode));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reuse_clean_previews_and_keep_the_edited_table(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        Connection::open(app.folder.path().join("shop.db"))?.execute_batch(
            "CREATE TABLE river (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO river VALUES (1, '长江');",
        )?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| s.refresh_objects(cx))
        })?;
        app.wait("second table", cx, |w, _| {
            w.within("object-browser")
                .try_find_by_label("river")
                .is_some()
        })?;
        app.write_query("SELECT 1", cx)?;
        app.open_table("city", cx)?;
        let count = app.workspace.read_with(cx, |s, _| s.query_tabs.len());
        app.open_table("river", cx)?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.query_tabs.len(), count);
            assert!(s.query_tabs[s.active_tab_index].presentation.preview);
            assert_eq!(s.selected_table.lock().as_deref(), Some("river"));
        });
        app.open_table("city", cx)?;
        app.act(cx, |w, cx| w.double_click("cell-0-0-1", cx))?;
        app.act(cx, |w, cx| w.press("escape", cx))?;
        app.open_table("river", cx)?;
        let id = app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.query_tabs.len(), count + 1);
            assert!(s.query_tabs[s.active_tab_index].presentation.preview);
            s.query_tabs[s.active_tab_index].state.entity_id()
        });
        app.act(cx, |w, cx| w.double_click(("tab-title", id), cx))?;
        app.workspace.read_with(cx, |s, _| {
            assert!(!s.query_tabs[s.active_tab_index].presentation.preview)
        });
        app.open_table("city", cx)?;
        app.rename(0, "广州", cx)?;
        app.click("db-object-0-river", cx)?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.selected_table.lock().as_deref(), Some("city"));
            assert!(s.has_grid_drafts());
            assert!(s.query_tabs.iter().all(|tab| !tab.presentation.preview));
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_switch_recent_documents_without_changing_history_on_escape(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 11", cx)?;
        let first = app.selected_title(cx);
        app.write_query("SELECT 22", cx)?;
        let second = app.selected_title(cx);
        app.write_query("SELECT 33", cx)?;
        let third = app.selected_title(cx);
        app.select_tab(&first, cx)?;
        app.act(cx, |w, cx| w.press("ctrl-tab", cx))?;
        app.workspace.read_with(cx, |s, _| assert!(s.palette_open));
        app.act(cx, |w, cx| w.press("escape", cx))?;
        assert_eq!(app.selected_title(cx), first);
        app.act(cx, |w, cx| w.press("ctrl-tab", cx))?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        assert_eq!(app.selected_title(cx), third);
        app.act(cx, |w, cx| w.press("ctrl-tab", cx))?;
        app.act(cx, |w, cx| w.press("ctrl-tab", cx))?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        assert_eq!(app.selected_title(cx), second);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_follow_a_catalog_field_and_return_to_the_sql_selection(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT '🍵', c.name FROM city c";
        let index = sql.find("name").context("column location")?;
        app.write_query(sql, cx)?;
        let title = app.selected_title(cx);
        app.wait("the column schema", cx, |_, cx| {
            let s = app.workspace.read(cx);
            s.query_tabs[s.active_tab_index]
                .presentation
                .analysis
                .as_ref()
                .and_then(|a| a.target(index))
                .is_some_and(|t| t.field.as_deref() == Some("name") && t.summary().contains("TEXT"))
        })?;
        let selection = index..index + 2;
        app.act(cx, |w, cx| {
            let input = app.workspace.read(cx).input.clone().unwrap();
            input.update(cx, |editor, cx| {
                editor.set_selected_range(selection.clone(), cx);
                w.focus(editor.presentation().focus_handle(), cx);
            });
            w.press("f12", cx);
        })?;
        app.wait("field in structure", cx, |w, _| {
            w.try_find("copy-field").is_some()
        })?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.selected_table.lock().as_deref(), Some("city"));
            assert_eq!(
                s.query_tabs[s.active_tab_index]
                    .presentation
                    .inspected_field
                    .as_deref(),
                Some("name")
            );
        });
        app.click("workspace-back", cx)?;
        assert_eq!(app.selected_title(cx), title);
        app.workspace.read_with(cx, |s, cx| {
            let input = s.input.as_ref().unwrap().read(cx);
            assert_eq!(input.selected_range(), selection);
            assert_eq!(input.value().as_str(), sql);
            assert!(s.results.lock().is_empty());
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_hover_only_the_painted_sql_and_keep_f12_at_line_end(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT '🍵', name FROM city ORDER BY id";
        let field = sql.rfind("id").context("sort field")?..sql.len();
        app.write_query(sql, cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("query editor")?;
        app.wait("resolved sort field", cx, |_, cx| {
            let s = app.workspace.read(cx);
            s.query_tabs[s.active_tab_index]
                .presentation
                .analysis
                .as_ref()
                .and_then(|a| a.target(sql.len()))
                .is_some_and(|t| t.field.as_deref() == Some("id"))
        })?;
        let bounds = editor
            .read_with(cx, |e, _| e.range_to_bounds(&field))
            .context("visible sort field")?;
        // The final half of a glyph and the space to its right both resolve
        // to the same caret position. Only the glyph should have a tooltip.
        let letter = point(bounds.right() - px(1.), bounds.center().y);
        for (position, visible) in [
            (letter, true),
            (letter + point(px(80.), px(0.)), false),
            (letter + point(px(0.), px(60.)), false),
        ] {
            app.act(cx, |w, cx| {
                assert!(editor.read(cx).input_bounds().contains(&position));
                w.pointer_move(position, None, cx);
            })?;
            cx.executor().advance_clock(Duration::from_millis(350));
            cx.run_until_parked();
            editor.read_with(cx, |e, _| {
                let hovered = e.hover_popover().map(|p| &p.symbol_range);
                assert_eq!(hovered, visible.then_some(&field), "at {position:?}");
            });
        }
        app.act(cx, |w, cx| {
            assert_eq!(editor.read(cx).cursor(), sql.len());
            w.press("f12", cx);
        })?;
        app.wait("id in structure", cx, |w, _| {
            w.try_find("copy-field").is_some()
        })?;
        app.workspace.read_with(cx, |s, _| {
            let tab = &s.query_tabs[s.active_tab_index];
            assert_eq!(tab.presentation.inspected_field.as_deref(), Some("id"));
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_replace_definitions_on_rebind_and_drop_them_on_disconnect(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT name FROM city";
        let offset = sql.find("name").context("field")?;
        app.write_query(sql, cx)?;
        let title = app.selected_title(cx);
        let field_has_type = |cx: &gpui_kit::App, ty: &str| {
            let s = app.workspace.read(cx);
            s.query_tabs[s.active_tab_index]
                .presentation
                .analysis
                .as_ref()
                .filter(|a| s.analysis_is_current(a, cx))
                .and_then(|a| a.target(offset))
                .is_some_and(|t| t.summary().contains(ty))
        };
        app.wait("shop column", cx, |_, cx| field_has_type(cx, "TEXT"))?;
        let path = app.folder.path().join("other.db");
        Connection::open(&path)?
            .execute_batch("CREATE TABLE city (id INTEGER PRIMARY KEY, name BLOB);")?;
        app.submit_connection(&path, cx)?;
        app.wait_for_front("other.db", cx)?;
        let other = app
            .workspace
            .read_with(cx, |s, _| s.session.id().map(str::to_owned))
            .context("second connection")?;
        app.select_tab(&title, cx)?;
        app.wait("original definition", cx, |_, cx| {
            field_has_type(cx, "TEXT")
        })?;
        app.act(cx, |w, cx| {
            app.workspace
                .update(cx, |s, cx| s.move_tab_to_connection(&other, w, cx))
        })?;
        app.wait("replacement definition", cx, |_, cx| {
            field_has_type(cx, "BLOB")
        })?;
        Connection::open(&path)?.execute_batch(
            "ALTER TABLE city RENAME COLUMN name TO payload;
             ALTER TABLE city ADD COLUMN name NUMERIC;",
        )?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| s.refresh_objects(cx));
        })?;
        app.wait("refreshed definition", cx, |_, cx| {
            field_has_type(cx, "NUMERIC")
        })?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| assert!(s.disconnect(&other, cx)));
        })?;
        app.wait("local analysis after disconnect", cx, |_, cx| {
            let s = app.workspace.read(cx);
            s.query_tabs[s.active_tab_index]
                .presentation
                .analysis
                .as_ref()
                .is_some_and(|a| s.analysis_is_current(a, cx))
        })?;
        app.workspace.read_with(cx, |s, cx| {
            let tab = &s.query_tabs[s.active_tab_index];
            let editor = tab.state.read(cx);
            assert_eq!(editor.value().as_str(), sql);
            let analysis = tab.presentation.analysis.as_ref().unwrap();
            assert!(analysis.target(offset).is_none());
            assert!(analysis.target(sql.find("city").unwrap()).is_none());
            assert!(analysis.uncached().is_empty());
            assert!(editor.lsp().completion_provider.is_none());
            assert!(tab.results.lock().is_empty());
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_inspect_a_record_and_copy_the_locked_cell_after_switching(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1", cx)?;
        let query = app.selected_title(cx);
        app.open_table("city", cx)?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.act(cx, |w, cx| w.click(("row-number", 0usize), cx))?;
        app.click("record-field-name", cx)?;
        app.click("inspector-lock", cx)?;
        app.click("cell-0-1-1", cx)?;
        app.click("inspector-copy", cx)?;
        app.act(cx, |w, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|v| v.text()).as_deref(),
                Some("北京")
            );
            assert!(w.try_find("inspector-back").is_none());
        })?;
        app.select_tab(&query, cx)?;
        app.click("inspector-copy", cx)?;
        app.act(cx, |w, cx| {
            assert!(
                w.find("inspector-source")
                    .label()
                    .is_some_and(|name| name.ends_with("city"))
            );
            assert_eq!(
                cx.read_from_clipboard().and_then(|v| v.text()).as_deref(),
                Some("北京")
            );
        })?;
        app.click("inspector-lock", cx)?;
        app.wait("outline after unlocking", cx, |w, _| {
            w.try_find(("sql-symbol", 0usize)).is_some()
        })?;
        app.act(cx, |w, _| {
            assert!(w.try_find("inspector-copy").is_none());
            assert!(w.try_find("inspector-source").is_none());
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_inspect_a_plan_before_and_after_selecting_and_locking_a_node(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT * FROM city WHERE id = 1", cx)?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.click("query-more", cx)?;
        app.point_at("执行计划", cx, click_position)?;
        let heading = |w: &Window, expected: &str| {
            w.try_find("inspector-context-title")
                .is_some_and(|h| h.visible() && h.label() == Some(expected))
        };
        let node = ("plan-step", 0usize);
        app.wait("plan overview", cx, |w, _| {
            heading(w, "执行计划") && w.try_find(node).is_some_and(|n| n.visible())
        })?;
        app.act(cx, |w, cx| {
            assert!(
                w.find(node)
                    .label()
                    .is_some_and(|label| label.contains("city"))
            );
            w.click(node, cx);
        })?;
        app.wait("plan node", cx, |w, _| {
            heading(w, "执行节点 #1") && w.find(node).selected() == Some(true)
        })?;
        app.click("inspector-lock", cx)?;
        app.click("plan-step-close", cx)?;
        app.act(cx, |w, _| {
            assert!(heading(w, "执行节点 #1"));
            assert_eq!(w.find(node).selected(), Some(false));
        })?;
        app.click("inspector-lock", cx)?;
        app.act(cx, |w, _| assert!(heading(w, "执行计划")))?;
        app.click("inspector-sql", cx)?;
        app.wait("outline beside the plan", cx, |w, _| heading(w, "SQL 大纲"))?;
        app.point_at("流程图", cx, click_position)?;
        app.act(cx, |w, cx| w.click(("plan-graph-node", 0usize), cx))?;
        app.wait("graph node in inspector", cx, |w, _| {
            heading(w, "执行节点 #1")
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_select_a_table_from_the_outline_and_inspect_it(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT '🍵';\nSELECT name FROM city WHERE id = :city_id";
        let index = sql.find("city").context("table location")?;
        app.write_query(sql, cx)?;
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.wait("table in outline", cx, |w, _| {
            w.try_find(("sql-symbol", index)).is_some()
        })?;
        app.act(cx, |w, cx| w.click(("sql-symbol", index), cx))?;
        app.workspace.read_with(cx, |s, cx| {
            let editor = s.input.as_ref().unwrap().read(cx);
            assert_eq!(editor.selected_range(), index..index + 4);
            assert!(s.results.lock().is_empty());
        });
        app.click("sql-open-definition", cx)?;
        app.wait("structure from outline", cx, |_, cx| {
            let s = app.workspace.read(cx);
            s.query_tabs[s.active_tab_index].structure_context.is_some()
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_navigate_and_fix_disconnected_sql_without_reconnecting(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT '🍵', c.name FROM city AS c WHERE c.id = :id;\nSELECT id + FROM city \
                   WHERE name = :城市";
        let table = sql.find("city").context("table reference")?;
        let alias = sql.find("c.name").context("alias reference")?;
        let operator = sql.find('+').context("extra operator")?;
        app.write_query(sql, cx)?;
        let (editor, id, revision) = app.workspace.read_with(cx, |s, _| {
            (
                s.input.clone().unwrap(),
                s.session.id().unwrap().to_owned(),
                s.state.history_revision(),
            )
        });
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| assert!(s.disconnect(&id, cx)));
        })?;
        app.act(cx, |w, _| {
            assert!(
                w.try_find("status-detail").is_none(),
                "the disconnected indicator already reports the connection state"
            );
            for control in ["connect-editor", "editor-connection"] {
                let button = w.find(control);
                assert!(button.visible());
                assert!(
                    button
                        .label()
                        .is_some_and(|label| label.contains("shop.db"))
                );
            }
        })?;
        app.click("query-more", cx)?;
        app.point_at("SQL 大纲", cx, click_position)?;
        app.wait("local outline with a table", cx, |w, _| {
            w.try_find(("sql-symbol", table)).is_some()
        })?;
        app.act(cx, |w, cx| w.click(("sql-symbol", table), cx))?;
        app.act(cx, |w, cx| {
            assert!(w.try_find("sql-open-definition").is_none());
            assert_eq!(editor.read(cx).selected_value().as_str(), "city");
            editor.update(cx, |e, cx| e.set_selected_range(alias..alias, cx));
        })?;
        app.act(cx, |w, cx| w.press("f12", cx))?;
        editor.read_with(cx, |e, _| {
            assert_eq!(e.selected_value().as_str(), "c");
            assert!(e.selected_range().start > table);
        });
        app.click("sql-problems", cx)?;
        let fix = format!("output-fix-{:?}-{operator}", editor.entity_id());
        app.wait("offline quick fix", cx, |w, _| {
            w.try_find(fix.clone()).is_some()
        })?;
        app.act(cx, |w, cx| w.click(fix, cx))?;
        app.wait("offline SQL checked again", cx, |w, cx| {
            let s = app.workspace.read(cx);
            w.try_find("sql-problems").is_none()
                && s.query_tabs[s.active_tab_index]
                    .presentation
                    .analysis
                    .is_some()
        })?;
        app.workspace.read_with(cx, |s, cx| {
            assert_eq!(editor.read(cx).value().as_str(), sql.replace('+', ""));
            assert!(s.session.active.is_none() && !s.is_opening(&id));
            assert!(s.results.lock().is_empty());
            assert_eq!(s.state.history_revision(), revision);
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_scroll_the_sql_outline_and_jump_only_on_enter(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1", cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("query editor")?;
        let sql = format!(
            "{}SELECT name FROM city WHERE id = :city_id",
            "SELECT '茶';\n".repeat(80)
        );
        let last = sql.find(":city_id").context("last outline entry")?;
        app.act(cx, |w, cx| {
            editor.update(cx, |e, cx| e.replace_all(sql, w, cx))
        })?;
        app.act(cx, |w, cx| w.press("secondary-alt-o", cx))?;
        app.wait("first statement", cx, |w, _| {
            w.try_find(("sql-symbol", 0usize)).is_some()
        })?;
        app.act(cx, |w, cx| w.press("end", cx))?;
        app.wait("last parameter in view", cx, |w, _| {
            w.try_find(("sql-symbol", last))
                .is_some_and(|item| item.visible())
        })?;
        app.act(cx, |w, cx| w.press("escape", cx))?;
        app.act(cx, |w, cx| {
            let e = editor.read(cx);
            assert_eq!(e.selected_range(), 0..0);
            assert!(e.presentation().focus_handle().is_focused(w));
        })?;
        app.act(cx, |w, cx| w.press("secondary-alt-o", cx))?;
        app.act(cx, |w, cx| {
            w.press("end", cx);
            w.press("up", cx);
            w.press("enter", cx);
        })?;
        app.act(cx, |w, cx| {
            let e = editor.read(cx);
            assert_eq!(e.selected_value().as_str(), "city");
            assert!(e.presentation().focus_handle().is_focused(w));
        })?;
        app.click("workspace-back", cx)?;
        editor.read_with(cx, |e, _| assert_eq!(e.selected_range(), 0..0));
        app.workspace
            .read_with(cx, |s, _| assert!(s.results.lock().is_empty()));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_diagnostics_on_the_draft_that_changed_across_fast_tab_switches(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        // The starter query already has rows. Analyzing drafts must leave the
        // execution history untouched, including when a draft is closed.
        let history = app
            .workspace
            .read_with(cx, |s, _| s.state.history_revision());
        let invalid = "SELECT id + FROM city";
        app.write_query(invalid, cx)?;
        let first = app.selected_title(cx);
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("first draft")?;
        app.write_query("SELECT 1", cx)?;
        let second = app.selected_title(cx);
        assert_ne!(first, second);
        app.wait("warning in background draft", cx, |w, _| {
            w.try_find("sql-problems").is_some()
        })?;
        assert_eq!(app.selected_title(cx), second);
        app.act(cx, |w, cx| w.press("secondary-shift-m", cx))?;
        let hit = format!(
            "output-hit-{:?}-{}",
            editor.entity_id(),
            invalid.find('+').context("operator")?
        );
        app.act(cx, |w, cx| w.click(hit, cx))?;
        assert_eq!(app.selected_title(cx), first);
        editor.read_with(cx, |e, _| assert_eq!(e.selected_value().as_str(), "+"));
        app.workspace
            .read_with(cx, |s, _| assert!(s.results.lock().is_empty()));
        app.act(cx, |w, cx| w.press("secondary-w", cx))?;
        app.wait("closed draft drops warning", cx, |w, _| {
            w.try_find("sql-problems").is_none()
        })?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.state.history_revision(), history);
            assert!(s.tab_index(editor.entity_id()).is_none());
            let remaining = s.query_tabs.iter().find(|tab| tab.title == second);
            assert!(remaining.is_some_and(|tab| tab.results.lock().is_empty()));
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_fix_one_local_problem_as_a_single_undoable_edit(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT '中文🍵';\nSELECT id + FROM city";
        app.write_query(sql, cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("editor")?;
        let id = format!(
            "{:?}-{}",
            editor.entity_id(),
            sql.find('+').context("operator")?
        );
        app.click("sql-problems", cx)?;
        editor.read_with(cx, |e, _| assert!(!e.completion_menu_state().open));
        app.act(cx, |w, cx| {
            let item = format!("output-hit-{id}");
            assert!(w.find(item.clone()).label().is_some_and(|s| {
                s.contains("运算符后缺少表达式") && !s.contains("本地语法检查")
            }));
            w.click(item, cx);
        })?;
        editor.read_with(cx, |e, _| assert_eq!(e.selected_value().as_str(), "+"));
        app.act(cx, |w, cx| w.click(format!("output-fix-{id}"), cx))?;
        editor.read_with(cx, |e, _| {
            assert_eq!(e.value().as_str(), sql.replace('+', ""))
        });
        app.wait("cleared diagnostic", cx, |w, _| {
            w.try_find("sql-problems").is_none()
        })?;
        app.act(cx, |w, cx| w.press("secondary-z", cx))?;
        editor.read_with(cx, |e, _| assert_eq!(e.value().as_str(), sql));
        app.wait("diagnostic after undo", cx, |w, _| {
            w.try_find("sql-problems").is_some()
        })?;
        app.workspace
            .read_with(cx, |s, _| assert!(s.results.lock().is_empty()));
        app.click("output-log", cx)?;
        app.act(cx, |w, _| {
            assert!(w.try_find("workspace-findings").is_none())
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_search_across_open_queries_and_return_to_the_original_tab(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT '🍵A.b'\n-- Axb";
        app.write_query(sql, cx)?;
        let first = app.selected_title(cx);
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("editor")?;
        let id = format!(
            "output-hit-{:?}-{}",
            editor.entity_id(),
            sql.find('A').context("match")?
        );
        app.write_query("SELECT 'a.B'", cx)?;
        let last = app.selected_title(cx);
        app.act(cx, |w, cx| w.press("secondary-alt-f", cx))?;
        app.wait("search panel", cx, |w, _| {
            w.try_find("workspace-findings").is_some()
        })?;
        app.act(cx, |w, cx| w.input("a.b", cx))?;
        app.wait("literal match in another tab", cx, |w, _| {
            w.try_find(id.clone()).is_some()
        })?;
        app.act(cx, |w, _| {
            let hit = w.find(id.clone());
            assert!(hit.label().is_some_and(|label| label.starts_with("查询 ")));
            assert!(
                hit.bounds().size.width > w.find("workspace-findings").bounds().size.width * 0.9
            );
        })?;
        app.act(cx, |w, cx| w.press("down", cx))?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        assert_eq!(app.selected_title(cx), last);
        app.workspace.read_with(cx, |s, cx| {
            assert_eq!(
                s.input.as_ref().unwrap().read(cx).selected_value().as_str(),
                "a.B"
            )
        });
        app.act(cx, |w, cx| w.click(id, cx))?;
        assert_eq!(app.selected_title(cx), first);
        editor.read_with(cx, |e, _| assert_eq!(e.selected_value().as_str(), "A.b"));
        app.click("workspace-back", cx)?;
        assert_eq!(app.selected_title(cx), last);
        app.act(cx, |w, cx| w.press("secondary-alt-f", cx))?;
        app.act(cx, |w, cx| w.press("escape", cx))?;
        app.workspace
            .read_with(cx, |s, cx| assert!(!s.is_open(DockPlacement::Bottom, cx)));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_compare_fetched_rows_by_primary_key_and_copy_each_side(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT id, name FROM city ORDER BY id", cx)?;
        app.click("dock-sql-run-current", cx)?;
        app.wait(
            "the original city result and its primary key",
            cx,
            |_, cx| {
                let s = app.workspace.read(cx);
                let tab = &s.query_tabs[s.active_tab_index];
                let result = tab.results.lock();
                result.first().is_some_and(|r| {
                    r.rows.len() == 3
                        && tab
                            .presentation
                            .source
                            .as_ref()
                            .and_then(|src| src.primary_key(r))
                            .is_some_and(|(table, key)| table == "city" && key.contains("id"))
                })
            },
        )?;
        app.click("pin-result", cx)?;
        Connection::open(app.folder.path().join("shop.db"))?.execute_batch(
            "UPDATE city SET name = '广州' WHERE id=1;
             DELETE FROM city WHERE id=2;
             INSERT INTO city VALUES (4, '香港');",
        )?;
        app.click("dock-sql-run-current", cx)?;
        app.wait("new run", cx, |_, cx| {
            super::names(app.workspace.read(cx)) == ["广州", "深圳", "香港"]
        })?;
        app.click("pins", cx)?;
        app.point_at("与固定结果 1 对比", cx, click_position)?;
        app.wait("three changed rows", cx, |w, _| {
            w.try_find("diff-changes").is_some()
        })?;
        app.act(cx, |w, _| {
            assert!(w.try_find_by_label("新增 1 · 删除 1 · 修改 1").is_some())
        })?;
        app.click("diff-changes", cx)?;
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        if !panes(app, cx)[1] {
            app.click("right-dock", cx)?;
        }
        app.wait(
            "a two-line row with the key above both values",
            cx,
            |w, _| {
                w.try_find_by_label("~ 修改 · 1")
                    .is_some_and(|item| item.bounds().size.height >= px(44.))
            },
        )?;
        app.point_at("~ 修改 · 1", cx, click_position)?;
        app.act(cx, |w, _| {
            let before = w.find("diff-copy-true-name").bounds();
            let after = w.find("diff-copy-false-name").bounds();
            let width = w.find("diff-close").bounds().right() - w.find("diff-back").bounds().left();
            assert!(before.size.width > width * 0.28, "{before:?}, {width:?}");
            assert!(before.right() < after.left());
        })?;
        app.click("diff-copy-true-name", cx)?;
        app.act(cx, |_, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|v| v.text()).as_deref(),
                Some("北京")
            )
        })?;
        app.click("diff-copy-false-name", cx)?;
        app.act(cx, |_, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|v| v.text()).as_deref(),
                Some("广州")
            )
        })?;
        app.click("diff-back", cx)?;
        cx.simulate_window_resize(app.window, size(px(1280.), px(820.)));
        app.wait("a single line per row in a wide pane", cx, |w, _| {
            w.try_find_by_label("~ 修改 · 1")
                .is_some_and(|item| item.bounds().size.height < px(40.))
        })?;
        app.click("diff-keys", cx)?;
        app.click("diff-key-name", cx)?;
        app.click("diff-apply", cx)?;
        app.wait("two-column comparison", cx, |w, _| {
            w.try_find("diff-changes").is_some()
        })?;
        app.act(cx, |w, _| {
            assert!(w.try_find_by_label("新增 2 · 删除 2 · 修改 0").is_some())
        })?;
        app.act(cx, |w, cx| w.press("escape", cx))?;
        app.wait("return to live result", cx, |w, _| {
            w.try_find("pins").is_some()
        })?;
        assert_eq!(app.names(cx), ["广州", "深圳", "香港"]);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_ask_for_alignment_when_different_tables_share_a_key_name(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        Connection::open(app.folder.path().join("shop.db"))?.execute_batch(
            "CREATE TABLE station (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO station VALUES (1, '东站');",
        )?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| s.refresh_objects(cx))
        })?;
        app.wait("station table", cx, |w, _| {
            w.within("object-browser")
                .try_find_by_label("station")
                .is_some()
        })?;
        app.write_query("SELECT * FROM city", cx)?;
        for table in ["city", "station"] {
            if table == "station" {
                app.click("pin-result", cx)?;
                app.act(cx, |w, cx| {
                    w.press("secondary-a", cx);
                    w.input("SELECT * FROM station", cx);
                })?;
            }
            app.click("dock-sql-run-current", cx)?;
            app.wait("primary key in each table", cx, |_, cx| {
                let s = app.workspace.read(cx);
                let tab = &s.query_tabs[s.active_tab_index];
                let results = tab.results.lock();
                results.first().is_some_and(|r| {
                    !s.session.is_running
                        && tab
                            .presentation
                            .source
                            .as_ref()
                            .and_then(|src| src.primary_key(r))
                            .is_some_and(|(name, keys)| name == table && keys.contains("id"))
                })
            })?;
        }
        app.click("pins", cx)?;
        app.point_at("与固定结果 1 对比", cx, click_position)?;
        app.wait("manual alignment", cx, |w, _| {
            w.try_find("diff-key-id").is_some()
        })?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("diff-apply").disabled(), Some(true));
            assert!(w.try_find("diff-totals").is_none());
        })?;
        app.act(cx, |w, cx| w.press("space", cx))?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        app.wait("comparison by the selected key", cx, |w, _| {
            w.try_find_by_label("新增 0 · 删除 2 · 修改 1").is_some()
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_show_staged_values_beside_the_original_without_writing(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        app.rename(0, "天津", cx)?;
        app.click("preview-grid", cx)?;
        app.click("grid-diff", cx)?;
        app.act(cx, |w, _| {
            let before = w.find("change-true-1-name").bounds();
            let after = w.find("change-false-1-name").bounds();
            assert!(before.size.width > px(100.) && before.right() < after.left());
        })?;
        for (id, value) in [
            ("change-true-1-name", "北京"),
            ("change-false-1-name", "天津"),
        ] {
            app.click(id, cx)?;
            app.act(cx, |_, cx| {
                assert_eq!(
                    cx.read_from_clipboard().and_then(|v| v.text()).as_deref(),
                    Some(value)
                )
            })?;
        }
        app.click("grid-diff", cx)?;
        app.click("cancel-grid-preview", cx)?;
        app.workspace
            .read_with(cx, |s, _| assert!(s.has_grid_drafts()));
        let name: String = Connection::open(app.folder.path().join("shop.db"))?.query_row(
            "SELECT name FROM city WHERE id=1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(name, "北京");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_apply_a_named_layout_to_the_live_tabs_without_losing_new_drafts(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 'before'", cx)?;
        let active = app.selected_title(cx);
        app.click("workspace-layout", cx)?;
        app.point_at("数据浏览布局", cx, click_position)?;
        app.click("workspace-layout", cx)?;
        app.point_at("保存布局…", cx, click_position)?;
        app.act(cx, |w, cx| w.input("分析 A", cx))?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        app.workspace
            .read_with(cx, |s, _| assert!(s.memory.names().any(|n| n == "分析 A")));
        app.click("right-dock", cx)?;
        app.click("split-query", cx)?;
        app.act(cx, |w, cx| w.input("SELECT 'kept'", cx))?;
        let second = app.selected_title(cx);
        assert_eq!(displayed(app, cx).len(), 2);
        app.click("workspace-layout", cx)?;
        app.point_at("分析 A", cx, click_position)?;
        assert_eq!(app.selected_title(cx), active);
        assert_eq!(panes(app, cx), [true, true, false]);
        assert_eq!(displayed(app, cx), [active]);
        app.select_tab(&second, cx)?;
        app.workspace.read_with(cx, |s, cx| {
            assert_eq!(
                s.input.as_ref().unwrap().read(cx).value().as_str(),
                "SELECT 'kept'"
            );
        });
        app.click("workspace-layout", cx)?;
        app.point_at("删除布局…", cx, click_position)?;
        app.act(cx, |w, cx| w.press("enter", cx))?;
        app.workspace
            .read_with(cx, |s, _| assert_eq!(s.memory.names().count(), 0));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reselect_the_saved_document_after_a_sibling_tab_closes(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1", cx)?;
        let first = app.selected_title(cx);
        app.write_query("SELECT 2", cx)?;
        let second = app.selected_title(cx);
        app.write_query("SELECT 3", cx)?;
        app.select_tab(&second, cx)?;
        app.click("split-query", cx)?;
        let right = app.selected_title(cx);
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.save_named_layout("开发", cx))
        })?;
        app.select_tab(&first, cx)?;
        app.act(cx, |w, cx| w.press("secondary-w", cx))?;
        app.click("workspace-layout", cx)?;
        app.point_at("开发", cx, click_position)?;
        assert_eq!(app.selected_title(cx), right);
        assert_eq!(displayed(app, cx), [second, right]);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reopen_the_active_split_selection_and_filters_without_executing(
    cx: &mut TestAppContext,
) {
    let _turn = super::WORKSPACE_TURN.blocking_lock();
    super::start_test_workspace();
    reopen_workspace(cx).await.unwrap();
}

async fn reopen_workspace(cx: &mut TestAppContext) -> anyhow::Result<()> {
    let app = App::with_cities(cx).await?;
    app.open_table("city", cx)?;
    let grid = app.selected_title(cx);
    app.act(cx, |w, cx| {
        app.workspace.update(cx, |s, cx| {
            s.fields
                .filter
                .update(cx, |field, cx| field.set_value("id > 1", w, cx));
            s.column_widths.insert("name".into(), 235.);
            s.frozen_columns.insert("name".into());
            s.hidden_columns.insert("id".into());
            s.order_by = vec![("id".into(), true)];
            s.page_size = 50;
            cx.notify();
        })
    })?;
    app.write_query("SELECT 'other';", cx)?;
    app.click("split-query", cx)?;
    let active = app.selected_title(cx);
    let sql = (0..170)
        .map(|n| format!("SELECT {n}, '🍵';\n"))
        .collect::<String>();
    let start = sql.find("SELECT 40").context("selection")?;
    let selection = start..start + 6;
    let editor = app
        .workspace
        .read_with(cx, |s, _| s.input.clone())
        .context("query editor")?;
    app.act(cx, |w, cx| {
        editor.update(cx, |e, cx| e.replace_all(sql.clone(), w, cx));
    })?;
    app.act(cx, |w, cx| {
        app.workspace.update(cx, |s, cx| {
            editor.update(cx, |e, cx| {
                e.set_selected_range_with_direction(selection.clone(), true, cx);
                e.set_scroll_offset(gpui_kit::point(px(0.), px(-715.)), cx);
            });
            s.dock_area.as_ref().unwrap().update(cx, |dock, cx| {
                dock.set_dock_size(DockPlacement::Left, px(285.), w, cx)
            });
            s.save_named_layout("开发", cx);
        });
    })?;
    app.act(cx, |_, _| {})?;
    let scroll = app.workspace.read_with(cx, |s, cx| {
        s.input.as_ref().unwrap().read(cx).scroll_offset()
    });
    assert!(scroll.y < px(-100.));
    app.workspace.read_with(cx, |s, cx| s.flush_session(cx))?;
    let saved = crate::config::settings::load_dock_layout().context("layout saved")?;
    assert!(!saved.contains("SELECT 40") && !saved.contains("北京"));
    assert!(
        saved.contains("开发"),
        "named layout missing from the saved workspace"
    );
    assert!(
        crate::ui::memory::Memory::load()
            .1
            .names()
            .any(|name| name == "开发"),
        "failed to read named layout before closing the first window"
    );
    app.act(cx, |w, _| w.remove_window())?;
    let restored = App::new_window(cx, false).await?;
    restored.wait("restored layout", cx, |_, cx| {
        restored.workspace.read(cx).dock_area.is_some()
    })?;
    cx.executor().advance_clock(Duration::from_millis(700));
    restored.act(cx, |_, _| {})?;
    assert_eq!(restored.selected_title(cx), active);
    assert_eq!(displayed(&restored, cx).len(), 2);
    restored.workspace.read_with(cx, |s, cx| {
        assert!(s.memory.names().any(|name| name == "开发"));
        let editor = s.input.as_ref().unwrap().read(cx);
        assert_eq!(editor.value().as_str(), sql);
        assert_eq!(editor.selected_range(), selection);
        assert!(editor.is_selection_reversed());
        assert!((f32::from(editor.scroll_offset().y - scroll.y)).abs() <= 2.);
        assert_eq!(
            s.dock_area
                .as_ref()
                .unwrap()
                .read(cx)
                .dock_size(DockPlacement::Left),
            Some(px(285.))
        );
        assert!(s.query_tabs.iter().all(|t| t.results.lock().is_empty()));
        assert!(s.session.active.is_none() && !s.session.is_running);
    });
    restored.act(cx, |w, cx| w.press("secondary-alt-o", cx))?;
    restored.wait("outline of the restored draft", cx, |w, _| {
        w.try_find(("sql-symbol", start))
            .is_some_and(|item| item.visible())
    })?;
    restored.workspace.read_with(cx, |s, cx| {
        assert!(s.session.active.is_none() && !s.session.is_running);
        assert_eq!(
            s.input.as_ref().unwrap().read(cx).selected_range(),
            selection
        );
    });
    restored.select_tab(&grid, cx)?;
    restored.click("resume-object", cx)?;
    restored.wait("manual grid load", cx, |w, _| {
        w.try_find("load-restored-grid").is_some()
    })?;
    restored.workspace.read_with(cx, |s, cx| {
        assert!(s.results.lock().is_empty());
        assert_eq!(s.fields.filter.read(cx).value().as_str(), "id > 1");
        assert_eq!(s.page_size, 50);
        assert_eq!(s.column_widths.get("name"), Some(&235.));
        assert!(s.frozen_columns.contains("name"));
        assert!(s.hidden_columns.contains("id"));
    });
    restored.click("load-restored-grid", cx)?;
    restored.wait(
        "only the filtered cities, in descending order",
        cx,
        |_, cx| super::names(restored.workspace.read(cx)) == ["深圳", "上海"],
    )?;
    Ok(())
}

#[gpui_kit::test]
async fn test_should_follow_a_join_foreign_key_with_a_modifier_click_and_switch_on_release(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        Connection::open(app.folder.path().join("shop.db"))?.execute_batch(
            "CREATE TABLE visit (id INTEGER PRIMARY KEY, city_id INTEGER NOT NULL REFERENCES \
             city(id));",
        )?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| s.refresh_objects(cx))
        })?;
        app.wait("visit table", cx, |w, _| {
            w.within("object-browser")
                .try_find_by_label("visit")
                .is_some()
        })?;
        let sql = "SELECT '🍵', v.city_id, c.name FROM visit v JOIN city c ON c.id = v.city_id";
        app.write_query(sql, cx)?;
        let query = app.selected_title(cx);
        let index = sql.find("city_id").context("foreign key")?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("query editor")?;
        app.wait("the foreign key in the hover summary", cx, |_, cx| {
            let s = app.workspace.read(cx);
            s.query_tabs[s.active_tab_index]
                .presentation
                .analysis
                .as_ref()
                .and_then(|a| a.target(index))
                .is_some_and(|t| {
                    t.summary().contains("city.id") && Some(t.relation) == sql.find("visit")
                })
        })?;
        // On macOS inactive editors consult the physical keyboard for
        // pointer modifiers, so direct this gesture to an active window.
        app.act(cx, |w, _| w.activate_window())?;
        app.wait("the editor window to become active", cx, |w, _| {
            w.is_window_active()
        })?;
        let location = editor
            .read_with(cx, |e, _| e.range_to_bounds(&(index..index + 7)))
            .context("column bounds")?
            .center();
        app.act(cx, |w, cx| {
            w.change_modifiers(Modifiers::secondary_key(cx), cx);
            w.pointer_move(location, None, cx);
        })?;
        app.act(cx, |w, cx| {
            click_position(w, location, cx);
            w.change_modifiers(Modifiers::none(), cx);
        })?;
        app.wait("the linked field", cx, |w, _| {
            w.try_find("copy-field").is_some()
        })?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.selected_table.lock().as_deref(), Some("visit"));
            assert_eq!(
                s.query_tabs[s.active_tab_index]
                    .presentation
                    .inspected_field
                    .as_deref(),
                Some("city_id")
            );
        });
        app.act(cx, |w, cx| {
            w.change_modifiers(Modifiers::control(), cx);
            w.press("ctrl-tab", cx);
        })?;
        app.act(cx, |w, cx| w.change_modifiers(Modifiers::none(), cx))?;
        assert_eq!(app.selected_title(cx), query);
        app.workspace.read_with(cx, |s, _| assert!(!s.palette_open));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reuse_same_table_tab_and_open_different_tables_in_new_tabs_on_double_click(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        Connection::open(app.folder.path().join("shop.db"))?.execute_batch(
            "CREATE TABLE river (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO river VALUES (1, '长江');",
        )?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| s.refresh_objects(cx))
        })?;
        app.wait("second table", cx, |w, _| {
            w.within("object-browser")
                .try_find_by_label("river")
                .is_some()
        })?;
        app.write_query("SELECT 1", cx)?;
        let before = app.workspace.read_with(cx, |s, _| s.query_tabs.len());
        // Double-clicking city opens one permanent tab.
        app.act(cx, |w, cx| w.double_click("db-object-0-city", cx))?;
        app.wait("city rows", cx, |_, cx| {
            let s = app.workspace.read(cx);
            !s.session.is_running && s.grid_query && !super::names(s).is_empty()
        })?;
        let city_title = app.selected_title(cx);
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.query_tabs.len(), before + 1);
            assert!(!s.query_tabs[s.active_tab_index].presentation.preview);
            assert_eq!(city_title, "Data · city");
        });
        // Set a filter on the city tab.
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| {
                s.fields
                    .filter
                    .update(cx, |f, cx| f.set_value("id = 1", w, cx));
                s.page_offset = 0;
                s.apply_filter(cx);
            });
        })?;
        app.wait("filtered city tab", cx, |_, cx| {
            super::names(app.workspace.read(cx)) == ["北京"]
        })?;
        // Double-clicking a different table opens a new permanent tab beside city.
        app.act(cx, |w, cx| w.double_click("db-object-0-river", cx))?;
        app.wait("river rows", cx, |_, cx| {
            let s = app.workspace.read(cx);
            s.query_tabs.len() == before + 2
                && !s.session.is_running
                && s.grid_query
                && s.selected_table.lock().as_deref() == Some("river")
        })?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.query_tabs.len(), before + 2);
            assert!(!s.query_tabs[s.active_tab_index].presentation.preview);
            assert_eq!(s.query_tabs[s.active_tab_index].title, "Data · river");
        });
        // Double-clicking city again reuses the existing city tab and preserves its filter.
        app.act(cx, |w, cx| w.double_click("db-object-0-city", cx))?;
        app.wait("back on city tab", cx, |_, cx| {
            let s = app.workspace.read(cx);
            s.selected_table.lock().as_deref() == Some("city") && !s.session.is_running
        })?;
        app.workspace.read_with(cx, |s, cx| {
            assert_eq!(s.query_tabs.len(), before + 2);
            assert_eq!(s.query_tabs[s.active_tab_index].title, city_title);
            assert_eq!(s.fields.filter.read(cx).value().as_str(), "id = 1");
            assert_eq!(super::names(s), ["北京"]);
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_persist_typed_and_formatted_sql_and_script_path_across_restart(
    cx: &mut TestAppContext,
) {
    let _turn = super::WORKSPACE_TURN.blocking_lock();
    super::start_test_workspace();
    persist_sql_and_script_path(cx).await.unwrap();
}

async fn persist_sql_and_script_path(cx: &mut TestAppContext) -> anyhow::Result<()> {
    let app = App::with_cities(cx).await?;
    app.write_query("select id,name from city where id=1", cx)?;
    // Wait past the 300ms debounce to verify automatic draft persistence without flush_session.
    cx.executor().advance_clock(Duration::from_millis(450));
    app.act(cx, |_, _| {})?;
    let typed = crate::config::settings::load_drafts();
    assert!(
        typed
            .iter()
            .any(|d| d == "select id,name from city where id=1"),
        "debounced auto-save missed typed SQL: {typed:?}"
    );
    // Format via replace_all (which is silent in gpui-base) and verify auto-save runs.
    app.act(cx, |w, cx| {
        app.workspace
            .update(cx, |s, cx| s.format_active_query(w, cx));
    })?;
    let formatted = app.workspace.read_with(cx, |s, cx| {
        s.input.as_ref().unwrap().read(cx).value().to_string()
    });
    assert_ne!(formatted, "select id,name from city where id=1");
    cx.executor().advance_clock(Duration::from_millis(450));
    app.act(cx, |_, _| {})?;
    let saved_after_format = crate::config::settings::load_drafts();
    assert!(
        saved_after_format.iter().any(|d| d == &formatted),
        "auto-save missed formatted SQL: {saved_after_format:?}"
    );
    // Bind a temporary .sql script path and trigger direct save_script.
    let script_path = app.folder.path().join("saved_query.sql");
    let script_path_clone = script_path.clone();
    app.act(cx, |_, cx| {
        app.workspace.update(cx, |s, cx| {
            let tab = &s.query_tabs[s.active_tab_index];
            tab.panel.update(cx, |p, cx| {
                p.script_path = Some(script_path_clone);
                cx.notify();
            });
            s.save_script(cx);
        });
    })?;
    app.wait("direct script save", cx, |_, _| script_path.is_file())?;
    assert_eq!(std::fs::read_to_string(&script_path)?, formatted);
    app.workspace.read_with(cx, |s, cx| s.flush_session(cx))?;
    app.act(cx, |w, _| w.remove_window())?;

    let restored = App::new_window(cx, false).await?;
    restored.wait("restored layout", cx, |_, cx| {
        restored.workspace.read(cx).dock_area.is_some()
    })?;
    cx.executor().advance_clock(Duration::from_millis(500));
    restored.act(cx, |_, _| {})?;
    restored.workspace.read_with(cx, |s, cx| {
        let tab = &s.query_tabs[s.active_tab_index];
        assert_eq!(tab.state.read(cx).value().as_str(), formatted);
        assert_eq!(
            tab.panel.read(cx).script_path.as_deref(),
            Some(script_path.as_path())
        );
    });
    Ok(())
}

#[gpui_kit::test]
async fn test_should_save_reopen_rename_and_delete_saved_queries_in_sidebar(
    cx: &mut TestAppContext,
) {
    let _turn = super::WORKSPACE_TURN.blocking_lock();
    super::start_test_workspace();
    saved_queries_round_trip(cx).await.unwrap();
}

async fn saved_queries_round_trip(cx: &mut TestAppContext) -> anyhow::Result<()> {
    let app = App::with_cities(cx).await?;
    let initial_sql = "SELECT id, name FROM city WHERE id = 1;";
    app.write_query(initial_sql, cx)?;
    app.act(cx, |w, cx| {
        app.workspace.update(cx, |s, cx| s.save_active_query(w, cx));
    })?;
    app.wait("save query dialog", cx, |w, _| {
        w.try_find("confirm-saved-query").is_some()
    })?;
    app.act(cx, |w, cx| {
        let input = app
            .workspace
            .read(cx)
            .saved_query_dialog
            .as_ref()
            .and_then(|d| match d {
                crate::ui::saved_queries::SavedQueryDialog::Save { input, .. } => {
                    Some(input.clone())
                }
                _ => None,
            });
        if let Some(input) = input {
            input.update(cx, |s, cx| s.set_value("月度城市统计", w, cx));
        }
    })?;
    app.click("confirm-saved-query", cx)?;
    app.wait("saved query in sidebar", cx, |w, _| {
        w.within("object-browser")
            .try_find_by_label("月度城市统计")
            .is_some()
    })?;
    let saved_id = app
        .workspace
        .read_with(cx, |s, cx| {
            let tab = &s.query_tabs[s.active_tab_index];
            assert_eq!(tab.panel.read(cx).document_label().1, "月度城市统计");
            tab.panel.read(cx).saved_query.as_ref().map(|(id, _)| *id)
        })
        .context("saved query id")?;

    // Updating an already-saved query writes directly without opening a dialog.
    let updated_sql = "SELECT name FROM city ORDER BY id DESC;";
    app.act(cx, |w, cx| {
        let editor = app.workspace.read(cx).input.clone().expect("saved editor");
        editor.update(cx, |e, cx| e.replace_all(updated_sql, w, cx));
        app.workspace.update(cx, |s, cx| s.save_active_query(w, cx));
    })?;
    app.wait("updated saved query", cx, |_, cx| {
        let s = app.workspace.read(cx);
        s.saved_query_dialog.is_none()
            && s.saved_queries
                .iter()
                .any(|q| q.id == saved_id && q.sql == updated_sql)
    })?;

    // Close the tab, restart the window, reconnect the same DB, and verify it persists.
    let tab_index = app.workspace.read_with(cx, |s, _| s.active_tab_index);
    app.act(cx, |w, cx| {
        app.workspace
            .update(cx, |s, cx| s.close_query_tab(tab_index, w, cx));
    })?;
    app.workspace.read_with(cx, |s, cx| s.flush_session(cx))?;
    app.act(cx, |w, _| w.remove_window())?;

    let reopened = App::new_window(cx, false).await?;
    reopened.wait("reopened dock", cx, |_, cx| {
        reopened.workspace.read(cx).dock_area.is_some()
    })?;
    reopened.act(cx, |_, cx| {
        reopened.workspace.update(cx, |s, cx| {
            let idx = s
                .configs
                .iter()
                .position(|c| !c.is_demo)
                .expect("shop connection");
            s.connect(idx, cx);
        });
    })?;
    reopened.wait("saved query after restart", cx, |w, cx| {
        let s = reopened.workspace.read(cx);
        s.session.active.is_some()
            && w.within("object-browser")
                .try_find_by_label("月度城市统计")
                .is_some()
    })?;

    // Clicking opens the saved query without executing it; clicking again reuses the tab.
    reopened.click("db-object-4-月度城市统计", cx)?;
    reopened.wait("opened saved query tab", cx, |_, cx| {
        let s = reopened.workspace.read(cx);
        s.query_tabs[s.active_tab_index]
            .panel
            .read(cx)
            .saved_query
            .as_ref()
            .is_some_and(|(id, name)| *id == saved_id && name == "月度城市统计")
    })?;
    let tabs_count = reopened.workspace.read_with(cx, |s, cx| {
        assert_eq!(
            s.input.as_ref().unwrap().read(cx).value().as_str(),
            updated_sql
        );
        assert!(!s.session.is_running && s.results.lock().is_empty());
        s.query_tabs.len()
    });
    reopened.click("db-object-4-月度城市统计", cx)?;
    reopened.workspace.read_with(cx, |s, _| {
        assert_eq!(s.query_tabs.len(), tabs_count);
    });

    // Rename updates both tab label and sidebar.
    reopened.act(cx, |w, cx| {
        reopened
            .workspace
            .update(cx, |s, cx| s.prompt_rename_saved_query(saved_id, w, cx));
    })?;
    reopened.act(cx, |w, cx| {
        let input = reopened
            .workspace
            .read(cx)
            .saved_query_dialog
            .as_ref()
            .and_then(|d| match d {
                crate::ui::saved_queries::SavedQueryDialog::Rename { input, .. } => {
                    Some(input.clone())
                }
                _ => None,
            });
        if let Some(input) = input {
            input.update(cx, |s, cx| s.set_value("城市清单", w, cx));
        }
    })?;
    reopened.click("confirm-saved-query", cx)?;
    reopened.wait("renamed query", cx, |w, cx| {
        let s = reopened.workspace.read(cx);
        s.query_tabs[s.active_tab_index]
            .panel
            .read(cx)
            .document_label()
            .1
            == "城市清单"
            && w.within("object-browser")
                .try_find_by_label("城市清单")
                .is_some()
    })?;

    // Delete removes from sidebar while preserving the open tab's SQL text.
    reopened.act(cx, |w, cx| {
        reopened
            .workspace
            .update(cx, |s, cx| s.prompt_delete_saved_query(saved_id, w, cx));
    })?;
    reopened.click("confirm-saved-query", cx)?;
    reopened.wait("deleted query", cx, |w, cx| {
        let s = reopened.workspace.read(cx);
        s.saved_queries.is_empty()
            && w.within("object-browser")
                .try_find_by_label("城市清单")
                .is_none()
    })?;
    reopened.workspace.read_with(cx, |s, cx| {
        assert_eq!(
            s.input.as_ref().unwrap().read(cx).value().as_str(),
            updated_sql
        );
        assert!(
            s.query_tabs[s.active_tab_index]
                .panel
                .read(cx)
                .saved_query
                .is_none()
        );
    });
    Ok(())
}

#[gpui_kit::test]
async fn test_should_create_query_from_sidebar_plus_menu_without_titlebar_tools(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.act(cx, |w, _| {
            assert!(w.try_find("studio").is_none());
        })?;
        let before = app.workspace.read_with(cx, |s, _| s.query_tabs.len());
        app.click("new-table", cx)?;
        app.wait("new menu options", cx, |w, _| {
            let menu = w.within("popup-menu");
            menu.try_find_by_label(crate::i18n::tr("新建查询"))
                .is_some()
                && menu.try_find_by_label(crate::i18n::tr("新建表")).is_some()
        })?;
        app.act(cx, |w, cx| {
            let pos = w
                .within("popup-menu")
                .find_by_label(crate::i18n::tr("新建查询"))
                .bounds()
                .center();
            click_position(w, pos, cx);
        })?;
        app.wait("new query tab opened", cx, |_, cx| {
            let s = app.workspace.read(cx);
            s.query_tabs.len() == before + 1 && s.query_tabs[s.active_tab_index].is_sql()
        })?;
        Ok(())
    })
    .await;
}

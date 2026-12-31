//! The workspace and AI entry points must keep the same settings frame.
use gpui_kit::{
    Bounds, Pixels, TestAppContext, Window, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};

use super::{SettingsPage, with_cities};
use crate::{
    config::{ai::testing, settings},
    ui::ai_settings::Section,
};

fn geometry(w: &Window) -> [Bounds<Pixels>; 4] {
    [
        "settings-frame",
        "settings-sidebar",
        "settings-search",
        "close-dialog",
    ]
    .map(|id| w.find(id).bounds())
}

#[gpui_kit::test]
async fn test_should_keep_settings_geometry_and_one_selection_through_ai_details(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.click("preferences", cx)?;
        let baseline = app.act(cx, |w, _| geometry(w))?;
        assert!(baseline.iter().all(|bounds| bounds.left() >= px(0.)
            && bounds.right() <= px(900.)
            && bounds.top() >= px(0.)
            && bounds.bottom() <= px(600.)));
        for (command, selected) in [
            ("settings-shortcuts", "settings-shortcuts"),
            ("settings-ai", "settings-ai"),
            ("ai-providers-show", "settings-ai"),
            ("ai-add", "settings-ai"),
            ("settings-back", "settings-ai"),
            ("settings-back", "settings-ai"),
            ("settings-grid", "settings-grid"),
            ("settings-editor", "settings-editor"),
            ("settings-connections", "settings-connections"),
            ("settings-plugins", "settings-plugins"),
            ("settings-about", "settings-about"),
        ] {
            app.click(command, cx)?;
            app.act(cx, |w, _| {
                assert_eq!(geometry(w), baseline, "after {command}");
                for id in [
                    "settings-appearance",
                    "settings-editor",
                    "settings-grid",
                    "settings-shortcuts",
                    "settings-connections",
                    "settings-ai",
                    "settings-plugins",
                    "settings-about",
                ] {
                    assert_eq!(
                        w.find(id).selected(),
                        Some(id == selected),
                        "{id} after {command}"
                    );
                }
            })?;
        }
        app.click("close-dialog", cx)?;
        app.act(cx, |w, _| assert!(w.try_find("settings-frame").is_none()))
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_search_without_replacing_a_form_until_a_result_is_accepted(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("OLLAMA", cx))?;
        app.keys(&["enter"], cx)?;
        app.click("ai-add", cx)?;
        app.act(cx, |w, cx| w.input("本机服务", cx))?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("no-such-preference", cx))?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |w, _| assert!(w.try_find("ai-save").is_some()))?;
        app.keys(&["escape"], cx)?;
        app.act(cx, |w, _| {
            assert!(w.try_find("ai-save").is_some());
            assert_eq!(w.find_by_label("配置名称").value(), Some("本机服务"));
        })?;
        app.act(cx, |w, cx| w.input("NCX", cx))?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |w, cx| {
            assert!(w.find("ncx-import").visible());
            assert_eq!(
                app.workspace.read(cx).settings_page(),
                Some(SettingsPage::Connections)
            );
        })?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("权限", cx))?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |w, cx| {
            assert_eq!(
                app.workspace.read(cx).ai_panel.read(cx).section(),
                Section::Tools
            );
            assert!(w.find("settings-back").visible());
        })?;
        app.click("settings-back", cx)?;
        app.act(cx, |w, _| {
            assert!(w.try_find("settings-back").is_none());
            assert!(w.find("ai-default-model").visible());
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_navigate_categories_and_results_with_arrows(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.keys(&["secondary-f", "down", "down"], cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("settings-editor").selected(), Some(true));
            assert_eq!(w.find("settings-editor").focused(), Some(true));
        })?;
        app.keys(&["up", "secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("ai", cx))?;
        app.keys(&["down", "enter"], cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("settings-ai").selected(), Some(true));
            assert!(w.try_find("settings-back").is_some());
        })?;
        app.keys(&["escape"], cx)?;
        app.act(cx, |w, _| assert!(w.try_find("settings-frame").is_none()))
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_restore_the_inline_assistant_prompt_on_close(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.edit_with_ai(w, cx))
        })?;
        app.act(cx, |w, cx| w.input("保留", cx))?;
        app.click("inline-add-model", cx)?;
        app.click("settings-back", cx)?;
        app.keys(&["escape"], cx)?;
        app.act(cx, |w, cx| w.input("请求", cx))?;
        app.act(cx, |w, _| {
            assert_eq!(w.find_by_label("AI 要求").value(), Some("保留请求"));
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_find_privacy_below_the_fold_and_share_vim_with_the_editor(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.click("preferences", cx)?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("预览", cx))?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("settings-ai").selected(), Some(true));
            assert!(w.find("ai-preview").visible());
        })?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("Vim", cx))?;
        app.keys(&["enter"], cx)?;
        app.click("pref-vim", cx)?;
        app.act(cx, |w, cx| {
            assert_eq!(w.find("settings-editor").selected(), Some(true));
            let workspace = app.workspace.read(cx);
            assert!(workspace.vim_mode_enabled);
            assert!(!workspace.vim_insert_mode);
            assert!(settings::load().vim_mode_enabled);
        })?;
        app.click("pref-vim", cx)?;
        assert!(!settings::load().vim_mode_enabled);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_cancel_shortcut_recording_before_closing_and_keep_drafts_local(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.keys(&["secondary-,", "secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("stop_query", cx))?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("record-shortcut-stop_query").focused(), Some(true))
        })?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |_, cx| {
            assert!(app.workspace.read(cx).shortcut_capture.is_some())
        })?;
        app.keys(&["escape"], cx)?;
        app.act(cx, |w, cx| {
            assert!(w.find("record-shortcut-stop_query").visible());
            assert!(app.workspace.read(cx).shortcut_capture.is_none());
            assert_eq!(w.find("save-bindings").disabled(), Some(true));
        })?;
        app.click("record-shortcut-stop_query", cx)?;
        app.keys(&["f9"], cx)?;
        app.click("settings-ai", cx)?;
        app.click("settings-shortcuts", cx)?;
        app.act(cx, |w, cx| {
            assert_ne!(w.find("save-bindings").disabled(), Some(true));
            assert_eq!(
                app.workspace
                    .read(cx)
                    .shortcut_draft
                    .get("stop_query")
                    .map(String::as_str),
                Some("f9")
            );
        })?;
        app.keys(&["escape", "secondary-,"], cx)?;
        app.click("settings-shortcuts", cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("save-bindings").disabled(), Some(true))
        })?;
        assert!(settings::load().shortcut_overrides.is_empty());
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_find_a_provider_below_saved_models_and_return_to_that_row(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        let profiles = (1..=12)
            .map(|number| {
                testing::local(
                    &format!("配置 {number}"),
                    "http://localhost:11434/v1",
                    "local",
                )
            })
            .collect();
        let saved = testing::settings(profiles);
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&saved, cx))
        })?;
        app.click("preferences", cx)?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("OpenAI", cx))?;
        app.keys(&["enter"], cx)?;
        let before = app.act(cx, |w, _| {
            let configure = w.find("ai-configure-OpenAI");
            assert!(configure.visible());
            assert_eq!(configure.focused(), Some(true));
            configure.bounds()
        })?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |w, _| {
            assert_eq!(
                w.find_by_label("服务地址").value(),
                Some("https://api.openai.com/v1")
            );
            assert!(w.find("settings-ai-list").visible());
        })?;
        app.click("settings-back", cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("ai-configure-OpenAI").bounds(), before);
        })
    })
    .await;
}

// The whole dialog slides in. Measure the footer relative to its own frame.
fn footer_placement(w: &Window, id: &'static str) -> (Pixels, Pixels, Pixels) {
    let button = w.find(id);
    assert!(button.visible());
    let bounds = button.bounds();
    let frame = w.find("settings-frame").bounds();
    let content = w.find("settings-content").bounds();
    assert!(bounds.top() >= content.bottom() && bounds.bottom() <= frame.bottom());
    assert!(bounds.left() >= content.left() && bounds.right() <= frame.right());
    (
        bounds.top() - content.bottom(),
        frame.bottom() - bounds.bottom(),
        bounds.size.height,
    )
}

#[gpui_kit::test]
async fn test_should_keep_model_and_action_commands_visible_after_validation(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        app.click("preferences", cx)?;
        app.click("settings-ai", cx)?;
        app.click("ai-providers-show", cx)?;
        app.click("ai-add", cx)?;
        let baseline = app.act(cx, |w, _| footer_placement(w, "ai-save"))?;
        app.keys(&["tab", "secondary-a"], cx)?;
        app.act(cx, |w, cx| w.input("unavailable", cx))?;
        app.click("ai-save", cx)?;
        app.act(cx, |w, _| {
            assert!(w.find("ai-settings-problem").visible());
            assert_eq!(footer_placement(w, "ai-save"), baseline);
        })?;
        app.click("ai-cancel", cx)?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("actions", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait("the new action command", cx, |w, _| {
            w.try_find("ai-action-add")
                .is_some_and(|item| item.visible() && item.disabled() != Some(true))
        })?;
        app.click("ai-action-add", cx)?;
        app.act(cx, |w, _| {
            assert_eq!(footer_placement(w, "ai-action-save"), baseline);
        })?;
        app.click("ai-action-save", cx)?;
        app.act(cx, |w, _| {
            assert!(w.find("ai-settings-problem").visible());
            assert_eq!(footer_placement(w, "ai-action-save"), baseline);
        })?;
        app.click("ai-action-cancel", cx)?;
        app.act(cx, |w, _| {
            assert!(w.find("ai-action-add").visible());
            assert!(w.try_find("ai-action-save").is_none());
        })
    })
    .await;
}

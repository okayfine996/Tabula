//! The AI settings, against a local service.
use anyhow::Context as _;
use gpui_kit::{
    ScrollDelta, TestAppContext, point, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};

use super::{App, with_cities};
use crate::{
    ai::{
        Effort, GenerationMode,
        external::{Kind, managed},
        journal,
        testing::{Step, answer, reply, serve},
    },
    config::{
        ai::{
            self,
            instructions::{Audience, Scope},
            testing::local,
        },
        dirs::skills_dir,
        settings,
    },
    studio::{agent::skill::testing::install, assistant::Actions, library::Library},
};

impl App {
    /// Ignore other tests' requests in the process-wide journal, including reused ports.
    pub(super) fn count_new_requests(
        &self,
        cx: &TestAppContext,
    ) -> anyhow::Result<impl Fn() -> usize + use<>> {
        let host = self
            .workspace
            .read_with(cx, |s, _| {
                s.settings_snapshot
                    .ai
                    .default_profile()
                    .map(ai::Profile::host)
            })
            .context("missing model for request counter")?;
        let last = journal::records().first().map_or(0, |entry| entry.id);
        Ok(move || {
            journal::records()
                .iter()
                .filter(|entry| entry.id > last && entry.host == host)
                .count()
        })
    }

    /// Starts a service that answers one request per script.
    pub(super) fn service(
        &self,
        scripts: Vec<Vec<Step>>,
        cx: &TestAppContext,
    ) -> anyhow::Result<String> {
        let runtime = self.workspace.read_with(cx, |s, _| s.runtime.clone());
        Ok(runtime.block_on(serve(scripts))?.0)
    }

    pub(super) fn keys(&self, keys: &[&str], cx: &mut TestAppContext) -> anyhow::Result<()> {
        for key in keys {
            self.act(cx, |window, cx| window.press(key, cx))?;
        }
        Ok(())
    }

    fn enter(&self, label: &str, text: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.act(cx, |window, cx| {
            let input = window.find_by_label(label).bounds().center();
            super::click_position(window, input, cx);
            window.press("secondary-a", cx);
            window.input(text, cx);
        })
    }

    pub(super) fn wait_for(
        &self,
        label: &'static str,
        cx: &mut TestAppContext,
    ) -> anyhow::Result<()> {
        self.wait(label, cx, |window, _| shows(window, label))
    }
}

pub(super) fn shows(window: &gpui_kit::Window, text: &str) -> bool {
    window
        .elements()
        .iter()
        .filter(|element| element.visible())
        .any(|e| {
            e.label().is_some_and(|label| label.contains(text))
                || e.value().is_some_and(|value| value.contains(text))
        })
}

#[gpui_kit::test]
async fn test_should_preserve_a_model_draft_while_searching_settings(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-add", cx)?;
        app.act(cx, |w, cx| w.input("保留的草稿", cx))?;
        app.click("settings-toggle-focus", cx)?;
        app.act(cx, |w, cx| w.input("row height", cx))?;
        app.wait_for("表格行高 紧凑", cx)?;
        app.act(cx, |w, cx| {
            w.press("secondary-a", cx);
            w.input("permission", cx);
        })?;
        app.wait_for("Agent 权限", cx)?;
        app.click("settings-search-clear", cx)?;
        app.wait_for("保留的草稿", cx)?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_return_to_an_action_draft_after_previewing_other_ai_settings(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-actions-show", cx)?;
        app.click("ai-action-add", cx)?;
        app.act(cx, |w, cx| w.input("检查限定符", cx))?;
        app.keys(&["secondary-shift-e"], cx)?;
        app.act(cx, |w, cx| w.input("permission", cx))?;
        app.wait_for("Agent 权限", cx)?;
        app.click("settings-search-clear", cx)?;
        app.wait_for("检查限定符", cx)?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_manage_models_with_the_keyboard(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let list = r#"{"data":[{"id":"small"},{"id":"large"}]}"#;
        let address = app.service(vec![reply("200 OK", list), reply("404 Not Found", "")], cx)?;
        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |s, cx| s.preferences(3, window, cx));
        })?;
        app.press_control("ai-add", cx)?;
        app.act(cx, |window, cx| {
            window.input("本机", cx);
            window.press("tab", cx);
            window.press("secondary-a", cx);
            window.input(&address, cx);
        })?;
        app.press_control("ai-models", cx)?;
        app.wait_for("2 个模型", cx)?;
        app.press_control("ai-model-large", cx)?;
        app.press_control("ai-save", cx)?;
        app.wait_for("本机 · large", cx)?;

        // The service has no list this time, so the name is typed.
        app.press_control("ai-add", cx)?;
        app.act(cx, |window, cx| {
            window.input("备用", cx);
            window.press("tab", cx);
            window.press("secondary-a", cx);
            window.input(&address, cx);
        })?;
        app.press_control("ai-models", cx)?;
        app.wait_for("请手动填写模型名", cx)?;
        app.enter("模型", "typed", cx)?;
        app.press_control("ai-save", cx)?;
        app.wait_for("备用 · typed", cx)?;

        let saved = settings::load().ai;
        let ids = saved.profiles().iter().map(|p| p.id.to_string());
        let [first, second] = <[String; 2]>::try_from(ids.collect::<Vec<_>>())
            .map_err(|ids| anyhow::anyhow!("saved {ids:?}"))?;
        assert!(saved.profiles().iter().all(|profile| profile.keyless));
        app.press_control(&format!("ai-default-{second}"), cx)?;
        app.wait("the new default", cx, |_, _| {
            let ai = settings::load().ai;
            ai.default_profile()
                .is_some_and(|p| p.id.to_string() == second)
        })?;
        app.press_control(&format!("ai-edit-{second}"), cx)?;
        app.press_control("ai-remove", cx)?;
        app.press_control("ai-remove", cx)?;
        app.wait("the deletion", cx, |_, _| {
            settings::load().ai.profiles().len() == 1
        })?;
        app.press_control(&format!("ai-edit-{first}"), cx)?;
        app.press_control("ai-remove", cx)?;
        app.press_control("ai-remove", cx)?;
        app.wait("no models", cx, |_, _| {
            settings::load().ai.profiles().is_empty()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_apply_send_keys_immediately_and_change_the_model_only_for_new_threads(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let address = app.service(Vec::new(), cx)?;
        let alternate = local("备用", &address, "large");
        let menu_label = format!("备用 · large · {}", alternate.host());
        ai::save(local("本机", &address, "small"), "")?;
        let saved = ai::save(alternate, "")?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&saved, cx));
        })?;
        app.keys(&["secondary-shift-a", "secondary-alt-c"], cx)?;
        app.click("ai-default-model", cx)?;
        app.point_at(&menu_label, cx, super::click_position)?;
        app.wait("the model for new threads", cx, |_, _| {
            settings::load()
                .ai
                .default_profile()
                .is_some_and(|p| p.model == "large")
        })?;
        app.click("ai-send-modifier", cx)?;
        app.wait("the send shortcut", cx, |_, cx| {
            app.workspace
                .read(cx)
                .settings_snapshot
                .ai
                .use_modifier_to_send()
        })?;
        app.keys(&["escape"], cx)?;
        app.wait_for("本机 · small", cx)?;
        app.act(cx, |w, cx| w.input("第一行", cx))?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |w, cx| w.input("第二行", cx))?;
        app.wait_for("第一行\n第二行", cx)?;
        app.keys(&["secondary-enter"], cx)?;
        app.click("agent-refuse", cx)?;
        // The configured send shortcut remains an ordinary send.
        app.act(cx, |w, _| {
            assert_eq!(w.find("agent-follow").label(), Some("跟随工具步骤"))
        })?;
        app.keys(&["secondary-n"], cx)?;
        app.wait_for("备用 · large", cx)?;
        app.act(cx, |w, cx| w.input("/model", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("搜索模型或提供商", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_start_a_new_model_with_the_address_of_ollama(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |s, cx| s.preferences(3, window, cx));
        })?;
        app.press_control("ai-add", cx)?;
        app.press_control("ai-service-Anthropic", cx)?;
        app.press_control("ai-service-Ollama", cx)?;
        app.enter("模型", "gemma4", cx)?;
        app.press_control("ai-save", cx)?;
        app.wait_for("Ollama · gemma4", cx)?;
        let saved = settings::load().ai;
        let profile = saved.default_profile().context("no model")?;
        assert_eq!(profile.endpoint, "http://localhost:11434/v1");
        assert!(profile.keyless);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_finish_saving_a_model_after_closing_the_settings_window(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-add", cx)?;
        app.enter("模型", "gemma4", cx)?;
        // Close in the same UI turn, before the background save can publish its result.
        app.act(cx, |w, cx| {
            w.click("ai-save", cx);
            w.press("secondary-w", cx);
        })?;
        assert!(!app.workspace.read_with(cx, |s, _| s.settings_ui.is_open()));
        app.wait("saved model in the workspace", cx, |_, cx| {
            app.workspace
                .read(cx)
                .settings_snapshot
                .ai
                .default_profile()
                .is_some_and(|p| p.model == "gemma4")
        })?;
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.wait_for("Ollama · gemma4", cx)?;
        app.click("ai-add", cx)?;
        app.wait_for("模型", cx)
    })
    .await;
}

/// The actions of the user, as they are on disk.
fn saved_actions() -> anyhow::Result<Actions> {
    Ok(Library::local("ai-actions.json")?.load::<Actions>()?.data)
}

#[gpui_kit::test]
async fn test_should_manage_actions_and_offer_them_in_the_editor(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.edit_with_ai(w, cx));
        })?;
        app.click("inline-actions", cx)?;
        app.point_at("管理操作…", cx, super::click_position)?;
        app.click("ai-action-add", cx)?;
        app.act(cx, |w, cx| w.input("检查命名", cx))?;
        app.click("ai-action-save", cx)?;
        app.wait_for("请填写不超过 4,000 字的指令", cx)?;
        app.enter("指令", "检查表名和列名是否一致", cx)?;
        app.click("ai-action-shortcut", cx)?;
        app.keys(&["secondary-enter"], cx)?;
        app.wait_for("快捷键冲突", cx)?;
        app.keys(&["secondary-alt-9"], cx)?;
        app.click("ai-action-save", cx)?;
        app.wait("the new action", cx, |w, _| {
            w.try_find("ai-action-检查命名").is_some()
        })?;
        app.click("ai-action-pin-检查命名", cx)?;
        app.wait("the pin", cx, |_, _| {
            saved_actions().is_ok_and(|actions| actions.pinned.contains("检查命名"))
        })?;
        assert_eq!(
            saved_actions()?.instruction("检查命名")?,
            "检查表名和列名是否一致"
        );
        // The binding only prefills. It works before opening the action list again.
        assert!(saved_actions()?.shortcuts.contains_key("检查命名"));
        app.keys(&["escape"], cx)?;
        app.click("inline-close", cx)?;
        let sql = app.sql(cx);
        app.keys(&["secondary-alt-9"], cx)?;
        app.wait_for("检查表名和列名是否一致", cx)?;
        app.wait_for("生成", cx)?;
        assert_eq!(app.sql(cx), sql);
        app.click("inline-actions", cx)?;
        app.wait_for("检查命名", cx)?;
        app.point_at("管理操作…", cx, super::click_position)?;
        app.click("ai-action-edit-检查命名", cx)?;
        app.click("ai-action-remove", cx)?;
        app.wait_for("确认删除“检查命名”", cx)?;
        app.click("ai-action-remove", cx)?;
        app.wait("the deletion", cx, |_, _| {
            saved_actions()
                .is_ok_and(|a| a.custom.is_empty() && a.pinned.is_empty() && a.shortcuts.is_empty())
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_turn_a_skill_on_for_the_text_that_the_user_saw(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let folder = skills_dir().ok_or_else(|| anyhow::anyhow!("no folder"))?;
        let text = |body: &str| format!("---\ndescription: How to count orders\n---\n{body}");
        install(&folder, "orders", &text("不含退货。"))?;
        install(&folder, "broken", "没有开头")?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.edit_with_ai(w, cx));
        })?;
        app.click("inline-actions", cx)?;
        app.point_at("管理操作…", cx, super::click_position)?;
        app.click("ai-skills-show", cx)?;
        app.wait("the skill", cx, |w, _| {
            w.try_find("ai-skill-orders").is_some()
        })?;
        app.act(cx, |w, _| {
            // A skill that cannot be read has no switch.
            anyhow::ensure!(w.try_find("ai-skill-broken").is_none(), "a broken skill");
            Ok(())
        })??;
        // Nothing is on until the user says so.
        assert!(settings::load().ai.skills().is_empty());
        app.click("ai-skill-orders", cx)?;
        app.wait("the choice", cx, |_, _| {
            settings::load().ai.skills().contains_key("orders")
        })?;
        install(&folder, "orders", &text("全部发送。"))?;
        app.click("ai-skills-reload", cx)?;
        app.wait("the warning", cx, |w, _| {
            w.try_find("ai-skill-changed-orders").is_some()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_offer_to_install_an_agent_and_to_remove_it(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let runtime = app.workspace.read_with(cx, |s, _| s.runtime.clone());
        // The open list is longer than the page.
        let to_end = |cx: &mut TestAppContext| {
            app.act(cx, |window, cx| {
                let down = ScrollDelta::Pixels(point(px(0.), px(-2000.)));
                window.scroll("ai-external-show", down, cx);
            })
        };
        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |s, cx| s.preferences(3, window, cx));
        })?;
        app.press_control("ai-external-show", cx)?;
        to_end(cx)?;
        app.wait_for("安装 Codex", cx)?;
        app.act(cx, |window, _| {
            assert!(!shows(window, "登录 Codex"));
            assert!(!shows(window, "卸载 Codex"));
        })?;

        runtime.block_on(managed::testing::pretend(Kind::Codex))?;
        // Opening the list looks again.
        app.press_control("ai-external-show", cx)?;
        app.press_control("ai-external-show", cx)?;
        to_end(cx)?;
        app.wait_for("卸载 Codex", cx)?;
        app.act(cx, |window, _| {
            assert!(shows(window, "登录 Codex"));
            assert!(!shows(window, "安装 Codex"));
        })?;

        app.press_control("ai-external-remove-codex-acp", cx)?;
        app.wait_for("安装 Codex", cx)?;
        assert!(!managed::is_installed(Kind::Codex));
        Ok(())
    })
    .await;
}

impl App {
    /// Change options on an already-configured mock workspace, preserving local test addresses.
    pub(super) fn apply_preferences(
        &self,
        cx: &mut TestAppContext,
        change: impl FnOnce(&mut ai::Preferences),
    ) -> anyhow::Result<()> {
        self.act(cx, |_, cx| {
            self.workspace.update(cx, |s, cx| {
                let mut models = s.settings_snapshot.ai.clone();
                change(&mut models.preferences);
                s.apply_ai_settings(&models, cx);
            });
        })
    }

    fn wait_preferences(
        &self,
        cx: &mut TestAppContext,
        ready: impl Fn(ai::Preferences) -> bool,
    ) -> anyhow::Result<()> {
        self.wait("the AI settings to propagate", cx, |_, cx| {
            ready(self.workspace.read(cx).settings_snapshot.ai.preferences)
        })
    }
}

#[gpui_kit::test]
async fn test_should_apply_ai_preferences_and_reset_a_single_setting(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let address = app.service(Vec::new(), cx)?;
        let saved = ai::save(local("本机", &address, "small"), "")?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&saved, cx));
        })?;
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-panel-show", cx)?;
        app.click("ai-open-thread-list", cx)?;
        app.wait_preferences(cx, |p| p.open_thread_list)?;
        assert!(app.workspace.read_with(cx, |s, _| s.agent_sidebar));
        app.click("ai-message-lines", cx)?;
        app.point_at("4 行", cx, super::click_position)?;
        app.wait_preferences(cx, |p| p.message_editor_min_lines.get() == 4)?;
        app.click("ai-context-show", cx)?;
        app.click("ai-compact-threshold", cx)?;
        app.point_at("75%", cx, super::click_position)?;
        app.wait_preferences(cx, |p| p.auto_compact_threshold.get() == 75)?;
        app.click("ai-auto-compact", cx)?;
        app.wait_preferences(cx, |p| !p.auto_compact)?;
        assert!(app.act(cx, |w, _| w.try_find("ai-compact-threshold").is_none())?);
        app.click("ai-auto-compact", cx)?;
        app.wait_preferences(cx, |p| {
            p.auto_compact && p.auto_compact_threshold.get() == 75
        })?;
        app.click("reset-ai-compact-threshold", cx)?;
        app.wait_preferences(cx, |p| p.auto_compact_threshold.get() == 90)?;
        app.click("ai-inline-show", cx)?;
        app.click("ai-inline-schema", cx)?;
        app.point_at("仅手动添加", cx, super::click_position)?;
        app.wait_preferences(cx, |p| p.inline_schema == ai::InlineSchema::Manual)?;
        app.keys(&["escape"], cx)?;
        let stored = settings::load().ai;
        assert!(stored.preferences.open_thread_list);
        assert_eq!(stored.preferences.message_editor_min_lines.get(), 4);
        assert_eq!(stored.preferences.inline_schema, ai::InlineSchema::Manual);
        assert_eq!(stored.profiles(), saved.profiles());
        app.click("preferences", cx)?;
        app.click("ai-inline-show", cx)?;
        app.wait_for("仅手动添加", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_ignore_late_saves_after_the_user_turns_off_ai(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let address = app.service(Vec::new(), cx)?;
        let early = ai::save(local("本机", &address, "small"), "")?;
        let latest = ai::change_preferences(|p| p.enabled = false)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                s.keep_ai_settings(&latest, cx);
                s.keep_ai_settings(&early, cx);
            });
        })?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.wait_for("启用 AI 功能", cx)?;
        app.wait_preferences(cx, |p| !p.enabled)?;
        assert!(settings::reload_ai()?.preferences == latest.preferences);
        app.click("ai-enabled", cx)?;
        app.wait_preferences(cx, |p| p.enabled)?;
        app.keys(&["escape", "secondary-shift-a"], cx)?;
        app.wait_for("本机 · small", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_revoke_only_one_grant_and_prompt_before_the_next_send(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let address = app.service(Vec::new(), cx)?;
        let profile = local("本机", &address, "model");
        let host = profile.host();
        let target = app
            .workspace
            .read_with(cx, |s, _| {
                s.session.active.as_ref().map(|a| a.config.clone())
            })
            .context("missing database")?;
        let assistant = ai::Consent::assistant(&target, host.clone());
        let agent = ai::Consent::agent(&target, host.clone());
        ai::save(profile, "")?;
        ai::allow(&agent)?;
        let saved = ai::allow(&assistant)?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&saved, cx));
        })?;
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-general-show", cx)?;
        app.press_control("ai-open-sharing", cx)?;
        app.wait_for("发送授权 · 2", cx)?;
        app.enter("筛选数据库、服务或入口", "行内助手", cx)?;
        app.wait_for("发送授权 · 1 / 2", cx)?;
        let id = format!("ai-revoke-{}-inline-{host}", assistant.target);
        app.press_control(&id, cx)?;
        app.wait_for("没有匹配的授权", cx)?;
        app.enter("筛选数据库、服务或入口", "Agent", cx)?;
        app.wait_for("发送授权 · 1 / 1", cx)?;
        let updated = settings::load().ai;
        assert!(updated.allows(&agent));
        assert!(!updated.allows(&assistant));
        app.keys(&["escape"], cx)?;
        assert!(!app.workspace.read_with(cx, |s, _| s.settings_ui.is_open()));
        app.write("SELECT id FROM city", 3, cx)?;
        app.keys(&["secondary-i"], cx)?;
        app.act(cx, |w, cx| w.input("查询名称", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("可能包含数据值", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_edit_and_reset_only_one_models_generation_parameters(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-add", cx)?;
        app.enter("模型", "small", cx)?;
        app.press_control("ai-parameters", cx)?;
        app.press_control("ai-generation", cx)?;
        app.point_at("思考强度 · 中", cx, super::click_position)?;
        app.press_control("ai-output-limit", cx)?;
        app.point_at("4096 tokens", cx, super::click_position)?;
        app.press_control("ai-save", cx)?;
        app.wait_for("Ollama · small", cx)?;
        let settings = settings::load().ai;
        let saved = settings
            .default_profile()
            .context("missing configured model")?;
        let params = saved.target()?.parameters;
        assert_eq!(
            params.generation,
            GenerationMode::ReasoningEffort(Effort::Medium)
        );
        assert_eq!(params.max_output_tokens.map(u16::from), Some(4096));
        app.press_control(&format!("ai-edit-{}", saved.id), cx)?;
        app.press_control("ai-parameters-reset", cx)?;
        app.press_control("ai-save", cx)?;
        app.wait_for("Ollama · small", cx)?;
        assert!(
            settings::load()
                .ai
                .default_profile()
                .is_some_and(|p| p.parameters.is_default())
        );
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_save_duplicate_and_remove_agent_profiles(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let address = app.service(vec![], cx)?;
        let saved = ai::save(local("本机", &address, "small"), "")?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&saved, cx))
        })?;
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-profiles-show", cx)?;
        app.click("ai-profile-new", cx)?;
        app.act(cx, |w, cx| w.input("报表检查", cx))?;
        app.click("ai-profile-model", cx)?;
        app.point_at("本机", cx, super::click_position)?;
        app.press_control("profile-ai-tool-query", cx)?;
        app.press_control("ai-profile-save", cx)?;
        app.wait_for("编辑方案“报表检查”", cx)?;
        let saved = settings::load().ai;
        let profile = saved
            .agent_profiles
            .entries()
            .first()
            .context("missing profile")?;
        assert!(profile.tools.query && !profile.tools.write && profile.tools.structure);
        assert_eq!(
            profile.model.as_ref(),
            saved.profiles().first().map(|p| &p.id)
        );
        app.click("ai-default-profile", cx)?;
        app.point_at("报表检查", cx, super::click_position)?;
        app.wait("new default", cx, |_, cx| {
            app.workspace
                .read(cx)
                .settings_snapshot
                .ai
                .agent_profiles
                .starting()
                == Some(profile)
        })?;
        app.point_at("复制方案“报表检查”", cx, super::click_position)?;
        app.wait_for("报表检查 副本", cx)?;
        app.enter("方案名称", "报表检查", cx)?;
        app.click("ai-profile-save", cx)?;
        app.wait_for("已有同名的 Agent 方案", cx)?;
        app.enter("方案名称", "另一个方案", cx)?;
        app.click("ai-profile-save", cx)?;
        app.wait_for("编辑方案“另一个方案”", cx)?;
        app.point_at("编辑方案“报表检查”", cx, super::click_position)?;
        app.click("ai-profile-remove", cx)?;
        app.wait_for("确认移除", cx)?;
        app.click("ai-profile-remove", cx)?;
        app.wait_for("编辑方案“另一个方案”", cx)?;
        let updated = settings::load().ai;
        let remaining = updated.agent_profiles.entries();
        assert_eq!(remaining.len(), 1);
        let copy = remaining.first().context("missing copy")?;
        assert_ne!(profile.id, copy.id);
        assert_eq!(profile.tools, copy.tools);
        assert!(updated.agent_profiles.starting().is_none());
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_set_and_reset_a_tool_policy_without_affecting_the_others(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-plugins-show", cx)?;
        app.press_control("ai-tool-query", cx)?;
        app.point_at("禁止", cx, super::click_position)?;
        app.wait_preferences(cx, |p| p.tool_permissions.query == ai::ToolPolicy::Deny)?;
        app.press_control("ai-tool-write", cx)?;
        app.point_at("每次询问", cx, super::click_position)?;
        app.wait_preferences(cx, |p| p.tool_permissions.write == ai::ToolPolicy::Confirm)?;
        app.press_control("reset-ai-tool-query", cx)?;
        app.wait_preferences(cx, |p| p.tool_permissions.query == ai::ToolPolicy::Inherit)?;
        app.press_control("ai-tool-default", cx)?;
        app.point_at("禁止", cx, super::click_position)?;
        app.wait_preferences(cx, |p| p.tool_permissions.default == ai::ToolPolicy::Deny)?;
        app.press_control("ai-tool-skill", cx)?;
        app.point_at("每次询问", cx, super::click_position)?;
        app.wait_preferences(cx, |p| p.tool_permissions.skill == ai::ToolPolicy::Confirm)?;
        assert_eq!(
            settings::load().ai.preferences.tool_permissions,
            ai::ToolPermissions {
                default: ai::ToolPolicy::Deny,
                skill: ai::ToolPolicy::Confirm,
                write: ai::ToolPolicy::Confirm,
                ..ai::ToolPermissions::default()
            }
        );
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_ask_separately_when_moving_from_minimal_to_database_access(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let address = app.service(vec![answer(&["没有读取数据库。"])], cx)?;
        let saved = ai::save(local("本机", &address, "small"), "")?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&saved, cx));
        })?;
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-general-show", cx)?;
        app.press_control("ai-default-mode", cx)?;
        app.point_at("仅对话", cx, super::click_position)?;
        app.wait("the minimal default mode", cx, |_, cx| {
            app.workspace.read(cx).settings_snapshot.ai.default_mode == ai::DefaultMode::Minimal
        })?;
        app.act(cx, |w, cx| {
            assert!(
                w.focused(cx).is_some_and(|f| f.is_rendered(w)),
                "no focus in preferences after changing the default"
            );
        })?;
        app.keys(&["escape"], cx)?;
        assert!(!app.workspace.read_with(cx, |s, _| s.settings_ui.is_open()));
        app.keys(&["secondary-shift-a"], cx)?;
        app.wait_for("权限：仅对话", cx)?;
        app.act(cx, |w, cx| {
            assert!(w.try_find("agent-suggest-table").is_none());
            assert!(w.try_find("agent-suggest-schema").is_none());
            w.input("@", cx);
        })?;
        app.wait("minimal context menu", cx, |w, _| {
            w.try_find("ai-reference-file").is_some()
                && w.try_find("ai-browse-Objects").is_none()
                && !shows(w, "city · 表")
        })?;
        app.keys(&["escape", "secondary-a", "backspace"], cx)?;
        app.act(cx, |w, cx| {
            w.input("讨论语句", cx);
        })?;
        app.keys(&["enter"], cx)?;
        app.wait_for("发送对话和附件", cx)?;
        app.click("agent-agree", cx)?;
        app.wait_for("没有读取数据库。", cx)?;
        app.wait("the reply to end", cx, |w, _| {
            w.try_find("agent-send").is_some()
        })?;
        app.click("agent-level", cx)?;
        app.keys(&["down", "enter"], cx)?;
        app.wait_for("权限：仅结构", cx)?;
        app.act(cx, |w, cx| w.input("再看表结构", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("允许 Agent 查看", cx)?;
        let grants = settings::load().ai;
        assert_eq!(grants.grants().len(), 1);
        assert!(grants.grants().iter().all(|g| g.minimal));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_apply_size_for_each_dock_and_sound_for_hidden_threads(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-panel-show", cx)?;
        app.press_control("ai-default-width", cx)?;
        app.point_at("40 rem", cx, super::click_position)?;
        app.wait_preferences(cx, |p| p.default_width.is_some_and(|n| n.get() == 40))?;
        app.press_control("ai-agent-sound", cx)?;
        app.point_at("仅对话不可见时", cx, super::click_position)?;
        app.wait_preferences(cx, |p| {
            p.play_sound_when_agent_done == ai::AgentSound::WhenHidden
        })?;
        app.click("ai-general-show", cx)?;
        app.press_control("ai-agent-dock", cx)?;
        app.point_at("底部", cx, super::click_position)?;
        app.wait("the new dock position", cx, |_, cx| {
            app.workspace.read(cx).settings_snapshot.ai.dock == ai::AgentDock::Bottom
        })?;
        app.click("ai-panel-show", cx)?;
        assert!(app.act(cx, |w, _| w.try_find("ai-default-width").is_none())?);
        app.press_control("ai-default-height", cx)?;
        app.point_at("28 rem", cx, super::click_position)?;
        app.wait_preferences(cx, |p| p.default_height.is_some_and(|n| n.get() == 28))?;
        app.press_control("reset-ai-default-height", cx)?;
        app.wait_preferences(cx, |p| p.default_height.is_none())?;
        let saved = settings::load().ai.preferences;
        assert_eq!(saved.default_width.map(ai::Amount::get), Some(40));
        assert_eq!(saved.play_sound_when_agent_done, ai::AgentSound::WhenHidden);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_display_the_actual_row_cap_and_tool_rules_before_sharing(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let address = app.service(Vec::new(), cx)?;
        ai::save(local("本机", &address, "small"), "")?;
        let saved = ai::change_preferences(|p| {
            p.tool_permissions.plan = ai::ToolPolicy::Deny;
            p.tool_permissions.query = ai::ToolPolicy::Confirm;
        })?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&saved, cx));
        })?;
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-context-show", cx)?;
        app.press_control("ai-result-rows", cx)?;
        app.point_at("5 行", cx, super::click_position)?;
        app.wait_preferences(cx, |p| p.max_result_rows.get() == 5)?;
        app.keys(&["escape", "secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("前五个城市", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("读取执行计划 · 禁止", cx)?;
        app.wait_for("运行只读查询 · 每次询问 · 每次最多发送 5 行", cx)?;
        app.click("agent-refuse", cx)?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_edit_and_remove_instructions_and_reject_credentials(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-instructions-show", cx)?;
        app.click("ai-instruction-personal", cx)?;
        app.enter("常驻指令内容", "SET PASSWORD = 'hello'", cx)?;
        app.click("ai-instruction-save", cx)?;
        app.wait_for("指令中可能包含凭据", cx)?;
        assert!(settings::load().ai.instructions.is_empty());
        app.enter("常驻指令内容", "请使用大写关键字。", cx)?;
        app.click("ai-instruction-audience", cx)?;
        app.point_at("Tabula Agent 和行内助手", cx, super::click_position)?;
        app.click("ai-instruction-save", cx)?;
        app.wait("effective personal instructions", cx, |w, cx| {
            let ai = &app.workspace.read(cx).settings_snapshot.ai;
            w.try_find("ai-instruction-personal").is_some()
                && ai.instructions.contains_key(&Scope::Personal)
        })?;
        let saved = settings::load().ai;
        let entry = saved
            .instructions
            .get(&Scope::Personal)
            .context("instructions missing")?;
        assert_eq!(entry.audience, Audience::Both);
        assert_eq!(entry.text(), "请使用大写关键字。");
        app.click("ai-instruction-personal", cx)?;
        app.wait_for("请使用大写关键字。", cx)?;
        app.click("ai-instruction-remove", cx)?;
        app.wait_for("确认移除", cx)?;
        assert!(!settings::load().ai.instructions.is_empty());
        app.click("ai-instruction-remove", cx)?;
        app.wait("removed instructions", cx, |w, cx| {
            w.try_find("ai-instruction-personal").is_some()
                && app
                    .workspace
                    .read(cx)
                    .settings_snapshot
                    .ai
                    .instructions
                    .is_empty()
        })?;
        assert!(settings::load().ai.instructions.is_empty());
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_choose_separate_models_for_titles_and_inline_edits(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let address = app.service(Vec::new(), cx)?;
        let first = local("主模型", &address, "large");
        let title = local("起标题", &address, "fast");
        let inline = local("编写", &address, "sql");
        ai::save(first.clone(), "")?;
        ai::save(title.clone(), "")?;
        let saved = ai::save(inline.clone(), "")?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&saved, cx));
        })?;
        app.click("preferences", cx)?;
        app.click("settings-page-ai", cx)?;
        app.click("ai-context-show", cx)?;
        app.press_control("ai-thread-summary-model", cx)?;
        let item = |p: &ai::Profile| format!("{} · {} · {}", p.name, p.model, p.host());
        app.point_at(&item(&title), cx, super::click_position)?;
        app.wait_for("对话标题模型 起标题", cx)?;
        app.click("ai-inline-show", cx)?;
        app.press_control("ai-inline-model", cx)?;
        app.point_at(&item(&inline), cx, super::click_position)?;
        app.wait_for("行内首选模型 编写", cx)?;
        let saved = settings::load().ai;
        assert_eq!(saved.thread_summary_model(), Some(&title));
        assert_eq!(saved.inline_model(), Some(&inline));
        assert_eq!(saved.default_profile(), Some(&first));
        app.click("ai-context-show", cx)?;
        app.press_control("ai-thread-summary-model", cx)?;
        app.point_at("跟随当前对话", cx, super::click_position)?;
        app.wait_for("对话标题模型 跟随当前对话", cx)?;
        assert!(settings::load().ai.thread_summary_model().is_none());
        Ok(())
    })
    .await;
}

//! The AI settings, against a local service.
use anyhow::Context as _;
use gpui_kit::{
    ScrollDelta, TestAppContext, point, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};

use super::{App, with_cities};
use crate::{
    ai::{
        external::{Kind, managed},
        testing::{Step, reply, serve},
    },
    config::{dirs::skills_dir, settings},
    studio::{agent::skill::testing::install, assistant::Actions, library::Library},
};

impl App {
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

    /// Moves the focus with Tab until the control has it, then presses Enter.
    fn press_control(&self, id: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        let id = id.to_owned();
        for _ in 0..60 {
            let name = id.clone();
            let there = self.act(cx, |window, _| {
                let element = window.try_find(gpui_kit::SharedString::from(name));
                element.is_some_and(|e| e.focused() == Some(true) && e.disabled() != Some(true))
            })?;
            self.act(cx, |window, cx| {
                window.press(if there { "enter" } else { "tab" }, cx);
            })?;
            if there {
                return Ok(());
            }
        }
        anyhow::bail!("Tab does not reach {id}")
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
        // The assistant that is open offers it without a restart.
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.dismiss_overlay(w, cx));
        })?;
        app.click("inline-actions", cx)?;
        app.wait_for("检查命名", cx)?;
        app.point_at("管理操作…", cx, super::click_position)?;
        app.click("ai-action-edit-检查命名", cx)?;
        app.click("ai-action-remove", cx)?;
        app.wait_for("确认删除“检查命名”", cx)?;
        app.click("ai-action-remove", cx)?;
        app.wait("the deletion", cx, |_, _| {
            saved_actions().is_ok_and(|a| a.custom.is_empty() && a.pinned.is_empty())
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

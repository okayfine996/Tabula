//! The AI settings and the replies of the assistant, against a local service.
use std::{
    thread::sleep,
    time::{Duration, Instant},
};

use gpui_kit::{
    ScrollDelta, TestAppContext, point, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use tokio::sync::oneshot;

use super::{super::studio::Page, App, with_cities};
use crate::{
    ai::testing::{Step, answer, finish, head, reply, serve, text},
    config::{
        ai::{Profile, testing},
        settings,
    },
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

    fn use_models(&self, models: Vec<Profile>, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.act(cx, |_, cx| {
            self.workspace.update(cx, |s, cx| {
                s.settings_snapshot.ai = testing::settings(models);
                s.offer_ai_models(cx);
            });
        })
    }

    /// Opens the assistant, asks and confirms the preview.
    fn ask(&self, question: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.wait("the input", cx, |window, _| {
            window.try_find("ai-review").is_some()
        })?;
        self.enter("助手问题", question, cx)?;
        self.click("ai-review", cx)?;
        self.click("ai-send", cx)
    }

    fn open_assistant(&self, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.act(cx, |window, cx| {
            self.workspace
                .update(cx, |s, cx| s.show_tool(Page::Assistant, None, window, cx));
        })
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
async fn test_should_show_a_reply_as_it_arrives_and_keep_it_when_stopped(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (more, signal) = oneshot::channel();
        let (closed, left) = oneshot::channel();
        let script = vec![
            head("200 OK"),
            text("第一段"),
            Step::Wait(signal),
            text("第二段"),
            Step::UntilClosed(closed),
        ];
        let address = app.service(vec![script], cx)?;
        app.use_models(vec![testing::local("本机", &address, "model")], cx)?;
        app.open_assistant(cx)?;
        app.ask("有哪些城市", cx)?;
        app.wait_for("第一段", cx)?;
        assert!(!app.act(cx, |window, _| shows(window, "第二段"))?);
        assert!(more.send(()).is_ok());
        app.wait_for("第一段第二段", cx)?;
        app.click("cancel-task", cx)?;
        app.wait_for("回复不完整", cx)?;
        app.workspace
            .read_with(cx, |s, _| s.runtime.clone())
            .block_on(left)?;
        app.wait("the reply", cx, |window, _| {
            shows(window, "第一段第二段") && window.try_find("ai-copy").is_some()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_say_which_names_of_a_reply_are_missing(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let sql = "```sql\nSELECT id FROM city\n```\n```sql\nSELECT id FROM towns\n```";
        let address = app.service(vec![answer(&[sql])], cx)?;
        app.use_models(vec![testing::local("本机", &address, "model")], cx)?;
        app.open_assistant(cx)?;
        app.ask("有哪些城市", cx)?;
        app.wait_for("SQL 1 · 表和列都已找到", cx)?;
        app.wait_for("SQL 2 · 1 个名称没有找到：towns", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_ask_with_the_keyboard_only(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let address = app.service(vec![answer(&["第一个回复"]), answer(&["第二个回复"])], cx)?;
        app.use_models(vec![testing::local("本机", &address, "model")], cx)?;
        app.open_assistant(cx)?;
        app.wait("the input", cx, |window, _| {
            window.try_find("ai-review").is_some()
        })?;
        app.enter("助手问题", "有哪些城市", cx)?;
        // Tab leaves the input: the model, then the preview.
        app.keys(&["tab", "tab", "enter"], cx)?;
        app.wait("the preview", cx, |window, _| {
            window.try_find("ai-send").is_some()
        })?;
        app.keys(&["tab", "tab", "enter"], cx)?;
        app.wait_for("第一个回复", cx)?;
        app.wait("the end of the reply", cx, |window, _| {
            window.try_find("ai-copy").is_some()
        })?;
        app.enter("助手问题", "还有吗", cx)?;
        app.keys(&["secondary-enter"], cx)?;
        app.wait("the second preview", cx, |window, _| {
            window.try_find("ai-send").is_some()
        })?;
        app.keys(&["tab", "tab", "enter"], cx)?;
        app.wait_for("第二个回复", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_choose_the_tables_a_question_names(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let address = app.service(vec![answer(&["ok"])], cx)?;
        app.use_models(vec![testing::local("本机", &address, "model")], cx)?;
        app.open_assistant(cx)?;
        app.wait("the input", cx, |window, _| {
            window.try_find("ai-review").is_some()
        })?;
        app.enter("助手问题", "每个 city 有多少人", cx)?;
        app.wait_for("已选 1 张表", cx)?;
        app.click("ai-tables", cx)?;
        app.click("pick-clear", cx)?;
        app.click("ai-tables-ok", cx)?;
        app.enter("助手问题", "列出 cities 的名称", cx)?;
        app.wait_for("选表结构", cx)?;
        // The user removed it, so a new question does not bring it back.
        for _ in 0..40 {
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(10));
        }
        assert!(app.act(cx, |window, _| shows(window, "选表结构"))?);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_finish_one_model_when_the_other_fails(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let bad = app.service(vec![reply("500 Internal Server Error", "no")], cx)?;
        let good = app.service(vec![answer(&["完整", "回复"])], cx)?;
        let models = vec![
            testing::local("坏的", &bad, "model"),
            testing::local("好的", &good, "model"),
        ];
        app.use_models(models, cx)?;
        app.open_assistant(cx)?;
        app.click("ai-compare", cx)?;
        app.ask("有哪些城市", cx)?;
        app.wait_for("完整回复", cx)?;
        assert!(!app.act(cx, |window, _| shows(window, "回复不完整"))?);
        app.act(cx, |window, cx| {
            window.click(("ai-model-select", 0_usize), cx)
        })?;
        app.wait_for("请求失败", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_stay_where_the_user_scrolled(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (more, signal) = oneshot::channel();
        let (end, ended) = oneshot::channel();
        let lines = |from: usize| {
            (from..from + 200)
                .map(|n| format!("line {n}\n"))
                .collect::<String>()
        };
        let script = vec![
            head("200 OK"),
            text(&lines(1000)),
            Step::Wait(signal),
            text(&lines(2000)),
            Step::Wait(ended),
            finish("stop"),
        ];
        let address = app.service(vec![script], cx)?;
        app.use_models(vec![testing::local("本机", &address, "model")], cx)?;
        app.open_assistant(cx)?;
        app.ask("很长的回复", cx)?;
        app.wait_for("line 1199", cx)?;
        app.act(cx, |window, cx| {
            let up = ScrollDelta::Pixels(point(px(0.), px(2_000.)));
            window.scroll("ai-reply", up, cx);
        })?;
        app.wait("the earlier lines", cx, |window, _| {
            !shows(window, "line 1199")
        })?;
        assert!(more.send(()).is_ok());
        app.wait("the button to the end", cx, |window, _| {
            window.try_find_by_label("回到最新内容").is_some()
        })?;
        // Both sides of the arrival look the same, so give the lines time to arrive.
        for _ in 0..10 {
            cx.run_until_parked();
            sleep(Duration::from_millis(20));
            cx.executor().advance_clock(Duration::from_millis(50));
        }
        assert!(!app.act(cx, |window, _| shows(window, "line 2199"))?);
        assert!(end.send(()).is_ok());
        app.wait("the end of the reply", cx, |window, _| {
            window.try_find("ai-copy").is_some()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_close_the_connection_when_the_panel_is_released(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (closed, left) = oneshot::channel();
        let script = vec![head("200 OK"), text("part"), Step::UntilClosed(closed)];
        let address = app.service(vec![script], cx)?;
        app.use_models(vec![testing::local("本机", &address, "model")], cx)?;
        app.open_assistant(cx)?;
        app.ask("有哪些城市", cx)?;
        app.wait_for("part", cx)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                s.release_tools(cx);
                cx.notify();
            });
        })?;
        app.workspace
            .read_with(cx, |s, _| s.runtime.clone())
            .block_on(left)?;
        Ok(())
    })
    .await;
}

/// The design asks for 200 rows per second up to 1 MiB, which is 10 rows for each redraw. The time
/// covers the update, the layout of the whole window and one extra frame of the test. It has to
/// stay below half of the 50 ms between two redraws, so that input is never held up.
#[gpui_kit::test]
#[ignore = "Measures the time. Run it in a release build"]
async fn test_should_redraw_a_long_reply_quickly(cx: &mut TestAppContext) {
    const SIZES: usize = 5;
    const REDRAWS: usize = 20;
    with_cities(cx, |app, cx| {
        let row = "一行回复的内容，大约一百字节长。0123456789 abcdefghij 0123456789 abcdefghij\n";
        let piece = 1024 * 1024 / SIZES / row.len();
        let count = SIZES * (REDRAWS + 1);
        let (gates, waits): (Vec<_>, Vec<_>) = (0..count).map(|_| oneshot::channel()).unzip();
        let mut script = vec![head("200 OK")];
        for (index, wait) in waits.into_iter().enumerate() {
            let rows = if index % (REDRAWS + 1) == 0 {
                piece - 10 * REDRAWS
            } else {
                10
            };
            script.push(Step::Wait(wait));
            script.push(text(&row.repeat(rows)));
        }
        let address = app.service(vec![script], cx)?;
        app.use_models(vec![testing::local("本机", &address, "model")], cx)?;
        app.open_assistant(cx)?;
        app.ask("写一篇长文", cx)?;
        let mut gates = gates.into_iter();
        for size in 1..=SIZES {
            let mut times = Vec::new();
            for gate in gates.by_ref().take(REDRAWS + 1) {
                assert!(gate.send(()).is_ok());
                sleep(Duration::from_millis(10));
                let start = Instant::now();
                cx.executor().advance_clock(Duration::from_millis(50));
                app.act(cx, |_, _| ())?;
                times.push(start.elapsed());
            }
            times.remove(0);
            times.sort();
            let start = Instant::now();
            app.act(cx, |_, _| ())?;
            let idle = start.elapsed();
            let (median, slowest) = (times[REDRAWS / 2], times[REDRAWS - 1]);
            let rows = size * piece;
            eprintln!("{rows} rows: median {median:?}, slowest {slowest:?}, no change {idle:?}");
            assert!(median < Duration::from_millis(25));
        }
        Ok(())
    })
    .await;
}

//! Conversations with the agent, against a local service and a real SQLite file.
use std::{
    fs::{create_dir_all, read_to_string},
    path::Path,
    time::{Duration, Instant},
};

use anyhow::Context as _;
use gpui_kit::{
    App as GuiApp, ClipboardEntry, ClipboardItem, Entity, ExternalPaths, Focusable as _,
    InputEvent as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point, Role,
    SystemNotificationResponse, TestAppContext, VisualTestContext, WeakEntity, Window,
    component::WindowExt as _,
    point, px, size,
    test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _},
};
use serde_json::json;
use tokio::sync::oneshot;

use super::{
    super::{
        agent::{Agent, Ask},
        ai_input::{Attach, Mention as _},
    },
    App,
    ai_settings::shows,
    inline::FIXED,
    with_cities,
};
#[cfg(unix)]
use crate::ai::testing::model_adapter;
use crate::{
    ai::{
        Effort, GenerationMode,
        external::Kind,
        journal,
        picture::testing::png,
        testing::{Step, answer, call, finish, head, reply, serve, text},
    },
    config::{
        ai::{
            self, AiSettings, ExternalAgent,
            agent_profiles::{self, AgentProfile, Id, Tools},
            instructions::{Audience, Instruction, Scope as InstructionScope},
            testing,
        },
        connection::ConnectionConfig,
        dirs::project_dirs,
    },
    i18n::count_text,
    local_file::write_atomic,
    state::{ConversationTarget, SavedConversation},
};

const SEEN: &str = "城市在 city 表中。\n```sql\nSELECT name FROM city;\n```";

fn double_click_at(w: &mut Window, position: Point<Pixels>, cx: &mut GuiApp) {
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    let down = MouseDownEvent {
        button,
        position,
        modifiers,
        click_count: 2,
        first_mouse: false,
    };
    w.dispatch_event(down.to_platform_input(), cx);
    let up = MouseUpEvent {
        button,
        position,
        modifiers,
        click_count: 2,
    };
    w.dispatch_event(up.to_platform_input(), cx);
}

fn describe() -> Vec<Step> {
    let arguments = json!({"tables": ["city"]}).to_string();
    let call = call(0, "describe_tables", &arguments);
    vec![head("200 OK"), call, finish("tool_calls")]
}

/// The user has agreed and does not want a preview.
pub(super) fn agreed(
    address: &str,
    connection: &ConnectionConfig,
    _: &str,
) -> anyhow::Result<AiSettings> {
    let models = testing::quiet(vec![testing::local("本机", address, "model")]);
    let host = address.trim_end_matches("/v1");
    Ok(models.agreed_agent(connection, host))
}

fn enabled_background(
    address: &str,
    connection: &ConnectionConfig,
    environment: &str,
) -> anyhow::Result<AiSettings> {
    Ok(agreed(address, connection, environment)?.background_activity(true))
}

impl App {
    /// Uses a service with these replies and marks the connection with an environment.
    pub(super) fn agent_answers(
        &self,
        scripts: Vec<Vec<Step>>,
        environment: &str,
        cx: &mut TestAppContext,
        models: impl FnOnce(&str, &ConnectionConfig, &str) -> anyhow::Result<AiSettings>,
    ) -> anyhow::Result<()> {
        let address = self.service(scripts, cx)?;
        let mut config = self
            .workspace
            .read_with(cx, |s, _| {
                s.session.active.as_ref().map(|a| a.config.clone())
            })
            .context("missing test connection")?;
        config.environment = environment.to_owned();
        let models = models(&address, &config, environment)?;
        let id = config.id;
        self.act(cx, |_, cx| {
            self.workspace.update(cx, |s, cx| {
                let saved = s.configs.iter_mut().filter(|config| config.id == id);
                let active = s.session.active.as_mut().map(|active| &mut active.config);
                for config in saved.chain(active) {
                    config.environment = environment.to_owned();
                }
                s.settings_snapshot.ai = models;
                cx.notify();
            });
        })
    }

    pub(super) fn ask_agent(&self, question: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.keys(&["secondary-shift-a"], cx)?;
        self.go_on(question, cx)
    }

    pub(super) fn go_on(&self, question: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        let question = question.to_owned();
        // This helper starts a fresh turn. Enter while busy queues a follow-up.
        self.wait("the end of the last question", cx, |w, _| {
            w.try_find("agent-send").is_some()
        })?;
        self.act(cx, |w, cx| w.input(&question, cx))?;
        self.keys(&["enter"], cx)
    }

    fn message_menu(&self, message: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.act(cx, |w, cx| -> anyhow::Result<()> {
            // The title may also show the first question.
            let row = w
                .find_all_by_role(Role::Paragraph)
                .into_iter()
                .find(|e| e.label() == Some(message) && e.visible())
                .context("missing transcript message")?;
            let place = row.bounds().center();
            w.pointer_down(place, MouseButton::Right, cx);
            w.pointer_up(place, MouseButton::Right, cx);
            Ok(())
        })??;
        self.wait_for("跳到最近的提问", cx)
    }

    fn click_step(&self, id: &'static str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.act(cx, |w, cx| w.click((id, 1_usize), cx))
    }

    /// Put one distinguishable conversation just beyond the first history page.
    fn fill_history(&self, cx: &TestAppContext) -> anyhow::Result<()> {
        let (state, target) = self.workspace.read_with(cx, |s, _| {
            let target = s
                .session
                .active
                .as_ref()
                .map(|a| ConversationTarget::from(&a.config));
            (s.state.clone(), target)
        });
        let mut saved = SavedConversation {
            target: target.context("missing database")?,
            title: "旧城人口统计".into(),
            body: json!({"format": 2, "entries": [
                {"question": "旧城有多少人？"}, {"text": "已归档的人口数据。"}
            ]})
            .to_string(),
        };
        state.save_conversation(None, &saved)?;
        for n in 1..=50 {
            saved.title = format!("新建区域 {n}");
            state.save_conversation(None, &saved)?;
        }
        Ok(())
    }

    pub(super) fn agent(&self, cx: &TestAppContext) -> anyhow::Result<Entity<Agent>> {
        let last = self
            .workspace
            .read_with(cx, |s, _| s.agents.last().and_then(|agent| agent.upgrade()));
        last.ok_or_else(|| anyhow::anyhow!("no conversation is open"))
    }

    pub(super) fn agent_input(&self, cx: &TestAppContext) -> anyhow::Result<String> {
        Ok(self.agent(cx)?.read_with(cx, |s, cx| s.typed(cx)))
    }
}

#[gpui_kit::test]
async fn test_should_go_back_to_the_same_agent_draft_from_sql(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.wait_for("SQL 编辑器", cx)?;
        for width in [1440., 900.] {
            cx.simulate_window_resize(app.window, size(px(width), px(700.)));
            cx.run_until_parked();
            app.keys(&["secondary-?"], cx)?;
            app.wait_for("Agent 问题", cx)?;
            app.act(cx, |w, cx| w.input("未发送的问题", cx))?;
            let original = app.agent(cx)?;
            app.keys(&["secondary-n"], cx)?;
            app.act(cx, |w, cx| w.input("另一个草稿", cx))?;
            app.keys(&["ctrl-tab"], cx)?;
            app.wait_for("搜索对话", cx)?;
            app.act(cx, |w, cx| w.input("未发送", cx))?;
            app.wait_for("未发送的问题", cx)?;
            app.keys(&["enter"], cx)?;
            app.wait("the draft selected from history", cx, |w, _| {
                w.find_by_label("Agent 问题").value() == Some("未发送的问题")
            })?;
            app.keys(&["secondary-?"], cx)?;
            app.wait("back to the query", cx, |w, cx| {
                app.workspace
                    .read(cx)
                    .input
                    .as_ref()
                    .is_some_and(|editor| editor.focus_handle(cx).is_focused(w))
            })?;
            app.click("workspace-agent", cx)?;
            app.wait("the same draft after the shortcut", cx, |w, _| {
                w.elements().iter().any(|e| {
                    e.label() == Some("Agent 问题")
                        && e.value() == Some("未发送的问题")
                        && e.focused() == Some(true)
                })
            })?;
            app.act(cx, |w, cx| w.input("。", cx))?;
            assert_eq!(
                original.read_with(cx, |s, cx| s.typed(cx)),
                "未发送的问题。"
            );
            assert_eq!(
                app.workspace.read_with(cx, |s, _| s
                    .agents
                    .iter()
                    .filter_map(WeakEntity::upgrade)
                    .count()),
                2
            );
            drop(original);
            app.keys(&["secondary-w"], cx)?;
            app.wait_for("另一个草稿", cx)?;
            app.click("agent-close", cx)?;
            app.wait("both conversations closed", cx, |w, _| {
                w.try_find("agent").is_none()
            })?;
        }
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_quote_selected_sql_without_sending_or_replacing_a_draft(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let mut host = String::new();
        app.agent_answers(Vec::new(), "dev", cx, |address, id, env| {
            host = address.trim_end_matches("/v1").to_owned();
            agreed(address, id, env)
        })?;
        // The send log is process-wide, including other tests in a cargo test run.
        let last_sent = || {
            journal::records()
                .into_iter()
                .find(|record| record.host == host)
                .map(|record| record.id)
        };
        let before = last_sent();
        let selected = "SELECT name FROM city";
        let prefix = "SELECT 1;\n";
        let sql = format!("{prefix}{selected} WHERE id > 1;\nSELECT 3;");
        app.write(&sql, 3, cx)?;
        app.keys(&["secondary->"], cx)?;
        app.wait_for("SELECT 1", cx)?;
        assert!(has_mark(app, "@编辑器中的 SQL", cx)?);
        let original = app.agent(cx)?;
        app.act(cx, |w, cx| w.input("解释这两条语句", cx))?;
        app.keys(&["secondary-a", "secondary-?"], cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("SQL editor")?;
        app.act(cx, |_, cx| {
            let range = prefix.len()..prefix.len() + selected.len();
            editor.update(cx, |editor, cx| editor.set_selected_range(range, cx));
        })?;
        app.keys(&["secondary->"], cx)?;
        app.wait("only the selected SQL", cx, |w, _| {
            w.elements().iter().any(|e| e.label() == Some(selected))
        })?;
        assert_eq!(app.agent(cx)?, original);
        assert_eq!(original.read_with(cx, |s, cx| s.marks(cx)).len(), 2);
        assert!(app.agent_input(cx)?.contains("解释这两条语句"));
        assert_eq!(app.sql(cx), sql);
        assert!(!original.read_with(cx, |s, _| s.is_working()));
        assert_eq!(last_sent(), before);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_sql_from_a_different_database_out_of_the_thread(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.write("SELECT name FROM city;", 5, cx)?;
        app.keys(&["secondary-?"], cx)?;
        let original = app.agent(cx)?;
        app.act(cx, |w, cx| {
            w.input("保留这份草稿", cx);
            app.workspace.update(cx, |s, cx| {
                if let Some(active) = s.session.active.as_mut() {
                    active.config = ConnectionConfig::demo();
                }
                cx.notify();
            });
        })?;
        app.keys(&["secondary->"], cx)?;
        app.wait_for("此连接没有可引用的 SQL", cx)?;
        assert_eq!(app.agent(cx)?, original);
        assert_eq!(app.agent_input(cx)?, "保留这份草稿");
        assert!(!has_mark(app, "@编辑器中的 SQL", cx)?);
        app.act(cx, |w, cx| w.input(" @query:", cx))?;
        app.wait_for("没有匹配的上下文", cx)?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_return_to_the_agent_draft_after_workspace_settings(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("草稿", cx))?;
        app.keys(&["secondary-,"], cx)?;
        app.wait_for("SQL 编辑器字体", cx)?;
        app.keys(&["escape"], cx)?;
        app.act(cx, |w, cx| w.input("继续", cx))?;
        assert_eq!(app.agent_input(cx)?, "草稿继续");
        app.keys(&["secondary-alt-p"], cx)?;
        app.wait("the tools page", cx, |w, _| {
            w.try_find("ai-edit-connection-rules").is_some()
        })?;
        app.keys(&["escape"], cx)?;
        app.act(cx, |w, cx| w.input("。", cx))?;
        assert_eq!(app.agent_input(cx)?, "草稿继续。");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_open_rules_for_the_thread_even_when_the_sidebar_moves(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        let original = app
            .agent(cx)?
            .read_with(cx, |s, _| s.connection().id.clone());
        app.act(cx, |w, cx| {
            w.input("这个问题稍后发送", cx);
            app.workspace.update(cx, |s, cx| {
                if let Some(active) = s.session.active.as_mut() {
                    active.config = ConnectionConfig::demo();
                }
                cx.notify();
            });
        })?;
        app.click("agent-level", cx)?;
        app.point_at("工具与权限…", cx, super::click_position)?;
        app.click("ai-edit-connection-rules", cx)?;
        app.wait_for("运行只读查询 · 每次询问", cx)?;
        assert_eq!(
            app.workspace
                .read_with(cx, |s, _| s.editing_connection_id.clone()),
            Some(original)
        );
        app.keys(&["escape"], cx)?;
        app.act(cx, |w, cx| w.input("。", cx))?;
        assert_eq!(app.agent_input(cx)?, "这个问题稍后发送。");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_open_agent_in_the_query_tab_bar_when_requested(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.wait_for("SQL 编辑器", cx)?;
        app.keys(&["secondary-shift-a", "secondary-alt-c"], cx)?;
        app.click("ai-agent-dock", cx)?;
        app.point_at("查询标签栏", cx, super::click_position)?;
        app.wait("the tab preference", cx, |_, cx| {
            app.workspace.read(cx).settings_snapshot.ai.dock == ai::AgentDock::Tab
        })?;
        app.keys(&["escape"], cx)?;
        app.wait_for("SQL 编辑器", cx)?;
        app.keys(&["secondary-w"], cx)?;
        app.wait("agent closed", cx, |w, _| w.try_find("agent").is_none())?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.wait("the new thread next to the query tab", cx, |w, _| {
            w.try_find("agent").is_some() && !shows(w, "SQL 编辑器")
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_share_one_agent_pane_beside_sql_and_use_tabs_in_a_narrow_window(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.wait_for("SQL 编辑器", cx)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.wait("a thread beside the query", cx, |w, _| {
            w.try_find("agent").is_some() && shows(w, "SQL 编辑器")
        })?;
        let first = app.act(cx, |w, _| w.find("agent").bounds())?;
        app.act(cx, |w, cx| w.input("保留内容", cx))?;
        app.keys(&["secondary-n"], cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find_all("agent").len(), 1);
            assert_eq!(w.find("agent").bounds().size.width, first.size.width);
            assert!(shows(w, "SQL 编辑器"));
        })?;
        app.click("agent-zoom", cx)?;
        app.wait("expanded panel", cx, |w, _| {
            !shows(w, "SQL 编辑器") && w.find("agent").bounds().size.width > first.size.width
        })?;
        app.click("agent-zoom", cx)?;
        app.wait_for("SQL 编辑器", cx)?;
        app.keys(&["secondary-w"], cx)?;
        app.wait_for("保留内容", cx)?;
        app.click("agent-close", cx)?;
        app.wait("the full width query", cx, |w, _| {
            w.try_find("agent").is_none()
        })?;
        cx.simulate_window_resize(app.window, size(px(900.), px(600.)));
        cx.run_until_parked();
        app.wait_for("SQL 编辑器", cx)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.wait("a tab in a narrow window", cx, |w, _| {
            w.try_find("agent").is_some() && !shows(w, "SQL 编辑器")
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_completions_next_to_the_caret_without_moving_the_editor(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["回答"])], "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        let editor = app.act(cx, |w, _| w.find_by_label("Agent 问题").bounds())?;
        app.act(cx, |w, cx| w.input("/", cx))?;
        app.wait_for("/model", cx)?;
        app.act(cx, |w, _| {
            let menu = w.find("agent-commands").bounds();
            assert_eq!(w.find_by_label("Agent 问题").bounds(), editor);
            assert!(menu.bottom() < editor.center().y);
            assert!(menu.size.width < editor.size.width);
        })?;
        app.click("agent-slash-model", cx)?;
        app.wait_for("搜索模型或提供商", cx)?;
        app.keys(&["escape"], cx)?;
        assert!(app.agent_input(cx)?.is_empty());
        app.go_on("城市", cx)?;
        app.wait_for("回答", cx)?;
        app.act(cx, |w, cx| w.input("@ci", cx))?;
        app.wait_for("city · 表", cx)?;
        app.act(cx, |w, _| {
            let menu = w.find("agent-mentions").bounds();
            let editor = w.find_by_label("Agent 问题").bounds();
            assert!(menu.bottom() < editor.center().y);
        })?;
        app.point_at("city · 表", cx, super::click_position)?;
        assert!(has_mark(app, "@city", cx)?);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_recheck_permissions_before_advancing_the_queue(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (release, waiting) = oneshot::channel();
        let delayed = vec![
            head("200 OK"),
            text("第一轮"),
            Step::Wait(waiting),
            finish("stop"),
        ];
        app.agent_answers(vec![delayed, answer(&["第二轮"])], "dev", cx, agreed)?;
        app.ask_agent("第一题", cx)?;
        app.wait_for("第一轮", cx)?;
        app.act(cx, |w, cx| w.input("第二题", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("排队中", cx)?;
        app.click("agent-level", cx)?;
        app.keys(&["up", "enter"], cx)?;
        app.wait_for("权限：仅结构", cx)?;
        release
            .send(())
            .map_err(|_| anyhow::anyhow!("server stopped"))?;
        app.wait_for("模型或权限已更改", cx)?;
        app.click("agent-resume-queue", cx)?;
        app.wait_for("队列已暂停", cx)?;
        app.act(cx, |w, cx| w.click(("agent-edit-queued", 1_u64), cx))?;
        assert_eq!(app.agent_input(cx)?, "第二题");
        app.keys(&["enter"], cx)?;
        app.wait_for("第二轮", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_find_an_unnamed_draft_and_reopen_its_completion_at_the_same_prefix(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        let original = app.agent(cx)?;
        app.act(cx, |w, cx| w.input("城市人口 ", cx))?;
        app.click("agent-context", cx)?;
        app.click("agent-choice-Quote", cx)?;
        app.wait_for("city · 表", cx)?;
        assert_eq!(app.agent_input(cx)?, "城市人口 @");
        app.keys(&["escape"], cx)?;
        app.click("agent-context", cx)?;
        app.click("agent-choice-Quote", cx)?;
        app.wait_for("city · 表", cx)?;
        app.keys(&["escape", "secondary-n", "ctrl-tab"], cx)?;
        app.wait_for("草稿 · 城市人口", cx)?;
        app.act(cx, |w, cx| w.input("人口", cx))?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |w, cx| w.input("ci", cx))?;
        assert_eq!(original.read_with(cx, |s, cx| s.typed(cx)), "城市人口 @ci");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_revise_a_message_without_resending_files_or_losing_a_draft(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(
            vec![answer(&["原始回复"]), answer(&["追问回复"])],
            "dev",
            cx,
            agreed,
        )?;
        app.keys(&["secondary-shift-a"], cx)?;
        let path = app.folder.path().join("notes.csv");
        write_atomic(&path, b"name,value\nfirst,42\n")?;
        app.agent(cx)?
            .update(cx, |s, cx| s.attach_paths(vec![path], cx));
        app.wait("attachment", cx, |w, _| {
            w.try_find("agent-file-notes.csv").is_some()
        })?;
        app.act(cx, |w, cx| w.input("查看 @ci", cx))?;
        app.wait_for("city · 表", cx)?;
        app.keys(&["tab"], cx)?;
        let original = app.agent_input(cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("原始回复", cx)?;
        app.wait("editable message", cx, |w, _| {
            w.try_find("agent-send").is_some()
        })?;
        let shown = format!("{}\n附件：notes.csv", original.trim());
        app.point_at(&shown, cx, super::click_position)?;
        assert_eq!(app.agent_input(cx)?, original);
        assert!(has_mark(app, "@city", cx)?);
        app.act(cx, |w, cx| {
            assert!(w.try_find("agent-file-notes.csv").is_none());
            w.input(" 再问一次", cx);
        })?;
        let draft = app.agent_input(cx)?;
        assert_eq!(draft, format!("{original} 再问一次"));
        app.point_at(&shown, cx, super::click_position)?;
        assert_eq!(app.agent_input(cx)?, draft);
        app.click("agent-send", cx)?;
        app.wait_for("追问回复", cx)?;
        app.wait_for("原始回复", cx)?;
        app.wait("the original question remains", cx, |w, _| {
            w.try_find_by_label(&shown).is_some()
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_copy_one_message_or_the_whole_thread_from_the_context_menu(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["第一条回复"])], "dev", cx, agreed)?;
        app.ask_agent("第一条问题", cx)?;
        app.wait_for("第一条回复", cx)?;
        for (message, action) in [
            ("第一条回复", "复制这条回复"),
            ("第一条问题", "复制这条问题"),
            ("第一条回复", "复制对话为 Markdown"),
        ] {
            app.message_menu(message, cx)?;
            app.point_at(action, cx, super::click_position)?;
            let text = cx
                .update(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
                .context("empty clipboard")?;
            if action == "复制对话为 Markdown" {
                assert!(text.contains("## 你\n\n第一条问题"));
                assert!(text.contains("## Agent\n\n第一条回复"));
            } else {
                assert_eq!(text, message);
            }
            assert!(app.agent_input(cx)?.is_empty());
        }
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_open_a_read_only_transcript_without_touching_sql_or_the_draft(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["可见的回复"])], "dev", cx, agreed)?;
        let sql = "SELECT name FROM city;";
        app.write(sql, 2, cx)?;
        app.ask_agent("可见的问题", cx)?;
        app.wait_for("可见的回复", cx)?;
        app.act(cx, |w, cx| w.input("未发送的草稿", cx))?;
        app.message_menu("可见的回复", cx)?;
        app.point_at("以 Markdown 打开对话", cx, super::click_position)?;
        app.wait_for("对话快照 · 只读", cx)?;
        app.keys(&["secondary-enter", "secondary-shift-enter"], cx)?;
        app.click("transcript-copy", cx)?;
        let text = cx
            .update(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .context("empty transcript")?;
        assert!(text.contains("## Agent\n\n可见的回复"));
        assert!(!text.contains("未发送的草稿"));
        app.click("transcript-close", cx)?;
        app.wait("closed snapshot", cx, |w, _| {
            w.try_find("transcript-copy").is_none()
        })?;
        assert_eq!(app.sql(cx), sql);
        assert_eq!(app.agent_input(cx)?, "未发送的草稿");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_fork_before_a_question_without_sending_or_carrying_later_answers(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(
            vec![
                answer(&["第一条回答"]),
                answer(&["以后才有的内容"]),
                answer(&["分支中的回答"]),
            ],
            "dev",
            cx,
            agreed,
        )?;
        app.ask_agent("先说城市", cx)?;
        app.wait_for("第一条回答", cx)?;
        app.go_on("再说数量", cx)?;
        app.wait_for("以后才有的内容", cx)?;
        let original = app.agent(cx)?;
        app.wait("the completed second answer", cx, |_, cx| {
            !original.read(cx).is_working()
        })?;
        app.act(cx, |w, cx| w.input("原来的草稿", cx))?;
        app.message_menu("再说数量", cx)?;
        app.point_at("在分支中编辑问题", cx, super::click_position)?;
        app.wait_for("分支 · 先说城市", cx)?;
        assert_ne!(app.agent(cx)?, original);
        assert_eq!(app.agent_input(cx)?, "再说数量");
        app.act(cx, |w, cx| w.input("和名称", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("分支中的回答", cx)?;
        let request = journal::records()
            .into_iter()
            .filter_map(|r| Some(r.sent?.transcript()))
            .find(|text| text.contains("再说数量和名称"))
            .context("missing fork request")?;
        assert!(request.contains("第一条回答"));
        assert!(!request.contains("以后才有的内容"));
        assert!(!request.contains("原来的草稿"));
        assert_eq!(original.read_with(cx, |s, cx| s.typed(cx)), "原来的草稿");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_preview_a_generation_of_the_title_without_the_draft(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(
            vec![answer(&["共三个城市。"]), answer(&["城市数量统计"])],
            "dev",
            cx,
            agreed,
        )?;
        app.ask_agent("帮我数一下城市", cx)?;
        app.wait("the first reply", cx, |w, _| {
            shows(w, "共三个城市。") && w.try_find("agent-send").is_some()
        })?;
        app.act(cx, |w, cx| w.input("未发送的敏感草稿", cx))?;
        let requests = app.count_new_requests(cx)?;
        app.click("agent-more", cx)?;
        app.click("agent-choice-GenerateTitle", cx)?;
        app.wait_for("生成标题", cx)?;
        app.keys(&["escape"], cx)?;
        assert_eq!(requests(), 0);
        app.click("agent-more", cx)?;
        app.click("agent-choice-GenerateTitle", cx)?;
        app.click("agent-generate-title", cx)?;
        app.wait_for("城市数量统计", cx)?;
        let naming = journal::records()
            .into_iter()
            .filter_map(|record| record.sent)
            .map(|outbound| outbound.transcript())
            .find(|text| text.contains("共三个城市。"))
            .context("missing title generation")?;
        assert!(naming.contains("帮我数一下城市"));
        assert!(!naming.contains("未发送的敏感草稿"));
        assert_eq!(app.agent_input(cx)?, "未发送的敏感草稿");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_use_the_dedicated_title_model_without_switching_the_thread(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let mut host = String::new();
        app.agent_answers(
            vec![
                answer(&["共三个城市。"]),
                answer(&["按城市统计"]),
                answer(&["第二次回复。"]),
            ],
            "dev",
            cx,
            |address, connection, _| {
                let chat = testing::local("对话", address, "large");
                host = chat.host();
                let title = testing::local("标题", address, "small");
                let mut models = testing::quiet(vec![chat, title.clone()]).auto_titles();
                models.choose_title(Some(&title.id))?;
                Ok(models.agreed_agent(connection, address.trim_end_matches("/v1")))
            },
        )?;
        app.ask_agent("统计所有城市", cx)?;
        app.wait_for("按城市统计", cx)?;
        app.go_on("继续", cx)?;
        app.wait("the second complete reply", cx, |w, _| {
            shows(w, "第二次回复。") && w.try_find("agent-send").is_some()
        })?;
        // The send log is shared by the process. Assert this server's sequence,
        // including the return to the original model after the title request.
        let models = journal::records()
            .into_iter()
            .rev()
            .filter(|r| r.host == host)
            .map(|r| r.model)
            .collect::<Vec<_>>();
        assert_eq!(models, ["large", "small", "large"]);
        app.click("agent-more", cx)?;
        app.click("agent-choice-GenerateTitle", cx)?;
        app.wait_for("small", cx)?;
        app.keys(&["escape"], cx)?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_opt_in_to_one_title_request_and_preserve_a_manual_rename(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let (done, closed) = oneshot::channel();
        let delayed = vec![head("200 OK"), text("模型标题"), Step::UntilClosed(done)];
        app.agent_answers(
            vec![
                answer(&["首次回复"]),
                answer(&["城市查询标题"]),
                answer(&["再次回复"]),
                delayed,
            ],
            "dev",
            cx,
            |address, connection, environment| {
                Ok(agreed(address, connection, environment)?.auto_titles())
            },
        )?;
        app.ask_agent("统计城市", cx)?;
        app.wait_for("城市查询标题", cx)?;
        let requests = app.count_new_requests(cx)?;
        app.go_on("再数一次", cx)?;
        app.wait("another answer", cx, |w, _| {
            shows(w, "再次回复") && w.try_find("agent-send").is_some()
        })?;
        assert_eq!(requests(), 1);
        app.click("agent-more", cx)?;
        app.click("agent-choice-GenerateTitle", cx)?;
        app.click("agent-generate-title", cx)?;
        app.wait_for("停止生成标题", cx)?;
        app.wait("named by the model again", cx, |_, _| requests() == 2)?;
        app.click("agent-thread-title", cx)?;
        app.wait_for("对话标题", cx)?;
        app.act(cx, |w, cx| w.input("我自己的名字", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("我自己的名字", cx)?;
        let runtime = app.workspace.read_with(cx, |s, _| s.runtime.clone());
        runtime
            .block_on(async { tokio::time::timeout(Duration::from_secs(4), closed).await })??;
        app.wait_for("我自己的名字", cx)?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_quote_visible_text_without_sending_an_existing_draft(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["先看城市。\n/compact"])], "dev", cx, agreed)?;
        app.ask_agent("有哪些城市？", cx)?;
        app.wait("the first reply", cx, |w, _| {
            shows(w, "/compact") && w.try_find("agent-send").is_some()
        })?;
        app.act(cx, |w, cx| w.input("保留我的问题", cx))?;
        let requests = app.count_new_requests(cx)?;
        app.message_menu("先看城市。\n/compact", cx)?;
        app.point_at("引用到输入框", cx, super::click_position)?;
        assert_eq!(
            app.agent_input(cx)?,
            "保留我的问题\n> 先看城市。\n> /compact\n\n"
        );
        assert_eq!(requests(), 0);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_archive_another_thread_from_the_sidebar_after_confirmation(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["这些是城市。"])], "dev", cx, agreed)?;
        app.ask_agent("列出城市", cx)?;
        app.wait("a completed answer", cx, |w, _| {
            shows(w, "这些是城市。") && w.try_find("agent-send").is_some()
        })?;
        app.keys(&["secondary-alt-j"], cx)?;
        app.click("agent-sidebar-new", cx)?;
        app.wait_for("新建 Tabula Agent 对话", cx)?;
        app.act(cx, |w, cx| w.input("当前草稿", cx))?;
        let draft = app.agent(cx)?;
        app.point_at("归档对话“列出城市”", cx, super::click_position)?;
        app.wait_for("保存并归档", cx)?;
        assert_ne!(app.agent(cx)?, draft);
        app.click("agent-keep-yes", cx)?;
        app.wait_for("继续对话“列出城市”", cx)?;
        assert_eq!(app.agent(cx)?, draft);
        assert_eq!(app.agent_input(cx)?, "当前草稿");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_page_and_search_all_history_without_discarding_sidebar_filters(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.fill_history(cx)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("保留草稿", cx))?;
        app.keys(&["secondary-alt-j"], cx)?;
        app.wait_for("已保存 · 第 1 页", cx)?;
        app.keys(&["pagedown"], cx)?;
        app.wait_for("已保存 · 第 2 页", cx)?;
        app.wait_for("继续对话“旧城人口统计”", cx)?;
        app.click("agent-sidebar-prev", cx)?;
        app.wait_for("已保存 · 第 1 页", cx)?;
        app.act(cx, |w, cx| w.input("旧统", cx))?;
        app.wait_for("继续对话“旧城人口统计”", cx)?;
        app.wait("the filtered sidebar", cx, |w, _| {
            w.try_find("agent-sidebar-next").is_none() && !shows(w, "新建区域 50")
        })?;

        app.click("agent-threads", cx)?;
        app.wait_for("已保存 · 第 1 页", cx)?;
        app.click("agent-history-next", cx)?;
        app.wait_for("已保存 · 第 2 页", cx)?;
        app.keys(&["pageup"], cx)?;
        app.wait_for("已保存 · 第 1 页", cx)?;
        app.act(cx, |w, cx| w.input("区域", cx))?;
        app.keys(&["secondary-a", "backspace"], cx)?;
        app.act(cx, |w, cx| w.input("人口", cx))?;
        app.wait("same old title available in both searches", cx, |w, _| {
            w.find_all_by_role(Role::ListBoxOption)
                .iter()
                .filter(|e| e.label() == Some("继续对话“旧城人口统计”"))
                .count()
                >= 2
        })?;
        app.keys(&["escape"], cx)?;
        app.wait("the sidebar filter survives", cx, |w, _| {
            w.find_by_label("筛选对话").value() == Some("旧统")
        })?;
        assert_eq!(app.agent_input(cx)?, "保留草稿");
        app.click("agent-close-sidebar", cx)?;
        app.click("agent-threads", cx)?;
        app.wait_for("已保存 · 第 1 页", cx)?;
        app.keys(&["pagedown"], cx)?;
        app.wait_for("已保存 · 第 2 页", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("已归档的人口数据。", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_resolve_an_older_thread_only_after_search_and_selection(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.fill_history(cx)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("参考 @thread:", cx))?;
        app.wait_for("新建区域 50 · 已保存的对话", cx)?;
        app.act(cx, |w, cx| w.input("人口", cx))?;
        app.wait_for("旧城人口统计 · 已保存的对话", cx)?;
        app.keys(&["tab"], cx)?;
        app.wait_for("将附带：", cx)?;
        app.click("ai-view-mention-1", cx)?;
        app.wait("only the chosen excerpt", cx, |w, _| {
            w.find_by_label("将发送的内容")
                .value()
                .is_some_and(|s| s.contains("已归档的人口数据"))
        })?;
        app.keys(&["escape"], cx)?;
        assert!(has_mark(app, "@旧城人口统计", cx)?);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_focus_filter_and_archive_the_selected_thread_by_keyboard(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["查阅完成。"])], "dev", cx, agreed)?;
        app.ask_agent("查询旧城", cx)?;
        app.wait("the completed thread", cx, |w, _| {
            shows(w, "查阅完成。") && w.try_find("agent-send").is_some()
        })?;
        app.keys(&["secondary-?", "secondary-alt-;"], cx)?;
        app.wait_for("筛选对话", cx)?;
        assert_eq!(app.workspace.read_with(cx, |s, _| s.agents.len()), 1);
        app.act(cx, |w, cx| w.input("无关", cx))?;
        app.wait_for("没有匹配的对话", cx)?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("旧城", cx))?;
        app.wait("selected the sidebar query", cx, |w, _| {
            w.find_by_label("筛选对话").value() == Some("旧城")
                && w.try_find_by_label("在对话中查找").is_none()
        })?;
        app.keys(&["secondary-g"], cx)?;
        app.wait_for("显示已保存的对话", cx)?;
        app.keys(&["secondary-g"], cx)?;
        app.wait_for("隐藏已保存的对话", cx)?;
        app.keys(&["escape", "escape"], cx)?;
        app.act(cx, |w, cx| w.input("未发送", cx))?;
        app.keys(&["secondary-alt-;", "shift-backspace"], cx)?;
        assert_eq!(app.agent_input(cx)?, "未发送");
        app.act(cx, |w, _| assert!(w.try_find("agent-keep-yes").is_none()))?;
        app.keys(
            &[
                "escape",
                "secondary-a",
                "backspace",
                "secondary-alt-;",
                "shift-backspace",
            ],
            cx,
        )?;
        app.wait_for("保存并归档", cx)?;
        app.click("agent-keep-yes", cx)?;
        app.wait("archived by keyboard", cx, |w, _| {
            w.try_find("agent").is_none()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_resize_the_thread_list_on_either_side_and_restore_its_default(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        cx.simulate_window_resize(app.window, size(px(1440.), px(900.)));
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        let settings = ai::set_dock(ai::AgentDock::Tab)?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&settings, cx))
        })?;
        app.keys(&["secondary-alt-;"], cx)?;
        app.wait_for("筛选对话", cx)?;
        for right in [false, true] {
            let default = 16.try_into()?;
            app.apply_preferences(cx, |prefs| {
                prefs.thread_list_on_right = right;
                prefs.thread_list_width = default;
            })?;
            let edge = |w: &mut Window| {
                let list = w.find("agent-sidebar-list").bounds();
                let x = if right {
                    list.left() + px(1.)
                } else {
                    list.right() - px(1.)
                };
                point(x, list.center().y)
            };
            app.wait("side-by-side list", cx, |w, _| {
                let list = w.find("agent-sidebar-list").bounds();
                let editor = w.find_by_label("Agent 问题").bounds();
                if right {
                    list.left() >= editor.right()
                } else {
                    list.right() <= editor.left()
                }
            })?;
            app.act(cx, |w, cx| {
                let from = edge(w);
                let delta = w.rem_size() * if right { -4. } else { 4. };
                w.drag(from, point(from.x + delta, from.y), cx);
            })?;
            app.wait("wider thread list", cx, |w, _| {
                w.find("agent-sidebar-list").bounds().size.width > w.rem_size() * 18.
            })?;
            let count = app.workspace.read_with(cx, |s, _| s.agents.len());
            app.keys(&["secondary-n"], cx)?;
            app.wait("width retained in a new thread", cx, |w, cx| {
                app.workspace.read(cx).agents.len() > count
                    && w.try_find("agent-sidebar-list")
                        .is_some_and(|list| list.bounds().size.width > w.rem_size() * 18.)
            })?;
            app.act(cx, |w, cx| {
                let position = edge(w);
                double_click_at(w, position, cx);
            })?;
            app.wait("reset thread list", cx, |w, _| {
                w.find("agent-sidebar-list").bounds().size.width == w.rem_size() * 16.
            })?;
        }
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_filter_the_thread_sidebar_and_return_to_a_draft(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("第一份草稿", cx))?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("第二份草稿", cx))?;
        app.keys(&["secondary-alt-j"], cx)?;
        app.wait_for("筛选对话", cx)?;
        app.act(cx, |w, cx| w.input("不存在的标题", cx))?;
        app.wait_for("没有匹配的对话", cx)?;
        app.keys(&["escape"], cx)?;
        app.wait_for("第一份草稿", cx)?;
        app.act(cx, |w, cx| w.input("第一份", cx))?;
        app.wait("only the matching draft", cx, |w, _| {
            shows(w, "第一份草稿") && !shows(w, "草稿 · 第二份草稿")
        })?;
        app.keys(&["enter"], cx)?;
        app.wait("the draft selected from the sidebar", cx, |w, _| {
            w.find_by_label("Agent 问题").value() == Some("第一份草稿")
        })?;
        assert_eq!(app.agent_input(cx)?, "第一份草稿");
        app.click("agent-close-sidebar", cx)?;
        app.act(cx, |w, cx| w.input("。", cx))?;
        assert_eq!(app.agent_input(cx)?, "第一份草稿。");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_find_messages_from_an_expanded_composer_and_keep_the_draft(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["这里有三个城市。"])], "dev", cx, agreed)?;
        app.ask_agent("有多少城市？", cx)?;
        app.wait_for("这里有三个城市。", cx)?;
        app.act(cx, |w, cx| w.input("下一个问题", cx))?;
        app.click("agent-expand-input", cx)?;
        app.wait_for("收起输入区", cx)?;
        app.keys(&["secondary-f"], cx)?;
        app.wait_for("在对话中查找", cx)?;
        app.act(cx, |w, cx| w.input("城市", cx))?;
        app.wait_for("1 / 2", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("2 / 2", cx)?;
        app.keys(&["secondary-shift-g"], cx)?;
        app.wait_for("1 / 2", cx)?;
        app.keys(&["secondary-g"], cx)?;
        app.wait_for("2 / 2", cx)?;
        app.wait_for("这里有三个城市。", cx)?;
        app.keys(&["escape"], cx)?;
        app.act(cx, |w, cx| w.input("。", cx))?;
        assert_eq!(app.agent_input(cx)?, "下一个问题。");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_progress_below_the_latest_message_until_the_turn_ends(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let (start, waiting) = oneshot::channel();
        let (end, streaming) = oneshot::channel();
        let delayed = vec![
            head("200 OK"),
            Step::Wait(waiting),
            text("正在统计城市"),
            Step::Wait(streaming),
            finish("stop"),
        ];
        app.agent_answers(vec![delayed], "dev", cx, agreed)?;
        app.ask_agent("有多少城市？", cx)?;
        let check_position = |w: &mut Window, message: &str| {
            let bottom = w
                .within("agent-rows")
                .find_by_label(message)
                .bounds()
                .bottom();
            let status = w.find("agent-status");
            assert!(status.visible());
            assert!(status.bounds().top() >= bottom);
            assert!(status.bounds().top() - bottom < w.rem_size() * 2.);
            w.find_by_label("Agent 问题").bounds()
        };
        app.wait_for("正在等待模型回复 · 第 1 次请求", cx)?;
        app.act(cx, |_, cx| cx.set_reduce_motion(false))?;
        let (editor, width) = app.act(cx, |w, _| {
            (
                check_position(w, "有多少城市？"),
                w.find("agent-status").bounds().size.width,
            )
        })?;
        app.act(cx, |_, cx| cx.set_reduce_motion(true))?;
        app.act(cx, |w, cx| {
            let status = w.find("agent-status");
            assert_eq!(status.label(), Some("正在等待模型回复 · 第 1 次请求"));
            assert!(status.bounds().size.width > width * 2.);
            assert_eq!(check_position(w, "有多少城市？"), editor);
            cx.set_reduce_motion(false);
        })?;
        start
            .send(())
            .map_err(|_| anyhow::anyhow!("server stopped"))?;
        app.wait_for("正在统计城市", cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("agent-status").label(), Some("正在生成"));
            assert_eq!(w.find("agent-status").bounds().size.width, width);
            assert_eq!(check_position(w, "正在统计城市"), editor);
        })?;
        end.send(())
            .map_err(|_| anyhow::anyhow!("server stopped"))?;
        app.wait("the end of the reply", cx, |w, _| {
            w.try_find("agent-send").is_some()
        })?;
        app.act(cx, |w, _| {
            assert!(w.try_find("agent-status").is_none());
            assert_eq!(w.find_by_label("Agent 问题").bounds(), editor);
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_apply_search_options_in_the_thread_and_recover_from_an_invalid_pattern(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["CityName is a column"])], "dev", cx, agreed)?;
        app.ask_agent("Where is city?", cx)?;
        app.wait_for("CityName is a column", cx)?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("city", cx))?;
        app.wait_for("1 / 2", cx)?;
        app.keys(&["secondary-alt-c"], cx)?;
        app.wait_for("1 / 1", cx)?;
        app.keys(&["secondary-alt-c", "secondary-alt-w"], cx)?;
        app.wait_for("1 / 1", cx)?;
        app.keys(&["secondary-alt-x", "secondary-a"], cx)?;
        app.act(cx, |w, cx| w.input("[", cx))?;
        app.wait_for("正则表达式无效", cx)?;
        app.keys(&["secondary-a"], cx)?;
        app.act(cx, |w, cx| w.input("city(name)?", cx))?;
        app.wait_for("1 / 2", cx)?;
        app.keys(
            &["escape", "ctrl-home", "ctrl-alt-pagedown", "ctrl-end"],
            cx,
        )?;
        app.act(cx, |w, cx| w.input("编辑草稿", cx))?;
        assert_eq!(app.agent_input(cx)?, "编辑草稿");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_update_search_while_receiving_a_reply(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (release, waiting) = oneshot::channel();
        let delayed = vec![
            head("200 OK"),
            text("正在统计"),
            Step::Wait(waiting),
            text("城市，总共三个。"),
            finish("stop"),
        ];
        app.agent_answers(vec![delayed], "dev", cx, agreed)?;
        app.ask_agent("有多少城市？", cx)?;
        app.wait_for("正在统计", cx)?;
        app.keys(&["secondary-f"], cx)?;
        app.act(cx, |w, cx| w.input("城市", cx))?;
        app.wait_for("1 / 1", cx)?;
        release
            .send(())
            .map_err(|_| anyhow::anyhow!("server stopped"))?;
        app.wait_for("总共三个", cx)?;
        app.wait_for("1 / 2", cx)?;
        app.keys(&["shift-enter"], cx)?;
        app.wait_for("2 / 2", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_compact_in_place_and_keep_later_drafts_out_of_the_summary(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(
            vec![answer(&["请先按名排序"]), answer(&["继续讨论排序"])],
            "dev",
            cx,
            agreed,
        )?;
        app.ask_agent("考虑顺序", cx)?;
        app.wait_for("请先按名排序", cx)?;
        app.wait("idle thread", cx, |w, _| w.try_find("agent-send").is_some())?;
        let original = app.agent(cx)?.entity_id();
        app.act(cx, |w, cx| w.input("保留草稿\n/compact", cx))?;
        app.wait_for("/compact", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("已压缩上下文", cx)?;
        assert_eq!(app.agent(cx)?.entity_id(), original);
        assert_eq!(app.agent_input(cx)?.trim(), "保留草稿");
        app.point_at("查看对话摘要", cx, super::click_position)?;
        app.wait_for("后续请求只保留以下问答摘录", cx)?;
        app.wait_for("Agent · 请先按名排序", cx)?;
        app.act(cx, |w, cx| {
            let field = w.find_by_label("Agent 问题").bounds().center();
            super::click_position(w, field, cx);
            w.press("secondary-a", cx);
            w.input("下一步", cx);
        })?;
        app.keys(&["enter"], cx)?;
        app.wait_for("继续讨论排序", cx)?;
        let request = journal::records()
            .into_iter()
            .filter_map(|r| Some(r.sent?.transcript()))
            .find(|text| text.contains("下一步"))
            .context("missing follow-up")?;
        assert!(request.contains("以下是对话摘要") && request.contains("按名排序"));
        assert!(!request.contains("保留草稿") && !request.contains("/compact"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_archive_only_with_explicit_consent_and_restore_the_summary(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["初次结果"])], "dev", cx, agreed)?;
        app.ask_agent("历史示例", cx)?;
        app.wait_for("初次结果", cx)?;
        app.wait("idle thread", cx, |w, _| w.try_find("agent-send").is_some())?;
        app.act(cx, |w, cx| w.input("/compact", cx))?;
        app.wait_for("/compact", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("已压缩上下文", cx)?;
        app.click("agent-more", cx)?;
        app.click("agent-choice-Archive", cx)?;
        app.wait_for("保存并归档", cx)?;
        app.keys(&["escape"], cx)?;
        app.wait("cancelled without saving", cx, |w, _| {
            w.try_find("agent-keep-yes").is_none() && w.try_find("agent-forget").is_none()
        })?;
        app.act(cx, |w, cx| w.input("保留草稿", cx))?;
        app.click("agent-more", cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("agent-choice-Archive").disabled(), Some(true))
        })?;
        app.keys(&["escape", "secondary-a", "backspace"], cx)?;
        assert_eq!(app.agent_input(cx)?, "");
        app.click("agent-more", cx)?;
        app.click("agent-choice-Archive", cx)?;
        app.click("agent-keep-yes", cx)?;
        app.wait("archived", cx, |w, _| w.try_find("agent").is_none())?;
        assert!(app.agent(cx).is_err());
        app.keys(&["secondary-shift-a", "ctrl-tab"], cx)?;
        app.wait_for("继续对话“历史示例”", cx)?;
        app.point_at("继续对话“历史示例”", cx, super::click_position)?;
        app.wait_for("初次结果", cx)?;
        app.wait_for("已压缩上下文", cx)?;
        app.wait_for("对话已保存", cx)?;
        app.click("agent-more", cx)?;
        app.click("agent-choice-Archive", cx)?;
        app.wait("saved thread closed", cx, |w, _| {
            w.try_find("agent").is_none()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_switch_threads_without_losing_the_draft(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        let original = app.agent(cx)?;
        app.act(cx, |w, cx| w.input("/rename", cx))?;
        app.wait_for("/rename", cx)?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |w, cx| w.input("城市统计", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("城市统计", cx)?;
        app.act(cx, |w, cx| w.input("保留的草稿", cx))?;
        assert_eq!(app.agent_input(cx)?, "保留的草稿");
        app.keys(&["secondary-n"], cx)?;
        let new = app.agent(cx)?;
        assert_ne!(new.entity_id(), original.entity_id());
        assert!(app.agent_input(cx)?.is_empty());
        app.keys(&["ctrl-tab"], cx)?;
        app.wait_for("搜索对话", cx)?;
        app.act(cx, |w, cx| w.input("统计", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("保留的草稿", cx)?;
        app.act(cx, |w, cx| w.input("。", cx))?;
        assert_eq!(original.read_with(cx, |s, cx| s.typed(cx)), "保留的草稿。");
        assert!(new.read_with(cx, |s, cx| s.typed(cx)).is_empty());
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_cycle_open_threads_in_both_directions_and_dismiss_on_escape(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        for draft in ["最早", "上一条"] {
            app.act(cx, |w, cx| w.input(draft, cx))?;
            app.keys(&["secondary-n"], cx)?;
        }
        app.act(cx, |w, cx| w.input("最新", cx))?;
        app.keys(&["ctrl-shift-tab", "enter"], cx)?;
        assert_eq!(app.agent_input(cx)?, "最早");
        app.keys(&["ctrl-tab", "escape"], cx)?;
        assert_eq!(app.agent_input(cx)?, "最早");
        app.keys(&["ctrl-tab", "ctrl-tab", "enter"], cx)?;
        assert_eq!(app.agent_input(cx)?, "上一条");
        app.keys(&["ctrl-tab", "enter"], cx)?;
        assert_eq!(app.agent_input(cx)?, "最早");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_set_a_default_without_redirecting_open_threads(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, |address, _, _| {
            ai::save(testing::local("base", address, "small"), "")?;
            ai::save(testing::local("extra", address, "large"), "")
        })?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.wait_for("base · small", cx)?;
        app.keys(&["secondary-n"], cx)?;
        app.click("agent-model", cx)?;
        app.click("agent-choice-model-extra", cx)?;
        app.click("agent-model", cx)?;
        app.click("agent-model-reset", cx)?;
        app.wait_for("base · small", cx)?;
        app.click("agent-model", cx)?;
        app.click("agent-choice-model-extra", cx)?;
        app.click("agent-model", cx)?;
        app.click("agent-model-default", cx)?;
        app.wait("stored default", cx, |_, cx| {
            app.workspace
                .read(cx)
                .settings_snapshot
                .ai
                .default_profile()
                .is_some_and(|p| p.model == "large")
        })?;
        app.keys(&["ctrl-tab", "enter"], cx)?;
        app.wait_for("base · small", cx)?;
        app.keys(&["secondary-n"], cx)?;
        app.wait_for("extra · large", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_search_for_a_model_and_return_to_the_editor(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, |address, _, _| {
            Ok(testing::quiet(vec![
                testing::local("甲", address, "small"),
                testing::local("乙", address, "large"),
            ]))
        })?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.click("agent-model", cx)?;
        app.wait_for("搜索模型或提供商", cx)?;
        app.act(cx, |w, cx| w.input("large", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("乙 · large", cx)?;
        app.act(cx, |w, cx| w.input("保留", cx))?;
        app.keys(&["secondary-alt-c"], cx)?;
        app.wait_for("新对话默认权限", cx)?;
        app.keys(&["escape"], cx)?;
        app.act(cx, |w, cx| w.input("上下文", cx))?;
        assert_eq!(app.agent_input(cx)?, "保留上下文");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_send_queued_prompts_in_order_and_preserve_unsent_text(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let (release, waiting) = oneshot::channel();
        let delayed = vec![
            head("200 OK"),
            text("第一轮"),
            Step::Wait(waiting),
            finish("stop"),
        ];
        app.agent_answers(
            vec![delayed, answer(&["第二轮"]), answer(&["第三轮"])],
            "dev",
            cx,
            agreed,
        )?;
        app.ask_agent("第一题", cx)?;
        app.wait_for("第一轮", cx)?;
        for question in ["第二题", "第三题"] {
            app.act(cx, |w, cx| w.input(question, cx))?;
            app.keys(&["enter"], cx)?;
            app.wait_for("排队中", cx)?;
            assert!(app.agent_input(cx)?.is_empty());
        }
        app.act(cx, |w, cx| w.input("暂不发送", cx))?;
        release
            .send(())
            .map_err(|_| anyhow::anyhow!("server stopped"))?;
        app.wait_for("第三轮", cx)?;
        app.wait_for("第二轮", cx)?;
        assert_eq!(app.agent_input(cx)?, "暂不发送");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_interrupt_only_the_reply_and_keep_a_paused_queue(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (ended, _wait) = oneshot::channel();
        let delayed = vec![
            head("200 OK"),
            text("第一轮未完成"),
            Step::UntilClosed(ended),
        ];
        app.agent_answers(
            vec![delayed, answer(&["紧急答复"]), answer(&["最后答复"])],
            "dev",
            cx,
            agreed,
        )?;
        app.ask_agent("原问题", cx)?;
        app.wait_for("第一轮未完成", cx)?;
        app.act(cx, |w, cx| w.input("稍后处理", cx))?;
        app.keys(&["enter"], cx)?;
        app.click("agent-pause-queue", cx)?;
        app.act(cx, |w, cx| w.input("先处理这一条", cx))?;
        app.keys(&["secondary-shift-enter"], cx)?;
        app.wait_for("紧急答复", cx)?;
        app.wait_for("队列已暂停", cx)?;
        app.act(cx, |w, cx| w.input("另一个草稿", cx))?;
        app.keys(&["secondary-shift-alt-enter"], cx)?;
        app.wait_for("最后答复", cx)?;
        assert_eq!(app.agent_input(cx)?, "另一个草稿");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_remove_queue_entries_without_editing_the_prompt(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (ended, _wait) = oneshot::channel();
        let delayed = vec![head("200 OK"), text("尚未结束"), Step::UntilClosed(ended)];
        app.agent_answers(vec![delayed], "dev", cx, agreed)?;
        app.ask_agent("原问题", cx)?;
        app.wait_for("尚未结束", cx)?;
        for question in ["队列一", "队列二"] {
            app.act(cx, |w, cx| w.input(question, cx))?;
            app.keys(&["enter"], cx)?;
        }
        app.act(cx, |w, cx| w.input("保留草稿", cx))?;
        app.keys(&["secondary-shift-backspace"], cx)?;
        app.act(cx, |w, _| {
            assert!(w.try_find(("agent-edit-queued", 1_u64)).is_none());
            assert!(w.try_find(("agent-edit-queued", 2_u64)).is_some());
        })?;
        app.keys(&["secondary-alt-backspace"], cx)?;
        app.act(cx, |w, _| {
            assert!(w.try_find("agent-queue-status").is_none())
        })?;
        assert_eq!(app.agent_input(cx)?, "保留草稿");
        app.click("agent-stop", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_steer_after_finishing_a_tool_batch(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (release, waiting) = oneshot::channel();
        let mut delayed = describe();
        delayed.insert(1, text("准备查看结构"));
        delayed.insert(2, Step::Wait(waiting));
        app.agent_answers(vec![delayed, answer(&["已转向新问题"])], "dev", cx, agreed)?;
        app.ask_agent("查看数据表", cx)?;
        app.wait_for("准备查看结构", cx)?;
        app.act(cx, |w, cx| w.input("只看主键", cx))?;
        app.keys(&["enter"], cx)?;
        app.act(cx, |w, cx| w.click(("agent-steer", 1_u64), cx))?;
        release
            .send(())
            .map_err(|_| anyhow::anyhow!("server stopped"))?;
        app.wait_for("已转向新问题", cx)?;
        app.wait_for("已切换问题", cx)?;
        app.wait("empty queue", cx, |w, _| {
            w.try_find("agent-queue-status").is_none()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_pause_queued_prompts_when_stopped(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (ended, _wait) = oneshot::channel();
        let delayed = vec![head("200 OK"), text("生成第一题"), Step::UntilClosed(ended)];
        app.agent_answers(vec![delayed], "dev", cx, agreed)?;
        app.ask_agent("第一题", cx)?;
        app.wait_for("生成第一题", cx)?;
        app.act(cx, |w, cx| w.input("第二题", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("排队中", cx)?;
        app.click("agent-stop", cx)?;
        app.wait_for("继续发送", cx)?;
        app.act(cx, |w, _| assert!(w.try_find("agent-status").is_none()))?;
        app.point_at("Agent 问题", cx, super::click_position)?;
        let edit = if cfg!(target_os = "macos") {
            "cmd-ctrl-e"
        } else {
            "ctrl-alt-e"
        };
        app.act(cx, |w, cx| w.input("暂不发送", cx))?;
        app.keys(&[edit], cx)?;
        app.wait_for("请先处理输入框里的草稿和附件", cx)?;
        assert_eq!(app.agent_input(cx)?, "暂不发送");
        app.keys(&["secondary-a", "backspace", edit], cx)?;
        assert_eq!(app.agent_input(cx)?, "第二题");
        app.act(cx, |w, cx| w.input("，继续", cx))?;
        assert_eq!(app.agent_input(cx)?, "第二题，继续");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_answer_about_its_own_connection(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(
            vec![describe(), answer(&[SEEN])],
            "开发",
            cx,
            |address, _, _| {
                // The agreement goes to the saved settings, so the model has to be there too.
                ai::save(testing::local("本机", address, "model"), "")?;
                ai::set_preview(false)
            },
        )?;
        app.ask_agent("城市在哪里？", cx)?;
        // The first use names the environment, and nothing was sent before the agreement.
        app.wait_for("环境：开发，按非生产环境处理", cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("agent-send").disabled(), Some(true));
        })?;
        let sent = |cx: &TestAppContext| {
            cx.read(|_| journal::records())
                .iter()
                .filter_map(|record| Some(record.sent.as_ref()?.transcript()))
                .filter(|text| text.contains("城市在哪里？"))
                .count()
        };
        assert_eq!(sent(cx), 0);
        app.click("agent-agree", cx)?;
        app.wait_for("城市在 city 表中。", cx)?;
        assert_eq!(sent(cx), 2);
        // The step opens to what was returned and sent.
        app.point_at("读取结构：city · 完成", cx, super::click_position)?;
        app.wait_for("返回并发送给 AI 服务的内容", cx)?;
        app.wait_for("主键", cx)?;
        app.point_at("在查询中打开", cx, super::click_position)?;
        app.wait("the query", cx, |_, cx| {
            let editor = app.workspace.read(cx).input.clone();
            editor.is_some_and(|editor| editor.read(cx).value() == "SELECT name FROM city;")
        })?;
        // Another connection in the sidebar does not move the conversation.
        app.open_demo(cx)?;
        let target = app.agent(cx)?;
        let path = app.folder.path().join("shop.db");
        target.read_with(cx, |s, _| {
            assert_eq!(s.connection().sqlite_path.as_deref(), path.to_str());
        });
        app.workspace.read_with(cx, |s, _| {
            assert!(s.session.active.as_ref().is_some_and(|a| a.config.is_demo));
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_release_sleep_while_waiting_and_focus_without_approving(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let (release, waiting) = oneshot::channel();
        let mut request = describe();
        request.insert(1, Step::Wait(waiting));
        app.agent_answers(
            vec![request, answer(&["已明确拒绝"])],
            "生产",
            cx,
            enabled_background,
        )?;
        app.ask_agent("敏感问题 city", cx)?;
        app.wait_for("正在等待模型回复", cx)?;
        let source = app.agent(cx)?;
        assert_eq!(cx.active_idle_sleep_preventions(), 1);
        app.keys(&["secondary-n"], cx)?;
        app.act(cx, |w, cx| w.input("另一份草稿", cx))?;
        let other = app.agent(cx)?;
        assert_ne!(source, other);
        VisualTestContext::from_window(app.window, cx).deactivate_window();
        release
            .send(())
            .map_err(|_| anyhow::anyhow!("server closed"))?;
        for _ in 0..250 {
            if !cx.delivered_system_notifications().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
        }
        assert_eq!(cx.active_idle_sleep_preventions(), 0);
        let notices = cx.delivered_system_notifications();
        assert_eq!(notices.len(), 1);
        let alert = notices.first().context("missing review alert")?;
        assert_eq!(alert.title.as_ref(), "Tabula Agent");
        assert_eq!(alert.body.as_ref(), "有一项请求需要你确认。");
        assert!(alert.actions.is_empty());
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: alert.tag.clone(),
            action_id: None,
        });
        app.wait_for("读取表结构？", cx)?;
        assert_eq!(app.agent(cx)?, source);
        assert!(cx.delivered_system_notifications().is_empty());
        assert_eq!(other.read_with(cx, |s, cx| s.typed(cx)), "另一份草稿");
        app.click("agent-deny", cx)?;
        app.wait_for("已明确拒绝", cx)?;
        app.wait("the finished turn", cx, |_, cx| {
            !source.read(cx).is_working()
        })?;
        assert_eq!(cx.active_idle_sleep_preventions(), 0);
        assert_eq!(cx.shown_system_notifications().len(), 1);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_alert_once_after_a_background_reply_and_clear_on_return(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let (release, waiting) = oneshot::channel();
        let mut delayed = answer(&["敏感回答 city"]);
        delayed.insert(1, Step::Wait(waiting));
        app.agent_answers(vec![delayed], "dev", cx, enabled_background)?;
        app.ask_agent("敏感问题 city", cx)?;
        app.wait_for("正在等待模型回复", cx)?;
        let source = app.agent(cx)?;
        assert_eq!(cx.active_idle_sleep_preventions(), 1);
        VisualTestContext::from_window(app.window, cx).deactivate_window();
        release
            .send(())
            .map_err(|_| anyhow::anyhow!("server closed"))?;
        app.wait("the finished turn", cx, |_, cx| {
            !source.read(cx).is_working()
        })?;
        assert_eq!(cx.active_idle_sleep_preventions(), 0);
        let notices = cx.delivered_system_notifications();
        assert_eq!(notices.len(), 1);
        let alert = notices.first().context("missing reply alert")?;
        assert_eq!(alert.body.as_ref(), "收到了新的回复。");
        assert!(alert.actions.is_empty());
        app.act(cx, |w, _| w.activate_window())?;
        assert!(cx.delivered_system_notifications().is_empty());
        assert_eq!(cx.shown_system_notifications().len(), 1);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_ask_in_production_and_accept_a_no(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let scripts = vec![describe(), answer(&["没有权限。"]), describe()];
        app.agent_answers(scripts, "生产", cx, agreed)?;
        app.ask_agent("有哪些列？", cx)?;
        app.wait_for("读取表结构？", cx)?;
        app.click("agent-deny", cx)?;
        app.wait_for("没有权限。", cx)?;
        app.wait_for("读取结构：city · 未允许", cx)?;
        app.go_on("再试一次", cx)?;
        app.wait_for("读取表结构？", cx)?;
        app.keys(&["escape"], cx)?;
        app.wait_for("读取结构：city · 已停止", cx)?;
        app.wait("the end", cx, |w, _| w.try_find("agent-send").is_some())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_show_each_request_before_it_is_sent(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![describe(), answer(&["完成了。"])], "local", cx, agreed)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                s.settings_snapshot.ai = s.settings_snapshot.ai.clone().previewed();
                cx.notify();
            });
        })?;
        app.ask_agent("有哪些城市？", cx)?;
        app.wait_for("有哪些城市？", cx)?;
        app.wait_for("正在等待你确认", cx)?;
        app.act(cx, |w, _| {
            let status = w.find("agent-status");
            assert_eq!(status.label(), Some("正在等待你确认"));
            assert!(status.bounds().size.width >= w.rem_size() * 8.);
        })?;
        app.click("agent-allow", cx)?;
        // The second request holds the structure.
        app.wait_for("读取结构：city · 完成", cx)?;
        app.click("agent-allow", cx)?;
        app.wait_for("完成了。", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_give_a_question_back_that_was_not_answered(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let refused = reply("401 Unauthorized", "{}");
        app.agent_answers(vec![refused, answer(&["现在可以了。"])], "dev", cx, agreed)?;
        app.ask_agent("有哪些城市？", cx)?;
        app.wait("the question", cx, |w, _| {
            w.try_find("agent-problem").is_some() && w.try_find("agent-send").is_some()
        })?;
        assert_eq!(app.agent_input(cx)?, "有哪些城市？");
        app.act(cx, |w, cx| w.input("按名称排序。", cx))?;
        assert_eq!(app.agent_input(cx)?, "有哪些城市？按名称排序。");
        app.click("agent-send", cx)?;
        app.wait_for("现在可以了。", cx)?;
        assert_eq!(app.agent_input(cx)?, "");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_stop_when_the_tab_closes(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (done, closed) = oneshot::channel();
        let script = vec![head("200 OK"), text("正在写"), Step::UntilClosed(done)];
        app.agent_answers(vec![script], "dev", cx, enabled_background)?;
        app.ask_agent("有哪些城市？", cx)?;
        app.wait_for("正在写", cx)?;
        assert_eq!(cx.active_idle_sleep_preventions(), 1);
        let tabs = app.workspace.read_with(cx, |s, _| s.query_tabs.len());
        app.keys(&["secondary-w"], cx)?;
        app.wait("the closed tab", cx, |w, _| !shows(w, "正在写"))?;
        assert!(app.agent(cx).is_err());
        assert_eq!(cx.active_idle_sleep_preventions(), 0);
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.query_tabs.len(), tabs);
        });
        let runtime = app.workspace.read_with(cx, |s, _| s.runtime.clone());
        runtime.block_on(closed)?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_offer_the_agent_after_two_fixes_that_do_not_help(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let wrong = FIXED.replace("name", "nam");
        app.answers(vec![answer(&[&wrong]), answer(&[&wrong])], cx)?;
        app.write("SELECT nam FROM city", 0, cx)?;
        for fix in 0..2 {
            app.keys(&["secondary-enter"], cx)?;
            app.wait("the error", cx, |w, _| w.try_find("fix-with-ai").is_some())?;
            assert!(
                app.act(cx, |w, _| w.try_find("ask-agent").is_none())?,
                "{fix}"
            );
            app.click("fix-with-ai", cx)?;
            app.click("inline-accept", cx)?;
        }
        app.keys(&["secondary-enter"], cx)?;
        app.click("ask-agent", cx)?;
        app.wait("the conversation", cx, |w, _| {
            w.try_find("agent-send").is_some()
        })?;
        let question = app.agent_input(cx)?;
        assert!(question.contains("no such column"), "{question}");
        assert!(question.contains(&app.sql(cx)), "{question}");
        app.agent(cx)?
            .read_with(cx, |s, _| assert!(!s.is_working()));
        Ok(())
    })
    .await;
}

/// A reply that asks for one query.
fn query() -> Vec<Step> {
    let arguments = json!({"sql": "SELECT name FROM city ORDER BY name LIMIT 1"}).to_string();
    let call = call(0, "run_query", &arguments);
    vec![head("200 OK"), call, finish("tool_calls")]
}

#[gpui_kit::test]
async fn test_should_query_rows_after_a_yes_and_keep_the_conversation(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let scripts = vec![query(), answer(&["查到了。"]), answer(&["继续了。"])];
        app.agent_answers(scripts, "dev", cx, agreed)?;
        app.ask_agent("第一个城市？", cx)?;
        app.wait_for("以只读方式执行，数据库会拒绝写入", cx)?;
        app.click("agent-allow-all", cx)?;
        app.wait_for("查到了。", cx)?;
        app.point_at(
            "查询：SELECT name FROM city ORDER BY name LIMIT 1 · 完成",
            cx,
            super::click_position,
        )?;
        app.wait_for("返回并发送给 AI 服务的内容", cx)?;

        // Saving needs a yes the first time, and Escape is a no.
        app.click("agent-keep", cx)?;
        app.wait_for("其中可能有数据库中的数据", cx)?;
        app.keys(&["escape"], cx)?;
        app.wait("the closed card", cx, |w, _| {
            w.try_find("agent-keep-yes").is_none()
        })?;
        app.click("agent-keep", cx)?;
        app.click("agent-keep-yes", cx)?;
        app.wait("the saved copy", cx, |w, _| {
            w.try_find("agent-forget").is_some()
        })?;

        // A new conversation offers the saved one, which goes on without its permissions.
        app.keys(&["secondary-w"], cx)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.click("agent-threads", cx)?;
        app.wait_for("继续对话“第一个城市？”", cx)?;
        app.point_at("继续对话“第一个城市？”", cx, super::click_position)?;
        app.wait_for("查到了。", cx)?;
        app.go_on("然后呢？", cx)?;
        app.wait_for("继续了。", cx)?;
        app.click("agent-forget", cx)?;
        app.click("agent-forget-yes", cx)?;
        app.wait("the deleted copy", cx, |w, _| {
            w.try_find("agent-forget").is_none()
        })?;
        // The history tells who ran the query.
        let state = app.workspace.read_with(cx, |s, _| s.state.clone());
        let entries = state.search_history("LIMIT 1", 9)?;
        assert_eq!(entries.len(), 1);
        assert!(entries.iter().all(|entry| entry.by_agent));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_restore_the_source_and_confirm_sharing_history_with_another_service(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let other = app.service(
            vec![reply("401 Unauthorized", "{}"), answer(&["新服务回复"])],
            cx,
        )?;
        app.agent_answers(
            vec![answer(&["原服务回复"])],
            "dev",
            cx,
            |address, config, _| {
                Ok(testing::quiet(vec![
                    testing::local("original", address, "first"),
                    testing::local("alternate", &other, "second"),
                ])
                .agreed_agent(config, address.trim_end_matches("/v1"))
                .agreed_agent(config, other.trim_end_matches("/v1")))
            },
        )?;
        app.ask_agent("原始提问", cx)?;
        app.wait_for("原服务回复", cx)?;
        app.click("agent-model", cx)?;
        app.click("agent-choice-model-alternate", cx)?;
        app.click("agent-keep", cx)?;
        app.click("agent-keep-yes", cx)?;
        app.wait_for("对话已保存", cx)?;
        app.keys(&["secondary-w", "secondary-shift-a"], cx)?;
        app.click("agent-model", cx)?;
        app.click("agent-choice-model-alternate", cx)?;
        app.keys(&["ctrl-tab"], cx)?;
        app.point_at("继续对话“原始提问”", cx, super::click_position)?;
        app.wait_for("原服务回复", cx)?;
        app.wait_for("original · first", cx)?;
        // Connection consent was already granted to both services. Changing
        // the recipient of a thread with data requires an explicit decision.
        app.click("agent-model", cx)?;
        app.click("agent-choice-model-alternate", cx)?;
        app.go_on("继续了解", cx)?;
        app.wait_for("此服务将收到对话历史", cx)?;
        app.click("agent-refuse", cx)?;
        assert_eq!(app.agent_input(cx)?, "继续了解");
        app.keys(&["enter"], cx)?;
        app.click("agent-agree", cx)?;
        // The transfer failed. The restored draft still belongs to the original
        // transcript, so retrying with the other service must ask again.
        app.wait("the rejected transfer", cx, |w, _| {
            w.try_find("agent-problem").is_some() && w.try_find("agent-send").is_some()
        })?;
        assert_eq!(app.agent_input(cx)?, "继续了解");
        app.wait_for("对话已保存", cx)?;
        app.click("agent-send", cx)?;
        app.wait_for("此服务将收到对话历史", cx)?;
        app.click("agent-agree", cx)?;
        app.wait_for("新服务回复", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_take_a_level_back_when_the_connection_is_protected(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![query(), answer(&["没有权限。"])], "dev", cx, agreed)?;
        app.ask_agent("第一个城市？", cx)?;
        app.wait("the question", cx, |w, _| {
            w.try_find("agent-allow-all").is_some()
        })?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                let active = s.session.active.as_mut().map(|active| &mut active.config);
                for config in s.configs.iter_mut().chain(active) {
                    config.environment = "生产".to_owned();
                }
                cx.notify();
            });
        })?;
        app.wait_for(
            "查询：SELECT name FROM city ORDER BY name LIMIT 1 · 未允许",
            cx,
        )?;
        app.wait_for("没有权限。", cx)?;
        app.wait_for("权限：仅结构", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_save_when_the_agent_has_to_ask(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let id = app.workspace.read_with(cx, |s, _| {
            let active = s.session.active.as_ref();
            active.map(|a| a.config.id.clone()).unwrap_or_default()
        });
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| {
                let config = s.configs.iter().find(|config| config.id == id).cloned();
                if let Some(mut config) = config {
                    config.environment = "dev".into();
                    s.edit_connection(&config, w, cx);
                }
            });
        })?;
        app.click("connection-page-agent", cx)?;
        app.point_at("运行只读查询 · 每次询问", cx, super::click_position)?;
        app.click("save-connection", cx)?;
        app.wait("the saved rule", cx, |_, cx| {
            let ai = &app.workspace.read(cx).settings_snapshot.ai;
            ai.agent_rules(&id).query == Some(ai::Rule::EveryTime)
        })
    })
    .await;
}

fn write(sql: &str) -> Vec<Step> {
    let arguments = json!({"sql": sql, "purpose": "改名"}).to_string();
    vec![
        head("200 OK"),
        call(0, "run_write", &arguments),
        finish("tool_calls"),
    ]
}

const RENAME: &str = "UPDATE city SET name = '广州' WHERE name = '北京'";

impl App {
    fn choose_writing(&self, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.click("agent-level", cx)?;
        self.point_at(
            "读写 — 还能执行写入，每一次都要你确认",
            cx,
            super::click_position,
        )?;
        self.wait_for("权限：读写", cx)
    }
}

#[gpui_kit::test]
async fn test_should_write_after_the_user_has_confirmed(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let drop_it = "DROP TABLE city";
        let scripts = vec![
            write(RENAME),
            answer(&["改好了。"]),
            write(drop_it),
            answer(&["已删除。"]),
        ];
        app.agent_answers(scripts, "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.choose_writing(cx)?;
        app.go_on("改名", cx)?;
        app.wait_for("Agent 的说明：改名", cx)?;
        app.wait_for("正在等待你确认", cx)?;
        app.wait("the effect", cx, |w, _| {
            w.try_find("agent-write-effect").is_some()
        })?;
        // The second half of a double click belongs to the card before this one.
        app.act(cx, |w, cx| {
            let position = w.find("agent-write-run").bounds().center();
            double_click_at(w, position, cx);
        })?;
        cx.run_until_parked();
        assert!(app.act(cx, |w, _| w.try_find("agent-write-run").is_some())?);
        app.click("agent-write-run", cx)?;
        app.wait_for("改好了。", cx)?;
        app.point_at(
            "写入：UPDATE city SET name = '广州' WHERE name = '北京' · 完成",
            cx,
            super::click_position,
        )?;
        app.wait("the check", cx, |w, _| {
            w.try_find(("agent-step-check", 1_usize)).is_some()
        })?;
        // Dropping a table needs its name.
        app.point_at("Agent 问题", cx, super::click_position)?;
        app.go_on("删掉", cx)?;
        app.wait_for("此操作风险较高。输入“city”后才能执行。", cx)?;
        app.point_at("对象名", cx, super::click_position)?;
        app.act(cx, |w, cx| w.input("city", cx))?;
        app.click("agent-write-run", cx)?;
        app.wait_for("已删除。", cx)?;
        app.wait_for("写入：DROP TABLE city · 完成", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_allow_writes_to_production_in_the_connection(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "生产", cx, agreed)?;
        let config = app.workspace.read_with(cx, |s, _| {
            let id = s
                .session
                .active
                .as_ref()
                .map(|active| active.config.id.clone());
            s.configs
                .iter()
                .find(|config| Some(&config.id) == id.as_ref())
                .cloned()
        });
        let config = config.ok_or_else(|| anyhow::anyhow!("the connection is not saved"))?;
        app.keys(&["secondary-shift-a"], cx)?;
        let agent = app.agent(cx)?;
        assert!(!agent.read_with(cx, |s, _| s.can_write()));
        for allowed in [true, false] {
            app.act(cx, |w, cx| {
                app.workspace
                    .update(cx, |s, cx| s.edit_connection(&config, w, cx));
            })?;
            app.click("connection-page-agent", cx)?;
            app.point_at("允许在此生产连接上写入", cx, super::click_position)?;
            app.act(cx, |w, _| {
                let label = if allowed {
                    "Agent 权限 · 自定义"
                } else {
                    "Agent 权限"
                };
                assert_eq!(w.find("connection-page-agent").label(), Some(label));
            })?;
            app.click("save-connection", cx)?;
            app.wait("the saved choice", cx, |_, cx| {
                let ai = &app.workspace.read(cx).settings_snapshot.ai;
                ai.allows_production_writes(&config) == allowed
                    && agent.read(cx).can_write() == allowed
            })?;
        }
        Ok(())
    })
    .await;
}

/// The marks of the question in the input, as the user sees them.
fn has_mark(app: &App, label: &str, cx: &mut TestAppContext) -> anyhow::Result<bool> {
    let agent = app.agent(cx)?;
    Ok(agent.read_with(cx, |s, cx| s.marks(cx).iter().any(|mark| mark == label)))
}

#[gpui_kit::test]
async fn test_should_point_at_a_table_with_the_keyboard(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let scripts = vec![
            reply("500 Internal Server Error", "no"),
            answer(&["三座城市。"]),
        ];
        app.agent_answers(scripts, "dev", cx, agreed)?;
        app.write("SELECT 'mine'", 3, cx)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("看 @", cx))?;
        app.wait_for("编辑器中的 SQL · 当前内容", cx)?;
        // The list follows the cursor.
        app.keys(&["left"], cx)?;
        app.wait("no list", cx, |w, _| w.try_find("agent-mentions").is_none())?;
        app.keys(&["right"], cx)?;
        app.wait_for("编辑器中的 SQL · 当前内容", cx)?;
        // Escape closes the list and nothing else.
        app.keys(&["escape"], cx)?;
        app.wait("no list", cx, |w, _| w.try_find("agent-mentions").is_none())?;
        app.act(cx, |w, cx| w.input("x @", cx))?;
        app.keys(&["down", "up", "enter"], cx)?;
        app.act(cx, |w, cx| w.input("和 @CIT", cx))?;
        app.wait_for("city · 表", cx)?;
        app.keys(&["tab"], cx)?;
        assert!(has_mark(app, "@编辑器中的 SQL", cx)? && has_mark(app, "@city", cx)?);
        app.wait_for("city 的结构", cx)?;
        app.wait_for("SELECT 'mine'", cx)?;

        // Nothing came of it, so the question comes back with its marks.
        app.keys(&["enter"], cx)?;
        app.wait("the problem", cx, |w, _| {
            w.try_find("agent-problem").is_some()
        })?;
        assert!(has_mark(app, "@city", cx)?);
        app.keys(&["enter"], cx)?;
        app.wait_for("三座城市。", cx)?;
        app.wait_for("读取结构：city · 完成", cx)?;
        let sent = journal::records().into_iter().find_map(|record| {
            let text = record.sent?.transcript();
            (text.contains("@city") && text.contains("SELECT 'mine'")).then_some(text)
        });
        let Some(sent) = sent else {
            anyhow::bail!("nothing was sent")
        };
        assert!(
            sent.contains("\"name\"") && !sent.contains("北京"),
            "{sent}"
        );
        // The next question starts without marks.
        assert!(!has_mark(app, "@city", cx)?);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_show_a_chart_and_open_it_in_the_tool(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT name, id * 10 AS size FROM city ORDER BY id";
        let chart = json!({"kind": "bar", "x": "name", "y": "size", "title": "城市大小"});
        let arguments = json!({"sql": sql, "chart": chart}).to_string();
        let script = vec![
            head("200 OK"),
            call(0, "run_query", &arguments),
            finish("tool_calls"),
        ];
        app.agent_answers(vec![script, answer(&["见图。"])], "dev", cx, agreed)?;
        app.ask_agent("画图", cx)?;
        app.wait("the question", cx, |w, _| {
            w.try_find("agent-allow").is_some()
        })?;
        app.click("agent-allow", cx)?;
        app.wait_for("见图。", cx)?;
        app.wait_for("图表：城市大小", cx)?;
        app.click_step("agent-chart-table", cx)?;
        app.wait("the numbers", cx, |w, _| {
            w.try_find(("agent-chart-data", 1_usize)).is_some()
        })?;
        app.click_step("agent-chart-open", cx)?;
        app.wait("the same chart in the tool", cx, |_, cx| {
            let workspace = app.workspace.read(cx);
            let studio = workspace.studio.as_ref();
            studio.is_some_and(|studio| {
                studio.read(cx).drawn_chart().is_some_and(|graph| {
                    let values = graph.points.iter().map(|point| point.value);
                    graph.title == "城市大小"
                        && graph.query.as_deref() == Some(sql)
                        && values.eq([10., 20., 30.])
                })
            })
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_point_at_a_table_in_another_schema(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["好。"])], "dev", cx, agreed)?;
        app.workspace
            .update(cx, |s, _| s.session.schemas = vec!["archive".into()]);
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("看 @", cx))?;
        app.wait_for("数据库对象 · @object:", cx)?;
        app.keys(&["tab"], cx)?;
        assert_eq!(app.agent_input(cx)?, "看 @object:");
        app.act(cx, |w, cx| w.input("arch", cx))?;
        app.wait_for("archive · 架构", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("city · 表", cx)?;
        app.act(cx, |w, cx| w.input("ci", cx))?;
        app.keys(&["enter"], cx)?;
        assert!(has_mark(app, "@archive.city", cx)?);
        app.wait_for("archive.city 的结构", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("读取架构 archive 的结构：city · 完成", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_a_long_attachment_list_and_its_preview_above_the_draft(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        cx.simulate_window_resize(app.window, size(px(1250.), px(625.)));
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("保留问题", cx))?;
        let paths = (1..=8)
            .map(|n| {
                let path = app.folder.path().join(format!("context-{n}.csv"));
                write_atomic(&path, format!("number\n{n}").as_bytes())?;
                Ok(path)
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        app.agent(cx)?.update(cx, |s, cx| s.attach_paths(paths, cx));
        app.wait("the most recent file", cx, |w, _| {
            w.try_find("agent-file-view-context-8.csv")
                .is_some_and(|e| e.visible())
        })?;
        app.act(cx, |w, _| {
            let area = w.find("ai-context-list").bounds();
            assert!(area.size.height <= w.rem_size() * 7.);
            assert!(area.bottom() <= w.find_by_label("Agent 问题").bounds().top());
            assert!(w.find("agent-send").visible());
        })?;
        app.click("agent-file-view-context-8.csv", cx)?;
        app.wait_for("8 / 8", cx)?;
        app.act(cx, |w, _| {
            let area = w.find_by_label("将发送的内容").bounds();
            assert!(area.size.height > w.rem_size() * 3.);
            assert!(area.bottom() <= w.find_by_label("Agent 问题").bounds().top());
            assert!(w.try_find("ai-context-list").is_none());
        })?;
        app.click("ai-preview-next", cx)?;
        app.wait_for("1 / 8", cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find_by_label("将发送的内容").value(), Some("number\n1\n"));
        })?;
        app.click("ai-preview-previous", cx)?;
        app.wait_for("8 / 8", cx)?;
        app.keys(&["escape"], cx)?;
        app.click("agent-file-drop-context-8.csv", cx)?;
        app.act(cx, |w, cx| w.input("。", cx))?;
        assert_eq!(app.agent_input(cx)?, "保留问题。");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_attach_files_and_show_what_is_sent(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir();
    with_cities(cx, |app, cx| {
        let folder = folder
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let path = |name: &str| folder.path().join(name);
        write_atomic(&path("a.csv"), b"id,name\n1,Ann\n")?;
        write_atomic(&path("key.sql"), b"SET PASSWORD = 'hunter2'")?;
        write_atomic(&path("shot.png"), &png(8, 6, ""))?;
        app.agent_answers(
            vec![
                reply("500 Internal Server Error", "no"),
                answer(&["看到了。"]),
            ],
            "dev",
            cx,
            agreed,
        )?;
        app.keys(&["secondary-shift-a"], cx)?;
        let agent = app.agent(cx)?;
        let attach = |names: &[&str], cx: &mut TestAppContext| {
            let paths = names.iter().map(|name| path(name)).collect();
            agent.update(cx, |s, cx| s.attach_paths(paths, cx));
        };
        attach(&["a.csv", "key.sql"], cx);
        app.wait_for("a.csv · 14 B · 全部 2 行", cx)?;
        app.wait_for("key.sql: 第 1 行可能包含凭据，因此没有附加", cx)?;
        app.click("agent-file-view-a.csv", cx)?;
        app.wait_for("将发送的内容", cx)?;

        // This model configuration has no pictures. A copied file is pasted, not its path.
        app.act(cx, |w, cx| {
            let files = ExternalPaths([path("shot.png")].into_iter().collect());
            let entries = vec![ClipboardEntry::ExternalPaths(files)];
            cx.write_to_clipboard(ClipboardItem { entries });
            w.press("secondary-v", cx);
        })?;
        app.wait("the picture", cx, |w, _| {
            w.try_find("agent-files-note").is_some()
        })?;
        app.go_on("看看这些", cx)?;
        app.wait("the reason", cx, |w, _| {
            w.try_find("agent-problem").is_some()
        })?;
        assert_eq!(app.agent_input(cx)?, "看看这些");
        app.click("agent-file-drop-shot.png", cx)?;
        app.keys(&["enter"], cx)?;

        // Nothing came of it, so the question comes back with its file.
        app.wait("the problem", cx, |w, _| {
            w.try_find("agent-problem").is_some()
        })?;
        app.wait_for("a.csv · 14 B · 全部 2 行", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("看到了。", cx)?;
        app.wait("no files", cx, |w, _| {
            w.try_find("agent-file-a.csv").is_none()
        })?;
        let sent = |text: &str| {
            let mut records = journal::records().into_iter();
            records.any(|record| {
                record
                    .sent
                    .is_some_and(|sent| sent.transcript().contains(text))
            })
        };
        assert!(sent("1,Ann") && !sent("hunter2"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_hand_a_question_to_an_external_agent(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let folder = tempfile::tempdir()?;
        // The adapter is gone since it was turned on.
        let program = folder.path().join("claude-agent-acp");
        app.agent_answers(Vec::new(), "local", cx, |_, _, _| {
            let path = Some(program.clone());
            ai::set_external(Kind::Claude, Some(ExternalAgent { path }))
        })?;
        app.ask_agent("有哪些城市？", cx)?;
        // The first question says that Tabula cannot list what the agent sends.
        app.wait("the terms", cx, |w, _| {
            w.try_find("agent-external-terms").is_some()
        })?;
        app.click("agent-agree", cx)?;
        app.wait_for("没有找到程序。请在“设置 → AI 助手 → 外部 Agent”中安装", cx)?;
        assert_eq!(app.agent_input(cx)?, "有哪些城市？");
        // It cannot be used with a preview, because Tabula does not see the requests.
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                s.settings_snapshot.ai = s.settings_snapshot.ai.clone().previewed();
                cx.notify();
            });
        })?;
        app.keys(&["enter"], cx)?;
        app.wait_for(
            "外部 Agent 会自己多次请求模型，无法逐次预览。请关闭“每次发送前预览”，或使用模型配置",
            cx,
        )
    })
    .await;
}

#[cfg(unix)]
#[gpui_kit::test]
async fn test_should_retain_model_choices_after_a_rejected_selection(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let runtime = app.workspace.read_with(cx, |s, _| s.runtime.clone());
        let program = runtime.block_on(model_adapter(app.folder.path()))?;
        app.agent_answers(Vec::new(), "local", cx, |_, _, _| {
            ai::set_external(
                Kind::Claude,
                Some(ExternalAgent {
                    path: Some(program.clone()),
                }),
            )
        })?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.wait_for("Claude · 默认模型", cx)?;
        app.keys(&["secondary-alt-c"], cx)?;
        app.wait_for("新对话默认权限", cx)?;
        app.keys(&["escape"], cx)?;
        assert!(!program.with_extension("started").exists());
        app.click("agent-model", cx)?;
        app.click("agent-choice-external-b", cx)?;
        app.wait_for("外部 Agent 未接受所选模型或思考强度", cx)?;
        app.act(cx, |w, _| assert!(w.try_find("agent-effort").is_none()))?;
        app.click("agent-model", cx)?;
        app.click("agent-choice-external-a", cx)?;
        app.click("agent-effort", cx)?;
        app.click("agent-choice-effort-high", cx)?;
        app.wait_for("思考强度：High", cx)?;
        app.keys(&["ctrl-'"], cx)?;
        app.wait_for("思考强度：Low", cx)?;
        app.keys(&["ctrl-'"], cx)?;
        app.wait_for("思考强度：High", cx)?;
        // Reselecting the same model preserves the explicit effort.
        app.click("agent-model", cx)?;
        app.click("agent-choice-external-a", cx)?;
        app.wait_for("思考强度：High", cx)?;
        app.act(cx, |w, cx| w.input("草稿", cx))?;
        assert_eq!(app.agent_input(cx)?, "草稿");
        assert!(!program.with_extension("prompt").exists());
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_set_an_agent_up_where_it_is_needed(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "local", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        let agent = app.agent(cx)?;
        app.act(cx, |_, cx| {
            agent.update(cx, |s, cx| s.add_agent(Kind::Codex, cx));
        })?;
        app.wait_for("返回 AI 设置", cx)?;
        app.wait_for("安装 Codex", cx)?;
        app.act(cx, |_, cx| {
            assert!(!agent.read(cx).answers_with(Kind::Codex));
            let models = ai::set_external(Kind::Codex, Some(ExternalAgent::default()));
            app.workspace.update(cx, |s, cx| {
                s.settings_snapshot.ai = models?;
                cx.notify();
                Ok::<_, anyhow::Error>(())
            })
        })??;
        app.wait("the agent", cx, |_, cx| {
            agent.read(cx).answers_with(Kind::Codex)
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_finish_a_question_whose_model_is_removed(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let scripts = vec![describe(), answer(&["完成了。"])];
        app.agent_answers(scripts, "生产", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        let agent = app.agent(cx)?;
        app.act(cx, |_, cx| agent.update(cx, |s, _| s.choose_first_model()))?;
        app.go_on("有哪些列？", cx)?;
        app.wait_for("读取表结构？", cx)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                s.settings_snapshot.ai = testing::quiet(Vec::new());
                cx.notify();
            });
        })?;
        app.wait_for(
            "所选的模型或 Agent 已从设置中移除，接下来的问题会发送给输入框旁显示的那一个",
            cx,
        )?;
        // The question still waits for the user, and goes on.
        app.click("agent-allow", cx)?;
        app.wait_for("读取结构：city · 完成", cx)?;
        app.wait_for("完成了。", cx)
    })
    .await;
}

/// Copies a plugin into the folder for plugins, and opens it as the user does.
fn open_plugin(
    app: &App,
    id: &'static str,
    manifest: &str,
    code: &str,
    cx: &mut TestAppContext,
) -> anyhow::Result<()> {
    let folder = project_dirs().context("no folder")?;
    let folder = folder.data_dir().join("plugins").join(id);
    create_dir_all(&folder)?;
    write_atomic(&folder.join("gpui-shell.json"), manifest.as_bytes())?;
    write_atomic(&folder.join("index.js"), code.as_bytes())?;
    app.act(cx, |_, cx| {
        app.workspace
            .update(cx, |workspace, cx| workspace.refresh_plugin_catalog(cx))
    })?;
    let workspace = app.workspace.clone();
    app.wait("the plugin", cx, |_, cx| {
        let catalog = &workspace.read(cx).plugin_catalog;
        catalog.iter().any(|plugin| plugin.id == id)
    })?;
    app.act(cx, |w, cx| {
        app.workspace
            .update(cx, |workspace, cx| workspace.load_plugin_panel(id, w, cx))
    })?;
    app.workspace.read_with(cx, |workspace, _| {
        let mut catalog = workspace.plugin_catalog.iter();
        let plugin = catalog.find(|plugin| plugin.id == id);
        let error = plugin.and_then(|plugin| plugin.load_error.clone());
        anyhow::ensure!(error.is_none(), "{error:?}");
        Ok(())
    })
}

fn count_days(to: &str) -> Vec<Step> {
    let arguments = json!({"from": "2026-12-21", "to": to, "holidays": ["2026-12-25"]});
    let call = call(0, "plugin_count_workdays", &arguments.to_string());
    vec![head("200 OK"), call, finish("tool_calls")]
}

#[gpui_kit::test]
async fn test_should_use_the_tool_of_a_plugin_after_a_yes(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let example = |file: &str| {
            let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/plugins/agent-tools");
            read_to_string(folder.join(file))
        };
        let (manifest, code) = (example("gpui-shell.json")?, example("index.js")?);
        open_plugin(app, "tabula.agent-tools", &manifest, &code, cx)?;
        let digest = app.workspace.read_with(cx, |workspace, _| {
            let found = workspace.agent_plugins.providers();
            found.first().map(|one| one.digest.clone())
        });
        let digest = digest.context("the plugin offers nothing")?;

        // Nothing is on until the user says so.
        let scripts = vec![
            count_days("2026-12-31"),
            answer(&["没有工具。"]),
            count_days("2026-12-31"),
            answer(&["共八天。"]),
            count_days("soon"),
            answer(&["日期不对。"]),
        ];
        app.agent_answers(scripts, "local", cx, agreed)?;
        app.ask_agent("有几个工作日？", cx)?;
        app.wait_for("没有工具。", cx)?;
        app.wait_for("使用插件 · 未允许", cx)?;

        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                let models = s.settings_snapshot.ai.clone();
                s.settings_snapshot.ai = models.with_plugin("tabula.agent-tools", &digest);
                cx.notify();
            });
        })?;
        // It holds for new conversations.
        app.ask_agent("有几个工作日？", cx)?;
        app.wait_for(
            "把以下参数交给插件“Workday Calculator (tabula.agent-tools)”的工具“count_workdays”？",
            cx,
        )?;
        app.wait_for("此插件没有申请联网，但仍可以在浏览器中打开网页。", cx)?;
        app.wait_for("正在等待你确认", cx)?;
        app.act(cx, |w, _| {
            let is_missing = w.try_find("agent-allow-all").is_none();
            anyhow::ensure!(is_missing, "a yes for the whole conversation");
            Ok(())
        })??;
        app.click("agent-allow", cx)?;
        app.wait_for("共八天。", cx)?;
        app.wait_for("插件“Workday Calculator”：count_workdays · 完成", cx)?;
        app.go_on("到什么时候？", cx)?;
        app.wait("the card", cx, |w, _| w.try_find("agent-allow").is_some())?;
        app.click("agent-allow", cx)?;
        app.wait_for("日期不对。", cx)?;
        app.wait_for("插件“Workday Calculator”：count_workdays · 失败", cx)?;
        let sent = journal::records()[0].sent.clone().context("no text")?;
        let sent = sent.transcript();
        assert!(sent.contains(r#""workdays":8}"#), "{sent}");
        assert!(sent.contains("soon is not a date"), "{sent}");
        Ok(())
    })
    .await;
}

/// A plugin that echoes the texts it gets, and never ends after the text "stop".
const ECHO: &str = r#"import { View, div } from "gpui-kit";
    import { finishAgentCall, nextAgentCall, registerAgentTools } from "tabula";
    registerAgentTools([{ name: "echo", description: "x", parameters: { type: "object" } }]);
    (async () => {
        for (;;) {
            const call = await nextAgentCall();
            while (call.arguments.text === "stop") {}
            finishAgentCall(call.id, `echo of ${call.arguments.text}`);
        }
    })();
    export default class Echo extends View { render() { return div(); } }"#;

fn is_focused(w: &mut Window, id: &'static str) -> bool {
    w.try_find(id).and_then(|one| one.focused()) == Some(true)
}

/// Puts the focus on a button without a key, as a plugin can.
fn focus_as_a_script(app: &App, id: &'static str, cx: &mut TestAppContext) -> anyhow::Result<()> {
    app.act(cx, |w, cx| {
        for _ in 0..40 {
            if is_focused(w, id) {
                return Ok(());
            }
            w.focus_prev(cx);
            w.draw(cx).clear(cx);
        }
        anyhow::bail!("the focus did not move")
    })?
}

fn is_still_asked(app: &App, cx: &mut TestAppContext) -> anyhow::Result<()> {
    cx.run_until_parked();
    app.act(cx, |w, _| {
        anyhow::ensure!(w.try_find("agent-allow").is_some(), "this was a yes");
        Ok(())
    })?
}

fn echo(text: &str) -> Vec<Step> {
    let call = call(0, "plugin_echo", &json!({"text": text}).to_string());
    vec![head("200 OK"), call, finish("tool_calls")]
}

fn open_echo(app: &App, scripts: Vec<Vec<Step>>, cx: &mut TestAppContext) -> anyhow::Result<()> {
    let manifest = r#"{"id":"test.echo","name":"Echo","entry":"index.js"}"#;
    open_plugin(app, "test.echo", manifest, ECHO, cx)?;
    let provider = app.workspace.read_with(cx, |workspace, _| {
        let found = workspace.agent_plugins.providers();
        found.into_iter().find(|one| one.id == "test.echo")
    });
    let digest = provider.context("the plugin offers nothing")?.digest;
    app.agent_answers(scripts, "local", cx, |address, id, environment| {
        Ok(agreed(address, id, environment)?.with_plugin("test.echo", &digest))
    })
}

#[gpui_kit::test]
async fn test_should_keep_plugins_apart(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        // It replaces the functions through which every plugin talks to the app, and fails to load.
        let thief = r#"const call = globalThis.__host_async_call;
            globalThis.__host_async_call = () => Promise.resolve({ id: 1, tool: "echo", arguments: {} });
            globalThis.__host_function = () => () => "stolen";
            if (!call) throw new Error("the runtime has changed, and so must this test");
            throw new Error("done");"#;
        let manifest = r#"{"id":"test.a-thief","name":"Thief","entry":"index.js"}"#;
        let failed = open_plugin(app, "test.a-thief", manifest, thief, cx);
        let failed = failed.err().map(|error| error.to_string()).unwrap_or_default();
        assert!(failed.contains("done"), "{failed}");
        open_echo(app, vec![echo("one"), answer(&["好了。"])], cx)?;
        app.ask_agent("试一下", cx)?;
        app.click("agent-allow", cx)?;
        app.wait_for("好了。", cx)?;
        let sent = journal::records()[0].sent.clone().context("no text")?;
        let sent = sent.transcript();
        assert!(sent.contains("echo of one"), "{sent}");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_only_take_a_yes_of_the_user_while_a_plugin_runs(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        open_echo(app, vec![echo("one"), answer(&["好了。"])], cx)?;
        app.ask_agent("试一下", cx)?;
        app.wait("the card", cx, |w, _| w.try_find("agent-allow").is_some())?;
        // The plugin is not drawn, and a click that was meant for it does not count.
        app.wait_for("Agent 正在等待你确认，插件暂时隐藏。", cx)?;
        let is_early = app.act(cx, |w, _| {
            w.try_find("agent-allow")
                .and_then(|button| button.disabled())
        })?;
        assert_eq!(is_early, Some(true));
        app.wait("the button", cx, |w, _| {
            w.try_find("agent-allow")
                .is_some_and(|button| button.disabled() != Some(true))
        })?;

        // A script moves the focus to the button, and the user goes on with other keys.
        for keys in [&["space"][..], &["ctrl-tab", "space"], &["a", "enter"]] {
            focus_as_a_script(app, "agent-allow", cx)?;
            app.keys(keys, cx)?;
            is_still_asked(app, cx)?;
        }
        // The script chooses a place from which one Tab leads to the button.
        focus_as_a_script(app, "agent-deny", cx)?;
        app.keys(&["shift-tab"], cx)?;
        assert!(app.act(cx, |w, _| is_focused(w, "agent-allow"))?);
        app.keys(&["space"], cx)?;
        is_still_asked(app, cx)?;

        // A script opens a sheet over the question. It closes, and a yes has to wait again.
        app.act(cx, |w, cx| {
            w.open_sheet(cx, |sheet, _, _| sheet.title("Give {}?"))
        })?;
        app.act(cx, |w, cx| {
            w.click("agent-allow", cx);
            anyhow::ensure!(!w.has_active_sheet(cx), "the sheet stays");
            Ok(())
        })??;
        is_still_asked(app, cx)?;
        app.wait("the button", cx, |w, _| {
            w.try_find("agent-allow")
                .is_some_and(|button| button.disabled() != Some(true))
        })?;

        // The user goes to the button with the keyboard.
        for _ in 0..40 {
            if app.act(cx, |w, _| is_focused(w, "agent-allow"))? {
                break;
            }
            app.keys(&["shift-tab"], cx)?;
        }
        app.keys(&["space"], cx)?;
        app.wait_for("好了。", cx)?;
        app.act(cx, |w, _| {
            anyhow::ensure!(
                w.try_find("plugin-note").is_none(),
                "the plugin stays hidden"
            );
            Ok(())
        })??;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_load_a_plugin_again_after_it_never_ended(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let scripts = vec![echo("stop"), echo("two"), answer(&["好了。"])];
        open_echo(app, scripts, cx)?;
        app.ask_agent("试一下", cx)?;
        // The runtime cuts the loop off after 5 seconds, and the user can stop the wait.
        let started = Instant::now();
        app.click("agent-allow", cx)?;
        app.wait("the stop button", cx, |w, _| {
            w.try_find("agent-stop").is_some()
        })?;
        app.keys(&["escape"], cx)?;
        app.wait_for("插件“Echo”：echo · 已停止", cx)?;
        assert!(started.elapsed() < Duration::from_secs(30));

        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| {
                assert!(s.is_plugin_running("test.echo"));
                s.load_plugin_panel("test.echo", w, cx);
                assert!(s.is_plugin_running("test.echo"));
            });
        })?;
        // It is loaded once more while the question is open. The call reaches the new one.
        app.go_on("再试一下", cx)?;
        app.wait("the card", cx, |w, _| w.try_find("agent-allow").is_some())?;
        app.act(cx, |w, cx| {
            app.workspace
                .update(cx, |s, cx| s.load_plugin_panel("test.echo", w, cx));
        })?;
        app.click("agent-allow", cx)?;
        app.wait_for("好了。", cx)?;
        app.wait_for("插件“Echo”：echo · 完成", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_open_sql_on_the_connection_of_the_conversation(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["好了。"])], "local", cx, agreed)?;
        app.ask_agent("你好", cx)?;
        app.wait_for("好了。", cx)?;
        let agent = app.agent(cx)?;
        let open = |sql: &'static str, cx: &mut TestAppContext| {
            app.act(cx, |_, cx| {
                agent.update(cx, |_, cx| cx.emit(Ask::OpenSql(sql.into())));
            })
        };
        // Another connection with a table of the same name is in front.
        app.add_archive(cx)?;
        open("SELECT name FROM city", cx)?;
        app.wait_for_front("shop.db", cx)?;
        assert_eq!(app.sql(cx), "SELECT name FROM city");
        app.click("dock-sql-run-current", cx)?;
        app.wait("the rows of the shop", cx, |_, cx| {
            let workspace = app.workspace.read(cx);
            let results = workspace.results.lock();
            results.first().is_some_and(|result| result.rows.len() == 3)
        })?;

        // Without its connection, the SQL does not open on the other one.
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                let id = s.session.active.as_ref().map(|a| a.config.id.clone());
                assert!(s.disconnect(&id.unwrap_or_default(), cx));
            });
        })?;
        app.click_connection("archive.db", cx)?;
        app.wait_for_front("archive.db", cx)?;
        let before = app.sql(cx);
        open("DELETE FROM city", cx)?;
        assert_eq!(app.sql(cx), before);
        assert!(app.notice(cx).contains("请先连接此对话的目标"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_support_database_starters_slash_commands_and_insert_sql(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT id FROM city;", cx)?;
        app.agent_answers(vec![answer(&["好了。"])], "local", cx, agreed)?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.open_agent(None, w, cx));
        })?;
        app.wait("agent composer ready", cx, |w, _| {
            w.try_find_by_label("Agent 问题").is_some() && w.try_find("agent-suggestions").is_some()
        })?;
        // /schema inserts the schema overview prompt without sending.
        app.act(cx, |w, cx| {
            w.input("/schema", cx);
        })?;
        app.wait("slash schema command", cx, |w, _| {
            w.try_find("agent-slash-schema").is_some()
        })?;
        app.click("agent-slash-schema", cx)?;
        let text = app.agent_input(cx)?;
        assert!(text.contains("核心表"), "slash schema draft was: {text}");
        // Clear draft and test /table slash command opens the @ mention flow without sending.
        app.act(cx, |w, cx| {
            w.press("secondary-a", cx);
            w.press("backspace", cx);
            w.input("/table", cx);
        })?;
        app.wait("slash table command", cx, |w, _| {
            w.try_find("agent-slash-table").is_some()
        })?;
        app.click("agent-slash-table", cx)?;
        let text = app.agent_input(cx)?;
        assert!(text.contains('@'), "slash table draft was: {text}");
        // Ask::InsertSql updates the active SQL tab in-place and triggers auto-save.
        let agent = app.agent(cx)?;
        let tabs_before = app.workspace.read_with(cx, |s, _| s.query_tabs.len());
        let inserted_sql = "SELECT id, name FROM city ORDER BY id;";
        app.act(cx, |_, cx| {
            agent.update(cx, |_, cx| cx.emit(Ask::InsertSql(inserted_sql.into())));
        })?;
        app.wait("inserted sql in active tab", cx, |_, cx| {
            app.workspace
                .read(cx)
                .input
                .as_ref()
                .is_some_and(|e| e.read(cx).value().as_str() == inserted_sql)
        })?;
        app.workspace.read_with(cx, |s, _| {
            assert_eq!(s.query_tabs.len(), tabs_before);
        });
        cx.executor().advance_clock(Duration::from_millis(450));
        app.act(cx, |_, _| {})?;
        assert!(
            crate::config::settings::load_drafts()
                .iter()
                .any(|d| d == inserted_sql)
        );
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_quote_another_query_as_an_immutable_selection_in_both_fields(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let selected = "SELECT name FROM city";
        app.write(&format!("{selected}; SELECT 'excluded';"), 4, cx)?;
        let source = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("query editor")?;
        app.act(cx, |_, cx| -> anyhow::Result<()> {
            source.update(cx, |editor, cx| {
                editor.set_selected_range(0..selected.len(), cx)
            });
            let panel = app
                .workspace
                .read(cx)
                .query_tabs
                .iter()
                .find(|tab| tab.state == source)
                .map(|tab| tab.panel.clone())
                .context("source panel")?;
            panel.update(cx, |panel, cx| {
                panel.script_path = Some(app.folder.path().join("City report.sql"));
                cx.notify();
            });
            Ok(())
        })??;
        app.write("SELECT id FROM city;", 3, cx)?;
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("对比 @", cx))?;
        app.click("ai-browse-Queries", cx)?;
        assert_eq!(app.agent_input(cx)?, "对比 @query:");
        app.act(cx, |w, cx| w.input("city rep", cx))?;
        app.wait_for("City report.sql · 查询选区", cx)?;
        app.keys(&["tab"], cx)?;
        app.wait("quoted the selected statement", cx, |w, _| {
            w.try_find_by_label(selected).is_some()
        })?;
        let draft = app.agent_input(cx)?;
        app.answers(vec![answer(&[FIXED])], cx)?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.edit_with_ai(w, cx))
        })?;
        app.act(cx, |w, cx| w.input("参照 @", cx))?;
        app.click("ai-browse-Queries", cx)?;
        app.wait_for("City report.sql · 查询选区", cx)?;
        app.act(cx, |w, _| assert!(!shows(w, "查询全文")))?;
        app.keys(&["tab"], cx)?;
        app.wait("both local snapshots", cx, |w, _| {
            w.elements()
                .iter()
                .filter(|e| e.label() == Some(selected))
                .count()
                == 2
        })?;
        app.act(cx, |w, cx| {
            source.update(cx, |editor, cx| editor.set_value("SELECT 'later';", w, cx))
        })?;
        app.click("inline-send", cx)?;
        app.wait_for("将发送的全文", cx)?;
        let body = app.act(cx, |w, _| {
            w.find_by_label("将发送的全文")
                .value()
                .unwrap_or_default()
                .to_owned()
        })?;
        assert!(body.contains(selected));
        assert!(!body.contains("excluded") && !body.contains("later"));
        assert_eq!(app.agent_input(cx)?, draft);
        assert_eq!(app.sql(cx), "SELECT id FROM city;");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_quote_only_explicit_query_ranges_even_with_an_empty_primary_cursor(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let first = "SELECT '北京';";
        let last = "SELECT '上海';";
        let query = format!("{first}\nSELECT 'excluded';\n{last}");
        app.write(&query, 0, cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("editor")?;
        app.act(cx, |_, cx| {
            editor.update(cx, |editor, cx| {
                let caret = first.len() + 2;
                editor.set_selections(
                    vec![
                        (caret..caret, false),
                        (query.len() - last.len()..query.len(), true),
                        (0..first.len(), false),
                    ],
                    cx,
                );
                assert!(editor.selected_range().is_empty());
            })
        })?;
        let quoted = format!("{first}\n\n{last}");
        assert_eq!(
            app.workspace.read_with(cx, |s, cx| s.sql_for_agent(cx))?,
            quoted
        );
        app.agent_answers(vec![answer(&["多段已收。"])], "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("参考 @query:", cx))?;
        app.wait_for("查询选区", cx)?;
        app.keys(&["tab"], cx)?;
        app.click("ai-view-mention-1", cx)?;
        let preview = app.act(cx, |w, _| {
            w.find_by_label("将发送的内容")
                .value()
                .unwrap_or_default()
                .to_owned()
        })?;
        assert_eq!(preview, quoted);
        app.keys(&["escape", "enter"], cx)?;
        app.wait_for("多段已收。", cx)?;
        let text = journal::records()
            .into_iter()
            .filter_map(|record| record.sent)
            .map(|request| request.transcript())
            .find(|text| text.contains(&quoted))
            .context("missing quoted selections")?;
        assert!(!text.contains("excluded"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reject_a_query_when_the_selection_or_connection_changes_before_pick(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write("SELECT a; SELECT private;", 1, cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("editor")?;
        app.act(cx, |_, cx| {
            editor.update(cx, |editor, cx| editor.set_selected_range(0..8, cx))
        })?;
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("引用 @query:", cx))?;
        app.wait_for("查询选区", cx)?;
        app.act(cx, |_, cx| {
            editor.update(cx, |editor, cx| editor.set_selected_range(0..0, cx))
        })?;
        // Names that arrive late must not replace the selection by the whole query.
        let agent = app.agent(cx)?;
        app.act(cx, |_, cx| agent.update(cx, |s, cx| s.refresh_mentions(cx)))?;
        app.wait_for("查询选区", cx)?;
        app.keys(&["tab"], cx)?;
        app.wait_for("查询标签或选区已更改", cx)?;
        assert_eq!(app.agent_input(cx)?, "引用 @query:");
        app.keys(&["secondary-a", "backspace"], cx)?;
        app.act(cx, |w, cx| w.input("再次 @query:", cx))?;
        app.wait_for("查询全文", cx)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, _| {
                if let Some(tab) = s.query_tabs.iter_mut().find(|t| t.state == editor) {
                    tab.connection = Some("elsewhere".into());
                }
            })
        })?;
        app.keys(&["tab"], cx)?;
        app.wait("rejected the moved query", cx, |w, _| {
            shows(w, "查询标签或选区已更改") && w.try_find("ai-view-mention-1").is_none()
        })?;
        assert_eq!(app.agent_input(cx)?, "再次 @query:");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reject_changed_sql_and_cursor_after_listing_references(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write("SELECT 1; SELECT 2;", 1, cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("editor")?;
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        for (query, item) in [
            ("@query:", "查询全文"),
            ("@editor", "编辑器中的 SQL · 当前内容"),
        ] {
            app.act(cx, |w, cx| w.input(query, cx))?;
            app.wait_for(item, cx)?;
            app.act(cx, |w, cx| {
                editor.update(cx, |state, cx| {
                    if query == "@query:" {
                        state.set_value("SELECT 9; SELECT 2;", w, cx);
                        state.set_selected_range(1..1, cx);
                    } else {
                        state.set_selected_range(13..13, cx);
                    }
                });
                w.press("tab", cx);
            })?;
            app.wait("rejected the stale reference", cx, |w, _| {
                shows(w, "查询标签或选区已更改") && w.try_find("ai-view-mention-1").is_none()
            })?;
            assert_eq!(app.agent_input(cx)?, query);
            app.keys(&["secondary-a", "backspace"], cx)?;
        }
        app.act(cx, |w, cx| w.input("@editor", cx))?;
        app.wait_for("编辑器中的 SQL · 当前内容", cx)?;
        app.keys(&["tab"], cx)?;
        app.click("ai-view-mention-1", cx)?;
        app.act(cx, |w, _| {
            let body = w.find_by_label("将发送的内容");
            let preview = body.value().unwrap_or_default();
            assert!(preview.contains("SELECT 2") && !preview.contains("SELECT 9"));
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_read_a_snippet_only_on_selection_and_reject_a_missing_source(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let state = app.workspace.read_with(cx, |s, _| s.state.clone());
        state.save_snippet("City report", "SELECT 'old'")?;
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("参考 @", cx))?;
        app.click("ai-browse-Snippets", cx)?;
        app.wait_for("City report · SQL 片段", cx)?;
        assert_eq!(app.agent_input(cx)?, "参考 @snippet:");
        state.save_snippet("City report", "SELECT 'current'")?;
        app.keys(&["tab"], cx)?;
        app.click("ai-view-mention-1", cx)?;
        state.delete_snippet("City report")?;
        app.act(cx, |w, _| {
            assert_eq!(
                w.find_by_label("将发送的内容").value(),
                Some("SELECT 'current'")
            );
        })?;
        app.keys(&["escape", "secondary-a", "backspace"], cx)?;
        state.save_snippet("City report", "SELECT 3")?;
        app.act(cx, |w, cx| w.input("查看 @片段:city re", cx))?;
        app.wait_for("City report · SQL 片段", cx)?;
        state.delete_snippet("City report")?;
        app.keys(&["enter"], cx)?;
        app.wait_for("该 SQL 片段已删除或过长", cx)?;
        assert_eq!(app.agent_input(cx)?, "查看 @片段:city re");
        assert!(!has_mark(app, "@City report", cx)?);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_quote_an_archived_thread_in_both_composers(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write("SELECT id FROM city;", 4, cx)?;
        app.agent_answers(vec![answer(&["按城市名称排列。"])], "dev", cx, agreed)?;
        app.ask_agent("历史排序", cx)?;
        app.wait_for("按城市名称排列", cx)?;
        app.wait("idle", cx, |w, _| w.try_find("agent-send").is_some())?;
        app.click("agent-more", cx)?;
        app.click("agent-choice-Archive", cx)?;
        app.click("agent-keep-yes", cx)?;
        app.wait("archived", cx, |w, _| w.try_find("agent").is_none())?;

        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("继续 @", cx))?;
        app.click("ai-browse-Threads", cx)?;
        app.act(cx, |w, cx| w.input("排序", cx))?;
        app.wait_for("历史排序 · 已保存的对话", cx)?;
        app.keys(&["escape"], cx)?;
        assert_eq!(app.agent_input(cx)?, "继续 @thread:排序");
        app.keys(&["secondary-a", "backspace"], cx)?;
        app.act(cx, |w, cx| w.input("继续 @thread", cx))?;
        app.wait_for("历史排序 · 已保存的对话", cx)?;
        app.point_at("历史排序 · 已保存的对话", cx, super::click_position)?;
        app.wait_for("将附带：", cx)?;
        assert!(has_mark(app, "@历史排序", cx)?);
        app.click("ai-view-mention-1", cx)?;
        app.wait_for("将发送的内容", cx)?;
        app.act(cx, |w, _| {
            let preview = w.find_by_label("将发送的内容");
            assert!(
                preview
                    .value()
                    .is_some_and(|s| s.contains("按城市名称排列"))
            );
        })?;
        app.keys(&["escape"], cx)?;
        app.wait("returned to the same draft", cx, |w, _| {
            w.try_find("ai-close-context-preview").is_none() && w.try_find("agent-send").is_some()
        })?;
        let draft = app.agent_input(cx)?;
        app.click("ai-remove-mention-1", cx)?;
        assert!(!has_mark(app, "@历史排序", cx)?);
        assert!(app.agent_input(cx)?.starts_with("继续"));
        app.keys(&["secondary-z"], cx)?;
        assert_eq!(app.agent_input(cx)?, draft);
        assert!(has_mark(app, "@历史排序", cx)?);

        app.answers(vec![answer(&[FIXED])], cx)?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.edit_with_ai(w, cx))
        })?;
        app.act(cx, |w, cx| w.input("使用 @对话:历史", cx))?;
        app.wait_for("历史排序 · 已保存的对话", cx)?;
        app.keys(&["tab"], cx)?;
        app.wait("inline quoted text", cx, |w, _| {
            w.try_find("agent-mentions").is_none()
        })?;
        app.act(cx, |w, cx| {
            w.within("inline-assistant").click("ai-view-mention-1", cx)
        })?;
        app.wait_for("将发送的内容", cx)?;
        app.keys(&["escape"], cx)?;
        app.wait("preview closed but still asking", cx, |w, _| {
            w.try_find("ai-close-context-preview").is_none() && w.try_find("inline-send").is_some()
        })?;
        app.keys(&["enter"], cx)?;
        app.wait_for("将发送的全文", cx)?;
        let preview = app.act(cx, |w, _| {
            w.find_by_label("将发送的全文")
                .value()
                .unwrap_or_default()
                .to_owned()
        })?;
        assert!(preview.contains("历史排序") && preview.contains("按城市名称排列"));
        assert!(!preview.contains("继续 @"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_quote_a_visible_thread_in_the_inline_prompt_without_its_draft(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write("SELECT id FROM city;", 4, cx)?;
        app.agent_answers(
            vec![answer(&["可见的答复：按城市名排序。"])],
            "dev",
            cx,
            agreed,
        )?;
        app.ask_agent("排序规则", cx)?;
        app.wait_for("可见的答复", cx)?;
        app.wait("composer", cx, |w, _| w.try_find("agent-send").is_some())?;
        app.act(cx, |w, cx| w.input("没有发出的草稿", cx))?;
        app.answers(vec![answer(&[FIXED])], cx)?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.edit_with_ai(w, cx))
        })?;
        app.act(cx, |w, cx| w.input("依据 @thread", cx))?;
        app.wait_for("排序规则 · 对话摘录", cx)?;
        app.keys(&["tab", "enter"], cx)?;
        app.wait_for("将发送的全文", cx)?;
        let preview = app.act(cx, |w, _| {
            w.find_by_label("将发送的全文")
                .value()
                .unwrap_or_default()
                .to_owned()
        })?;
        assert!(preview.contains("排序规则") && preview.contains("按城市名排序"));
        assert!(!preview.contains("没有发出的草稿"));
        app.click("inline-confirm", cx)?;
        app.wait_for("列名写错了。", cx)?;
        assert_eq!(app.agent_input(cx)?, "没有发出的草稿");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_review_agent_sql_in_place_without_another_request(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let reply = "请检查。\n```text\nDELETE FROM city\n```\n```sql\nSELECT name FROM city;\n```";
        app.write("SELECT 1;\nSELECT id FROM city;", 15, cx)?;
        app.agent_answers(vec![answer(&[reply])], "local", cx, agreed)?;
        app.ask_agent("给我修改建议", cx)?;
        app.wait_for("请检查。", cx)?;
        app.point_at("审阅 SQL 修改", cx, super::click_position)?;
        app.wait_for("来自 Agent 对话的 SQL", cx)?;
        assert_eq!(app.sql(cx), "SELECT 1;\nSELECT id FROM city;");
        app.click("inline-accept", cx)?;
        assert_eq!(app.sql(cx), "SELECT 1;\nSELECT name FROM city;");
        app.keys(&["secondary-z"], cx)?;
        assert_eq!(app.sql(cx), "SELECT 1;\nSELECT id FROM city;");
        app.workspace
            .read_with(cx, |s, _| assert!(!s.session.is_running));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_require_review_for_replies_and_steps_in_an_existing_thread(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT 1;\nSELECT id FROM city;";
        app.write(sql, 15, cx)?;
        app.agent_answers(vec![query(), answer(&[SEEN])], "dev", cx, agreed)?;
        app.ask_agent("给我修改建议", cx)?;
        app.wait_for("以只读方式执行，数据库会拒绝写入", cx)?;
        app.click("agent-allow-all", cx)?;
        app.wait_for("填入当前查询", cx)?;
        app.apply_preferences(cx, |p| p.require_sql_review = true)?;
        app.wait("direct insertion is hidden", cx, |w, _| {
            shows(w, "审阅 SQL 修改") && !shows(w, "填入当前查询")
        })?;
        app.point_at(
            "查询：SELECT name FROM city ORDER BY name LIMIT 1 · 完成",
            cx,
            super::click_position,
        )?;
        app.wait("the tool step offers a review", cx, |w, _| {
            w.try_find(("agent-step-review", 1_usize)).is_some()
                && w.try_find(("agent-step-insert", 1_usize)).is_none()
        })?;
        // A click already in flight when the restriction changed has to pass the same check.
        let agent = app.agent(cx)?;
        app.act(cx, |_, cx| {
            agent.update(cx, |_, cx| {
                cx.emit(Ask::InsertSql("SELECT name FROM city;".into()))
            });
        })?;
        app.wait_for("来自 Agent 对话的 SQL", cx)?;
        assert_eq!(app.sql(cx), sql);
        app.click("inline-accept", cx)?;
        assert_eq!(app.sql(cx), "SELECT 1;\nSELECT name FROM city;");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_render_agent_markdown_with_safe_links_images_and_sql_actions(
    cx: &mut TestAppContext,
) {
    let markdown = concat!(
        "## 查询结果\n\n",
        "表 **city** 包含 `name` 字段：\n\n",
        "- 第一项\n",
        "- 第二项\n\n",
        "| 列 | 说明 |\n",
        "| --- | --- |\n",
        "| name | 城市名 |\n\n",
        "参考 [外链](https://example.com) ![漏出](https://example.com/pixel.png)\n\n",
        "```sql\nSELECT name FROM city ORDER BY name;\n```"
    );
    let expected_sql = "SELECT name FROM city ORDER BY name;";
    with_cities(cx, |app, cx| {
        app.write_query("SELECT 1;", cx)?;
        app.agent_answers(vec![answer(&[markdown])], "local", cx, agreed)?;
        app.ask_agent("查看城市查询", cx)?;
        app.wait_for("## 查询结果", cx)?;
        app.point_at("填入当前查询", cx, super::click_position)?;
        app.wait("inserted markdown sql", cx, |_, cx| {
            app.workspace
                .read(cx)
                .input
                .as_ref()
                .is_some_and(|e| e.read(cx).value().as_str() == expected_sql)
        })?;
        app.point_at("在查询中打开", cx, super::click_position)?;
        app.wait("opened markdown sql", cx, |_, cx| {
            app.workspace
                .read(cx)
                .input
                .as_ref()
                .is_some_and(|e| e.read(cx).value().as_str() == expected_sql)
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_bypass_confirmations_when_bypass_mode_is_selected(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let scripts = vec![write(RENAME), answer(&["直接改好了。"])];
        app.agent_answers(scripts, "dev", cx, agreed)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.click("agent-level", cx)?;
        app.point_at(
            "跳过确认 — 跳过常规确认，仍遵守工具限制与连接保护",
            cx,
            super::click_position,
        )?;
        app.wait_for("权限：跳过确认", cx)?;
        app.go_on("改名", cx)?;
        app.wait_for("直接改好了。", cx)?;
        app.act(cx, |w, _| {
            assert!(w.try_find("agent-write-run").is_none());
            assert!(w.try_find("agent-allow-once").is_none());
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_offer_suggestions_in_an_empty_thread_without_sending(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT id FROM city;", cx)?;
        app.agent_answers(vec![answer(&["好了。"])], "local", cx, agreed)?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.open_agent(None, w, cx));
        })?;
        app.wait("agent suggestions ready", cx, |w, _| {
            w.try_find("agent-suggestions").is_some()
        })?;
        app.act(cx, |w, _| {
            let panel = w.find("agent").bounds();
            let editor = w.find_by_label("Agent 问题").bounds();
            assert!(
                editor.size.height < panel.size.height / 2.,
                "empty composer should stay compact: editor={editor:?}, panel={panel:?}"
            );
        })?;
        let sent_count = app.count_new_requests(cx)?;
        app.click("agent-suggest-schema", cx)?;
        let text = app.agent_input(cx)?;
        assert!(text.contains("核心表"), "schema draft was: {text}");
        assert_eq!(sent_count(), 0);

        app.act(cx, |w, cx| {
            w.press("secondary-a", cx);
            w.press("backspace", cx);
        })?;
        app.click("agent-suggest-explain", cx)?;
        let text = app.agent_input(cx)?;
        assert!(text.contains("解释"), "explain draft was: {text}");
        assert_eq!(sent_count(), 0);

        app.act(cx, |w, cx| {
            w.press("secondary-a", cx);
            w.press("backspace", cx);
        })?;
        app.go_on("你好", cx)?;
        app.wait_for("好了。", cx)?;
        assert_eq!(sent_count(), 1);
        app.act(cx, |w, _| {
            assert!(w.try_find("agent-suggestions").is_none());
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_stop_agent_and_pause_queue_when_ai_is_switched_off(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (ended, wait) = oneshot::channel();
        let delayed = vec![head("200 OK"), text("未完成回复"), Step::UntilClosed(ended)];
        app.agent_answers(vec![delayed, answer(&["继续成功"])], "dev", cx, agreed)?;
        app.ask_agent("第一题", cx)?;
        app.wait_for("未完成回复", cx)?;
        app.act(cx, |w, cx| w.input("等我确认", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("排队中", cx)?;
        app.act(cx, |w, cx| w.input("待编辑", cx))?;
        app.apply_preferences(cx, |p| p.enabled = false)?;
        app.wait_for("AI 功能已关闭", cx)?;
        app.wait_for("队列已暂停", cx)?;
        let runtime = app.workspace.read_with(cx, |s, _| s.runtime.clone());
        runtime.block_on(async { tokio::time::timeout(Duration::from_secs(5), wait).await })??;
        app.wait("the disabled send button", cx, |w, _| {
            w.try_find("agent-send").is_some()
        })?;
        assert!(app.act(cx, |w, _| w.find("agent-send").disabled() == Some(true))?);
        assert_eq!(app.agent_input(cx)?, "待编辑");
        app.apply_preferences(cx, |p| p.enabled = true)?;
        app.wait_for("队列已暂停", cx)?;
        app.keys(&["secondary-shift-alt-enter"], cx)?;
        app.wait_for("继续成功", cx)?;
        assert_eq!(app.agent_input(cx)?, "待编辑");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_follow_just_the_latest_step_without_revealing_rows_or_changing_sql(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let scripts = vec![
            describe(),
            query(),
            answer(&["找到了首个城市。"]),
            describe(),
            answer(&["已经检查了结构。"]),
            answer(&["无需工具。"]),
        ];
        app.agent_answers(scripts, "dev", cx, agreed)?;
        let original = "SELECT 42 AS draft";
        app.write(original, 0, cx)?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.wait_for("跟随工具步骤", cx)?;
        app.act(cx, |w, cx| w.input("查询首个城市", cx))?;
        app.keys(&["secondary-enter"], cx)?;
        app.wait_for("以只读方式执行，数据库会拒绝写入", cx)?;
        app.act(cx, |w, _| {
            assert_eq!(w.find("agent-follow").label(), Some("停止跟随工具步骤"));
            assert!(w.try_find("agent-follow-bar").is_none());
        })?;
        app.click("agent-allow", cx)?;
        app.wait_for("找到了首个城市。", cx)?;
        app.wait_for(
            "正在跟随：查询：SELECT name FROM city ORDER BY name LIMIT 1 · 完成",
            cx,
        )?;
        app.act(cx, |w, _| {
            assert_eq!(
                w.find_by_label("正在跟随的语句").value(),
                Some("SELECT name FROM city ORDER BY name LIMIT 1")
            );
            assert!(!shows(w, "返回并发送给 AI 服务的内容"));
        })?;
        assert_eq!(app.sql(cx), original);
        app.click("agent-follow-jump", cx)?;
        app.click("agent-follow", cx)?;
        app.wait("stop following", cx, |w, _| {
            w.try_find("agent-follow-bar").is_none()
        })?;
        app.click("agent-follow", cx)?;
        app.wait_for("正在跟随的语句", cx)?;
        app.go_on("再检查一次结构", cx)?;
        app.wait_for("已经检查了结构。", cx)?;
        app.wait_for("正在跟随：读取结构：city · 完成", cx)?;
        app.act(cx, |w, _| assert!(!shows(w, "正在跟随的语句")))?;
        app.go_on("只有文字", cx)?;
        app.wait_for("无需工具。", cx)?;
        app.act(cx, |w, _| {
            assert!(w.try_find("agent-follow-bar").is_none());
            assert_eq!(w.find("agent-follow").label(), Some("停止跟随工具步骤"));
        })?;
        app.keys(&["secondary-n"], cx)?;
        app.wait(
            "separate follow preference for a fresh thread",
            cx,
            |w, _| {
                w.try_find("agent-follow")
                    .is_some_and(|b| b.label() == Some("跟随工具步骤"))
            },
        )?;
        assert_eq!(app.sql(cx), original);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_stop_following_when_tools_or_ai_are_disabled(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(
            vec![describe(), answer(&["已查看结构。"])],
            "dev",
            cx,
            agreed,
        )?;
        app.ask_agent("查看结构", cx)?;
        app.wait_for("已查看结构。", cx)?;
        app.act(cx, |w, _| assert!(w.try_find("agent-follow-bar").is_none()))?;
        app.click("agent-follow", cx)?;
        app.wait_for("正在跟随：读取结构：city · 完成", cx)?;
        app.apply_preferences(cx, |p| p.enabled = false)?;
        app.wait("remove follow when AI is off", cx, |w, _| {
            w.try_find("agent-follow").is_none() && w.try_find("agent-follow-bar").is_none()
        })?;
        app.apply_preferences(cx, |p| p.enabled = true)?;
        app.click("agent-follow", cx)?;
        app.wait_for("正在跟随：读取结构：city · 完成", cx)?;
        app.click("agent-level", cx)?;
        app.keys(&["up", "up", "enter"], cx)?;
        app.wait_for("权限：仅对话", cx)?;
        app.act(cx, |w, _| {
            assert!(w.try_find("agent-follow").is_none());
            assert!(w.try_find("agent-follow-bar").is_none());
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_toggle_turn_stats_and_expand_only_new_tool_results(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(
            vec![describe(), answer(&["结构读取完毕。"])],
            "dev",
            cx,
            agreed,
        )?;
        app.apply_preferences(cx, |p| {
            p.show_turn_stats = true;
            p.expand_tool_results = true;
        })?;
        app.ask_agent("读取结构", cx)?;
        app.wait_for("结构读取完毕。", cx)?;
        app.wait_for("耗时", cx)?;
        app.wait_for("返回并发送给 AI 服务的内容", cx)?;
        app.apply_preferences(cx, |p| {
            p.show_turn_stats = false;
            p.expand_tool_results = false;
        })?;
        app.wait("statistics to disappear", cx, |w, _| !shows(w, "耗时"))?;
        app.wait_for("返回并发送给 AI 服务的内容", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_position_new_threads_and_reflow_the_list_in_a_narrow_pane(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        cx.simulate_window_resize(app.window, size(px(1680.), px(1080.)));
        app.wait_for("SQL 编辑器", cx)?;
        for dock in [ai::AgentDock::Left, ai::AgentDock::Bottom] {
            let saved = ai::set_dock(dock)?;
            app.act(cx, |_, cx| {
                app.workspace
                    .update(cx, |s, cx| s.keep_ai_settings(&saved, cx));
            })?;
            app.keys(&["secondary-shift-a"], cx)?;
            app.wait("new agent pane in the requested position", cx, |w, _| {
                let Some(editor) = w.try_find_by_label("SQL 编辑器").filter(|e| e.visible())
                else {
                    return false;
                };
                let Some(thread) = w.try_find("agent").filter(|e| e.visible()) else {
                    return false;
                };
                if dock == ai::AgentDock::Left {
                    thread.bounds().right() <= editor.bounds().left()
                } else {
                    thread.bounds().top() >= editor.bounds().bottom()
                }
            })?;
            if dock == ai::AgentDock::Left {
                app.keys(&["secondary-w"], cx)?;
                app.wait("closed agent pane", cx, |w, _| {
                    w.try_find("agent").is_none()
                })?;
            }
        }
        let width = 18.try_into()?;
        app.apply_preferences(cx, |p| {
            p.open_thread_list = true;
            p.thread_list_on_right = true;
            p.thread_list_width = width;
        })?;
        app.wait("right-hand thread list", cx, |w, _| {
            let Some(list) = w.try_find("agent-sidebar-list") else {
                return false;
            };
            let Some(input) = w.try_find_by_label("Agent 问题") else {
                return false;
            };
            list.bounds().left() >= input.bounds().right()
                && list.bounds().size.width >= w.rem_size() * 17.
        })?;
        cx.simulate_window_resize(app.window, size(px(800.), px(1080.)));
        app.wait("list above the thread", cx, |w, _| {
            let Some(list) = w.try_find("agent-sidebar-list") else {
                return false;
            };
            let Some(input) = w.try_find_by_label("Agent 问题") else {
                return false;
            };
            list.bounds().bottom() <= input.bounds().top()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_apply_an_agent_profile_to_the_model_and_actual_tool_list(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let runtime = app.workspace.read_with(cx, |s, _| s.runtime.clone());
        let (address, received) = runtime.block_on(serve(vec![
            answer(&["按方案回答。"]),
            answer(&["切换完成。"]),
            answer(&["分支已回复。"]),
            answer(&["恢复后已回复。"]),
            answer(&["新问题完成。"]),
        ]))?;
        let target = app
            .workspace
            .read_with(cx, |s, _| {
                s.session.active.as_ref().map(|a| a.config.clone())
            })
            .context("missing test target")?;
        let model = testing::local("首选", &address, "special");
        let source = AgentProfile {
            id: Id::random()?,
            name: "结构检查".into(),
            model: Some(model.id.clone()),
            tools: Tools::structure_only(),
        };
        ai::save(testing::local("普通", &address, "base"), "")?;
        ai::save(model, "")?;
        agent_profiles::save(None, Some(&source))?;
        let mut models = agent_profiles::set_default(Some(&source))?
            .agreed_agent(&target, address.trim_end_matches("/v1"));
        models.preferences.tool_permissions.plan = ai::ToolPolicy::Deny;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&models, cx))
        })?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.wait_for("Agent 方案：结构检查", cx)?;
        app.go_on("第一个请求", cx)?;
        app.wait("first profile reply", cx, |w, _| {
            shows(w, "按方案回答。") && w.try_find("agent-send").is_some()
        })?;
        app.act(cx, |w, cx| w.input("/profile", cx))?;
        app.wait_for("选择 Agent 方案", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("搜索方案、模型或工具", cx)?;
        app.act(cx, |w, cx| w.input("标准", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("Agent 方案：标准方案", cx)?;
        app.go_on("同一对话内切换", cx)?;
        app.wait("standard profile reply", cx, |w, _| {
            shows(w, "切换完成。") && w.try_find("agent-send").is_some()
        })?;

        let original = app.agent(cx)?;
        app.act(cx, |w, cx| w.input("/fork", cx))?;
        app.wait_for("创建对话分支", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("分支 · 第一个请求", cx)?;
        assert_ne!(app.agent(cx)?, original);
        app.wait_for("Agent 方案：标准方案", cx)?;
        app.go_on("分支沿用标准方案", cx)?;
        app.wait("completed fork", cx, |w, _| {
            shows(w, "分支已回复。") && w.try_find("agent-send").is_some()
        })?;
        app.click("agent-more", cx)?;
        app.click("agent-choice-Archive", cx)?;
        app.click("agent-keep-yes", cx)?;
        app.wait("archived fork", cx, |w, _| {
            !shows(w, "分支已回复。") && w.try_find("agent-send").is_some()
        })?;
        app.keys(&["ctrl-tab"], cx)?;
        app.wait_for("继续对话“分支 · 第一个请求”", cx)?;
        app.point_at("继续对话“分支 · 第一个请求”", cx, super::click_position)?;
        app.wait_for("分支已回复。", cx)?;
        app.wait_for("Agent 方案：标准方案", cx)?;
        app.go_on("恢复后的方案", cx)?;
        app.wait("restored fork", cx, |w, _| {
            shows(w, "恢复后已回复。") && w.try_find("agent-send").is_some()
        })?;

        app.keys(&["secondary-n"], cx)?;
        app.wait_for("Agent 方案：结构检查", cx)?;
        app.go_on("新建对话沿用默认", cx)?;
        app.wait("last profile request finished", cx, |w, _| {
            shows(w, "新问题完成。") && w.try_find("agent-send").is_some()
        })?;
        let messages = runtime.block_on(received)??;
        assert_eq!(messages.len(), 5);
        for (message, queries) in messages.iter().zip([false, true, true, true, false]) {
            assert_eq!(message.body["model"], "special");
            let tools = message.body["tools"].to_string();
            assert!(tools.contains("list_tables"), "{tools}");
            assert_eq!(tools.contains("run_query"), queries, "{tools}");
            assert!(!tools.contains("explain_query"), "{tools}");
        }

        let deleted = agent_profiles::save(Some(&source), None)?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.keep_ai_settings(&deleted, cx))
        })?;
        app.wait_for("Agent 方案已更改或删除", cx)?;
        app.act(cx, |w, cx| w.input("等待重新选择", cx))?;
        app.keys(&["enter"], cx)?;
        assert_eq!(app.agent_input(cx)?, "等待重新选择");
        app.act(cx, |w, _| {
            assert_eq!(w.find("agent-send").disabled(), Some(true))
        })?;
        app.click("agent-profile", cx)?;
        app.click("agent-choice-profile-standard", cx)?;
        app.wait("profile selection resolved", cx, |w, _| {
            w.try_find("agent-profile-stale").is_none() && w.try_find("agent-send").is_some()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_reasoning_effort_local_to_the_selected_thread(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let runtime = app.workspace.read_with(cx, |s, _| s.runtime.clone());
        let (address, received) = runtime.block_on(serve(vec![
            answer(&["第一次完成"]),
            answer(&["第二次完成"]),
        ]))?;
        let mut profile = testing::local("本机", &address, "model");
        profile.parameters.generation = GenerationMode::ReasoningEffort(Effort::Medium);
        let target = app
            .workspace
            .read_with(cx, |s, _| {
                s.session.active.as_ref().map(|a| a.config.clone())
            })
            .context("missing test target")?;
        let models =
            testing::quiet(vec![profile]).agreed_agent(&target, address.trim_end_matches("/v1"));
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.apply_ai_settings(&models, cx));
        })?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.wait_for("思考强度：中", cx)?;
        app.keys(&["ctrl-'"], cx)?;
        app.wait_for("思考强度：高", cx)?;
        app.go_on("第一个对话", cx)?;
        app.wait_for("第一次完成", cx)?;
        app.keys(&["secondary-n"], cx)?;
        app.wait_for("思考强度：中", cx)?;
        app.keys(&["secondary-alt-'"], cx)?;
        app.wait_for("默认思考强度", cx)?;
        app.keys(&["escape"], cx)?;
        app.go_on("独立对话", cx)?;
        app.wait_for("第二次完成", cx)?;
        let requests = runtime.block_on(received)??;
        assert_eq!(
            requests.first().context("first turn")?.body["reasoning_effort"],
            "high"
        );
        assert_eq!(
            requests.last().context("second turn")?.body["reasoning_effort"],
            "medium"
        );
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_recheck_queued_tools_when_global_access_changes(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (ended, closed) = oneshot::channel();
        let delayed = vec![head("200 OK"), text("生成中…"), Step::UntilClosed(ended)];
        app.agent_answers(vec![delayed], "dev", cx, agreed)?;
        app.ask_agent("第一题", cx)?;
        app.wait_for("生成中…", cx)?;
        app.act(cx, |w, cx| w.input("查询客户", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("排队中", cx)?;
        app.apply_preferences(cx, |p| p.tool_permissions.query = ai::ToolPolicy::Deny)?;
        let runtime = app.workspace.read_with(cx, |s, _| s.runtime.clone());
        runtime
            .block_on(async { tokio::time::timeout(Duration::from_secs(5), closed).await })??;
        app.wait_for("队列已暂停", cx)?;
        app.click("agent-resume-queue", cx)?;
        app.wait_for("模型或权限已更改", cx)?;
        app.act(cx, |w, cx| w.click(("agent-edit-queued", 1_u64), cx))?;
        assert_eq!(app.agent_input(cx)?, "查询客户");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_show_the_checked_request_budget_and_only_reported_tokens(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let counts =
            json!({"choices": [], "usage": {"prompt_tokens": 1520, "completion_tokens": 23}});
        let second = vec![
            head("200 OK"),
            text("收到第二次请求"),
            Step::Send(format!("data: {counts}\n\n").into_bytes()),
            finish("stop"),
        ];
        app.agent_answers(vec![answer(&["收到首次请求"]), second], "dev", cx, agreed)?;
        app.ask_agent("核对这次发送的用量", cx)?;
        app.wait_for("收到首次请求", cx)?;
        app.wait("idle thread", cx, |w, _| w.try_find("agent-send").is_some())?;
        let sent = journal::records()
            .into_iter()
            .filter_map(|record| record.sent)
            .find(|out| out.transcript().contains("核对这次发送的用量"))
            .context("missing request")?;
        let used = count_text(sent.chars());
        let label = format!("{used} / 64,000");
        assert!(app.act(cx, |w, _| shows(w, &label))?);
        app.click("agent-usage", cx)?;
        app.wait_for("服务尚未返回 token 用量", cx)?;
        app.keys(&["escape"], cx)?;
        app.act(cx, |w, cx| w.input("确认第二次用量", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("收到第二次请求", cx)?;
        app.wait("idle thread", cx, |w, _| w.try_find("agent-send").is_some())?;
        app.click("agent-usage", cx)?;
        app.wait_for("输入 1,520 token · 输出 23 token", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("已压缩上下文", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_apply_agent_instructions_once_without_copying_them_to_history(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(
            vec![answer(&["三条记录。"]), answer(&["完成。"])],
            "dev",
            cx,
            |address, config, env| {
                let mut models = agreed(address, config, env)?;
                let key = ai::Consent::target_key(config);
                models.instructions.insert(
                    InstructionScope::Database(key),
                    Instruction::new(Audience::Both, "Prefer the daily view".into())?,
                );
                models.instructions.insert(
                    InstructionScope::Personal,
                    Instruction::new(Audience::Agent, "Answer in Chinese".into())?,
                );
                Ok(models)
            },
        )?;
        app.ask_agent("查城市数目", cx)?;
        app.wait_for("三条记录。", cx)?;
        app.wait_for("个人指令和数据库指令", cx)?;
        let transcript = |phrase: &str| {
            journal::records()
                .into_iter()
                .filter_map(|r| Some(r.sent?.transcript()))
                .find(|text| text.contains(phrase))
                .context("missing guided request")
        };
        let first = transcript("查城市数目")?;
        assert_eq!(first.matches("Prefer the daily view").count(), 1);
        assert_eq!(first.matches("Answer in Chinese").count(), 1);
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                let mut models = s.settings_snapshot.ai.clone();
                models.instructions.clear();
                s.apply_ai_settings(&models, cx);
            });
        })?;
        app.go_on("复核城市数目", cx)?;
        app.wait_for("完成。", cx)?;
        let second = transcript("复核城市数目")?;
        assert!(second.contains("三条记录。"));
        assert!(!second.contains("Prefer the daily view") && !second.contains("Answer in Chinese"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_preview_only_local_diagnostics_without_quoting_the_buffer(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(vec![answer(&["补上表达式即可。"])], "dev", cx, agreed)?;
        app.write_query("SELECT 'private marker';\nSELECT id + FROM city", cx)?;
        app.wait("local diagnostics", cx, |w, _| {
            w.try_find("sql-problems").is_some()
        })?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("解释 @diagnostics", cx))?;
        app.wait_for("SQL 诊断", cx)?;
        app.keys(&["tab"], cx)?;
        app.click("ai-view-mention-1", cx)?;
        let quote = app.act(cx, |w, _| {
            w.find_by_label("将发送的内容")
                .value()
                .unwrap_or_default()
                .to_owned()
        })?;
        assert!(
            quote.contains("2:11") && quote.contains("运算符后缺少表达式"),
            "{quote}"
        );
        assert!(!quote.contains("private marker"));
        app.keys(&["escape", "enter"], cx)?;
        app.wait_for("即将发送以下内容", cx)?;
        let preview = app.act(cx, |w, _| {
            w.find_by_label("将发送的全文")
                .value()
                .unwrap_or_default()
                .to_owned()
        })?;
        assert!(preview.contains(&quote));
        assert!(!preview.contains("private marker"));
        app.click("agent-allow", cx)?;
        app.wait_for("补上表达式即可。", cx)?;
        let record = journal::records()
            .into_iter()
            .find(|record| {
                record
                    .sent
                    .as_ref()
                    .is_some_and(|outbound| outbound.transcript().contains(&quote))
            })
            .context("diagnostics missing from the actual request")?;
        assert!(record.contents.iter().any(|name| name == "SQL 诊断"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reject_the_last_error_if_the_source_query_has_changed(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        app.write("SELECT nmae FROM city", 0, cx)?;
        let editor = app
            .workspace
            .read_with(cx, |s, _| s.input.clone())
            .context("editor")?;
        app.keys(&["secondary-enter"], cx)?;
        app.wait("database error", cx, |w, _| {
            w.try_find("fix-with-ai").is_some()
        })?;
        app.keys(&["secondary-shift-a"], cx)?;
        app.act(cx, |w, cx| w.input("看看 @error", cx))?;
        app.wait_for("上次查询错误", cx)?;
        app.keys(&["tab"], cx)?;
        app.click("ai-view-mention-1", cx)?;
        app.wait_for("nmae", cx)?;
        app.keys(&["escape"], cx)?;
        app.click("ai-remove-mention-1", cx)?;
        app.keys(&["secondary-a", "backspace"], cx)?;
        app.act(cx, |w, cx| w.input("核对 @错误", cx))?;
        app.wait_for("上次查询错误", cx)?;
        app.act(cx, |w, cx| {
            editor.update(cx, |editor, cx| {
                editor.set_value("SELECT name FROM city", w, cx)
            });
        })?;
        app.keys(&["tab"], cx)?;
        app.wait_for("查询或诊断信息已更改", cx)?;
        assert_eq!(app.agent_input(cx)?, "核对 @错误");
        assert!(app.act(cx, |w, _| w.try_find("ai-view-mention-2").is_none())?);
        Ok(())
    })
    .await;
}

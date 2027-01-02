//! What the agent leaves to the user: drafts, questions, and a turn that was cut short.
use anyhow::Context as _;
use gpui_kit::{
    MouseButton, TestAppContext,
    test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _},
};
use serde_json::json;

use super::{agent::agreed, with_cities};
use crate::ai::testing::{Step, answer, call, finish, head, reply, text, thought};

const DRAFT: &str = "SELECT name\nFROM city\nORDER BY name;";

fn uses(name: &str, arguments: &serde_json::Value) -> Vec<Step> {
    let call = call(0, name, &arguments.to_string());
    vec![head("200 OK"), call, finish("tool_calls")]
}

fn draft() -> Vec<Step> {
    uses(
        "propose_sql",
        &json!({"sql": DRAFT, "summary": "按名称排序"}),
    )
}

#[gpui_kit::test]
async fn test_should_keep_a_draft_until_its_review_opens(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let scripts = vec![draft(), answer(&["请审阅。"])];
        app.agent_answers(scripts, "dev", cx, agreed)?;
        let sql = "SELECT name\nFROM city;";
        app.write(sql, 3, cx)?;
        app.ask_agent("按名称排序", cx)?;
        app.wait_for("请审阅。", cx)?;
        app.wait_for("1 份 SQL 草稿待审阅", cx)?;
        app.wait_for(DRAFT, cx)?;
        assert_eq!(app.sql(cx), sql);

        app.click("agent-review-draft", cx)?;
        app.wait("the review", cx, |w, _| {
            w.try_find("inline-accept").is_some()
        })?;
        app.wait("no more drafts", cx, |w, _| {
            w.try_find("agent-work").is_none()
        })?;
        assert_eq!(app.sql(cx), sql);
        app.click("inline-accept", cx)?;
        assert_eq!(app.sql(cx), DRAFT);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_list_drafts_and_dismiss_one(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let scripts = vec![draft(), draft(), answer(&["两份。"])];
        app.agent_answers(scripts, "dev", cx, agreed)?;
        app.ask_agent("写两份", cx)?;
        app.wait_for("2 份 SQL 草稿待审阅", cx)?;
        app.wait_for("两份。", cx)?;
        app.click("agent-work", cx)?;
        app.act(cx, |w, cx| w.click(("agent-draft-dismiss", 1_usize), cx))?;
        app.wait_for("1 份 SQL 草稿待审阅", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_answer_a_question_with_an_option_or_own_words(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let question = json!({"question": "按哪个字段？", "options": ["人口", "面积"]});
        let scripts = vec![
            uses("ask_user", &question),
            answer(&["按面积。"]),
            uses("ask_user", &question),
            answer(&["按密度。"]),
        ];
        app.agent_answers(scripts, "dev", cx, agreed)?;
        app.ask_agent("排序", cx)?;
        app.wait_for("按哪个字段？", cx)?;
        app.act(cx, |w, cx| w.click(("agent-option", 1_usize), cx))?;
        app.wait_for("用户的回答：面积", cx)?;
        app.wait_for("按面积。", cx)?;

        app.go_on("再排一次", cx)?;
        app.wait("the field of the question", cx, |w, _| {
            w.try_find_by_label("你的回答")
                .is_some_and(|field| field.focused() == Some(true))
        })?;
        app.act(cx, |w, cx| w.input("人口密度", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("用户的回答：人口密度", cx)?;
        app.wait_for("按密度。", cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_open_thoughts_and_keep_them_out_of_the_copy(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let script = vec![
            head("200 OK"),
            thought("先看表结构"),
            text("有三座城市。"),
            finish("stop"),
        ];
        app.agent_answers(vec![script], "dev", cx, agreed)?;
        app.ask_agent("多少城市", cx)?;
        app.wait_for("有三座城市。", cx)?;
        app.wait_for("思考过程", cx)?;
        app.act(cx, |w, _| {
            let shown = w.elements().iter().any(|e| e.label() == Some("先看表结构"));
            assert!(!shown, "thoughts are open");
        })?;
        app.act(cx, |w, cx| {
            let row = w.find_by_label("思考过程").bounds().center();
            w.pointer_down(row, MouseButton::Left, cx);
            w.pointer_up(row, MouseButton::Left, cx);
        })?;
        app.wait_for("先看表结构", cx)?;
        let copied = app.agent(cx)?.read_with(cx, |s, _| s.markdown());
        assert!(copied.contains("有三座城市。") && !copied.contains("先看表结构"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_go_on_after_a_reply_that_was_cut_short(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let cut = vec![head("200 OK"), text("前半段"), finish("length")];
        app.agent_answers(vec![cut, answer(&["后半段。"])], "dev", cx, agreed)?;
        app.ask_agent("介绍城市", cx)?;
        app.wait("the way to go on", cx, |w, _| {
            w.try_find("agent-resume").is_some()
        })?;
        app.act(cx, |w, cx| w.input("还没写完的草稿", cx))?;
        app.click("agent-resume", cx)?;
        app.wait_for("后半段。", cx)?;
        app.wait("no way to go on again", cx, |w, _| {
            w.try_find("agent-resume").is_none()
        })?;
        assert_eq!(app.agent_input(cx)?, "还没写完的草稿");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_paste_copied_editor_lines_as_a_reference(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.agent_answers(Vec::new(), "dev", cx, agreed)?;
        let sql = "SELECT name\nFROM city;";
        app.write(sql, 0, cx)?;
        app.keys(&["secondary-a", "secondary-c", "secondary-?"], cx)?;
        app.wait_for("Agent 问题", cx)?;
        app.keys(&["secondary-v"], cx)?;
        let agent = app.agent(cx)?;
        app.wait("the reference", cx, |_, cx| {
            agent.read(cx).marks(cx).len() == 1
        })?;
        assert!(!app.agent_input(cx)?.contains("SELECT"));
        app.keys(&["secondary-shift-v"], cx)?;
        assert!(app.agent_input(cx)?.contains(sql));
        assert_eq!(agent.read_with(cx, |s, cx| s.marks(cx)).len(), 1);

        // Text from elsewhere stays text, and so does one line.
        let editor = app.workspace.read_with(cx, |s, _| s.input.clone());
        let editor = editor.context("SQL editor")?;
        app.act(cx, |_, cx| {
            editor.update(cx, |editor, cx| editor.set_selected_range(0..6, cx));
        })?;
        app.keys(&["secondary-v"], cx)?;
        assert_eq!(agent.read_with(cx, |s, cx| s.marks(cx)).len(), 1);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_say_how_long_a_busy_service_takes(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let busy = reply("429 Too Many Requests\r\nRetry-After: 30", "busy");
        app.agent_answers(vec![busy], "dev", cx, agreed)?;
        app.ask_agent("多少城市", cx)?;
        app.wait_for("AI 服务繁忙，30 秒后重试（1/2）", cx)?;
        app.click("agent-stop", cx)?;
        app.wait("the end", cx, |w, _| w.try_find("agent-send").is_some())
    })
    .await;
}

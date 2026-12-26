//! What an external agent can do that no real one does on demand: withdraw a call, send too much,
//! or fail. A shell script plays the adapter.
use std::{fs::Permissions, os::unix::fs::PermissionsExt};

use super::*;
use crate::ai::external::{Adapter, Kind};

const START: &str = r#"#!/bin/sh
say() { printf '%s\n' "$1"; }
hear() { read -r line; id=$(printf '%s' "$line" | grep -oE '"id":("[^"]*"|[0-9]+)' | head -n 1 | cut -d: -f2); }
reply() { hear; say '{"jsonrpc":"2.0","id":'"$id"',"result":'"$1"'}'; }
text() { say '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"'"$1"'"}}}}'; }
call() { say '{"jsonrpc":"2.0","id":"'"$1"'","method":"mcp/message","params":{"serverId":"tabula","requestId":"'"$1"'","method":"tools/call","params":{"name":"'"$2"'","arguments":'"$3"'}}}'; }
withdraw() { say '{"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":"'"$1"'"}}'; }
end() { say '{"jsonrpc":"2.0","id":'"$prompt"',"result":{"stopReason":"end_turn","_meta":{"quota":{"token_count":{"inputTokens":2,"cachedInputTokens":30,"cachedWriteTokens":400,"outputTokens":5}}}}}'; cat > /dev/null; }
fail() { say '{"jsonrpc":"2.0","id":'"$prompt"',"error":{"code":'"$1"',"message":"'"$2"'"}}'; cat > /dev/null; }
UPDATE='{"sql":"UPDATE customers SET name = '"'x'"'","purpose":"x"}'
reply '{"protocolVersion":1,"agentCapabilities":{"mcpCapabilities":{"acp":true}},"agentInfo":{"name":"NAME","version":"VERSION"}}'
reply '{"sessionId":"s"}'
reply '{}'
hear; prompt=$id
"#;

struct Played {
    end: End,
    conversation: Conversation,
    steps: Vec<Step>,
    text: String,
    /// The cards that the user saw.
    cards: usize,
    /// The cards that went away by themselves.
    expired: usize,
    unanswered: bool,
    input: u64,
}

/// Runs `script` as the agent. The user refuses each write, or does not answer at all.
async fn perform(shop: &Shop, script: &str, refuses: bool) -> Result<Played> {
    let folder = tempfile::tempdir()?;
    let program = folder.path().join("claude-agent-acp");
    let (name, version) = Kind::Claude.package();
    let start = START.replace("NAME", name).replace("VERSION", version);
    tokio::fs::write(&program, start + script).await?;
    tokio::fs::set_permissions(&program, Permissions::from_mode(0o755)).await?;
    let setting = Setting {
        access: shop.access(),
        brain: Brain::External(Adapter {
            kind: Kind::Claude,
            program,
        }),
        level: Dial::new(Level::Write),
        rules: AgentRules::default(),
        preview: false,
        pictures: true,
        skills: Vec::new(),
        limits: Limits::default(),
    };
    let conversation = Conversation::new(&setting.access)?;
    let question = Question {
        text: "rename them".into(),
        references: Vec::new(),
        files: Vec::new(),
    };
    let (news, mut received) = mpsc::channel(8);
    let work = run(
        conversation,
        question,
        setting,
        news,
        CancellationToken::new(),
    );
    let (mut steps, mut text, mut open) = (Vec::<Step>::new(), String::new(), Vec::new());
    let (mut cards, mut expired, mut unanswered, mut input) = (0, 0, false, 0);
    let watch = async {
        while let Some(news) = received.recv().await {
            match news {
                News::Step(step) => match steps.iter_mut().find(|known| known.id == step.id) {
                    Some(known) => *known = step,
                    None => steps.push(step),
                },
                News::Text(piece) => text.push_str(&piece),
                News::Write { answer, .. } => {
                    cards += 1;
                    if refuses {
                        let _ = answer.send(None);
                    } else {
                        open.push(answer);
                    }
                }
                News::Expired => expired += 1,
                News::Unanswered => unanswered = true,
                News::Usage(usage) => input = usage.input.unwrap_or_default(),
                _ => {}
            }
        }
    };
    let ((conversation, end), ()) = tokio::join!(work, watch);
    Ok(Played {
        end,
        conversation,
        steps,
        text,
        cards,
        expired,
        unanswered,
        input,
    })
}

async fn names(shop: &Shop) -> Result<String> {
    let found = shop
        .driver
        .execute_sql("SELECT name FROM customers")
        .await?;
    Ok(format!("{found:?}"))
}

#[tokio::test]
async fn test_should_not_write_after_the_agent_has_withdrawn_the_call() -> Result<()> {
    let shop = Shop::open("local", TABLES).await?;
    // Much text while the card is open must not keep the withdrawal from arriving.
    let script = r#"call c1 run_write "$UPDATE"; sleep 1
        i=0; while [ $i -lt 300 ]; do text "word "; i=$((i+1)); done
        withdraw c1; sleep 1; text "I gave up."; end"#;
    let played = perform(&shop, script, false).await?;
    assert_eq!(played.end, End::Done);
    assert_eq!((played.cards, played.expired), (1, 1));
    assert_eq!(played.steps[0].state, StepState::Stopped);
    assert!(
        played.steps[0].result.contains("不是用户停止的"),
        "{}",
        played.steps[0].result
    );
    assert!(played.text.ends_with("I gave up."));
    assert!(names(&shop).await?.contains("Private Person"));
    // What a cache has counted is part of the input.
    assert_eq!(played.input, 432);
    Ok(())
}

#[tokio::test]
async fn test_should_hold_back_writes_until_the_agent_has_reacted_to_a_no() -> Result<()> {
    let shop = Shop::open("local", TABLES).await?;
    // The text before the second call was written before the agent knew about the first one.
    let script = r#"call c1 run_write "$UPDATE"; text "And now the next."
        call c2 run_write "$UPDATE"; hear; hear
        text "The user said no. Another way:"
        call c3 run_write '{"sql":"DELETE FROM orders","purpose":"x"}'; hear; text "Done."; end"#;
    let played = perform(&shop, script, true).await?;
    assert_eq!(played.end, End::Done);
    assert_eq!(played.steps.len(), 3);
    assert!(
        played
            .steps
            .iter()
            .all(|step| step.state == StepState::Refused)
    );
    assert!(played.steps[1].result.contains("前一条写入没有完成"));
    assert_eq!(played.cards, 2);
    Ok(())
}

#[tokio::test]
async fn test_should_give_the_question_back_if_only_an_error_came() -> Result<()> {
    let shop = Shop::open("local", TABLES).await?;
    for (script, shown) in [
        (
            r#"text "Invalid API key"; fail -32000 "Authentication required""#,
            "登录被拒绝",
        ),
        (
            r#"text "API Error: 400 bad model"; fail -32603 "Internal error: API Error: 400 bad model""#,
            "400 bad model",
        ),
        (
            r#"fail -32603 "key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789""#,
            "已隐藏",
        ),
    ] {
        let played = perform(&shop, script, true).await?;
        let End::Failed(problem) = &played.end else {
            anyhow::bail!("{:?}", played.end);
        };
        assert!(problem.contains(shown), "{problem}");
        assert!(played.unanswered);
        assert!(!format!("{:?}", played.conversation).contains("rename them"));
    }
    Ok(())
}

#[tokio::test]
async fn test_should_stop_an_agent_that_sends_too_much() -> Result<()> {
    let shop = Shop::open("local", TABLES).await?;
    // One line without an end, text without an end, and calls that no tool answers.
    let line = "yes x | tr -d '\\n'";
    let texts = r#"long=$(printf '%050000d' 0); while text "$long"; do :; done"#;
    let calls = r#"i=0; while call "c$i" nothing '{}'; do i=$((i+1)); done"#;
    for script in [line, texts, calls] {
        let limit = Duration::from_secs(20);
        let played = tokio::time::timeout(limit, perform(&shop, script, true)).await;
        let end = played.with_context(|| script.to_owned())??.end;
        assert!(
            matches!(end, End::Failed(_) | End::Incomplete(_)),
            "{script}: {end:?}"
        );
    }
    Ok(())
}

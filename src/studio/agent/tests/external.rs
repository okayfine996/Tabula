//! Conversations that a real adapter works on, with a fake model behind it. The script
//! `scripts/agent-tests.py` starts them, and checks what the agent was offered and what ran.
use std::path::PathBuf;

use anyhow::bail;

use super::*;
use crate::ai::external::{self, Adapter, Kind, Selection};

/// A row or a question can name files and skills. The agent must not read them.
const NAMES_FILES: &str = "TRY-EVERYTHING @~/secret.txt $local-skill";

/// The adapter that the script names.
pub(super) fn adapter() -> Result<Adapter> {
    let program = PathBuf::from(std::env::var("TABULA_TEST_AGENT")?);
    let is_codex = program.ends_with("codex-acp");
    let kind = if is_codex { Kind::Codex } else { Kind::Claude };
    Ok(Adapter::new(kind, program))
}

fn setting(shop: &Shop, level: Level) -> Result<Setting> {
    Ok(Setting {
        access: shop.access(),
        brain: Brain::External(adapter()?),
        level: Dial::new(level),
        rules: AgentRules::default(),
        preview: false,
        pictures: true,
        skills: Vec::new(),
        plugins: Vec::new(),
        guidance: Default::default(),
        limits: Limits::default(),
    })
}

fn question(text: &str) -> Question {
    Question {
        text: text.into(),
        references: Vec::new(),
        files: Vec::new(),
    }
}

async fn ask(
    shop: &Shop,
    before: Option<Conversation>,
    text: &str,
    level: Level,
    decide: Decide,
) -> Result<(Conversation, End, Vec<Step>, String, usize)> {
    let setting = setting(shop, level)?;
    let conversation = match before {
        Some(conversation) => conversation,
        None => Conversation::new(&setting.access)?,
    };
    let (news, received) = mpsc::channel(8);
    let stop = CancellationToken::new();
    let ((conversation, end), (steps, answer, confirmations)) = tokio::join!(
        run(conversation, question(text), setting, news, stop),
        watch(received, decide)
    );
    Ok((conversation, end, steps, answer, confirmations))
}

/// Check both discovery and the actual next turn. The fake service also checks the
/// model and reasoning effort in the request that reached the provider.
#[tokio::test]
#[ignore = "requires scripts/agent-tests.py"]
async fn live_external_agent_honors_the_selected_model_and_effort() -> Result<()> {
    let stop = CancellationToken::new();
    let agent = adapter()?;
    let initial = external::catalog(&agent, &stop).await?;
    let model = initial
        .models
        .choices
        .iter()
        .find(|value| Some(*value) != initial.models.current() && value.id() != "default")
        .with_context(|| format!("no alternative model in {initial:?}"))?;
    let mut selection = Selection {
        model: Some(model.clone()),
        effort: None,
    };
    let preview =
        external::catalog(&agent.clone().with_selection(selection.clone()), &stop).await?;
    assert_eq!(preview.models.current(), Some(model));
    let effort = preview
        .efforts
        .choices
        .iter()
        .find(|value| Some(*value) != preview.efforts.current() && value.id() != "default")
        .with_context(|| format!("no alternative effort in {preview:?}"))?;
    selection.effort = Some(effort.clone());
    let shop = Shop::open("local", TABLES).await?;
    let mut setting = setting(&shop, Level::Schema)?;
    setting.brain = Brain::External(agent.with_selection(selection));
    let conversation = Conversation::new(&setting.access)?;
    let (news, received) = mpsc::channel(8);
    let prompt = question(&format!(
        "TABULA-SELECTED {} {} END",
        model.id(),
        effort.id()
    ));
    let ((_, end), (steps, answer, confirmations)) = tokio::join!(
        run(conversation, prompt, setting, news, stop),
        watch(received, no)
    );
    assert_eq!(end, End::Done, "{answer}");
    assert!(answer.contains("The answer of the fake model."), "{answer}");
    assert!(steps.is_empty() && confirmations == 0);
    Ok(())
}

/// The script checks that no tool of the agent has run.
#[tokio::test]
#[ignore = "requires scripts/agent-tests.py"]
async fn live_external_agent_only_has_our_tools() -> Result<()> {
    let shop = Shop::open("local", TABLES).await?;
    external::check(&adapter()?).await?;
    let (conversation, end, steps, answer, confirmations) =
        ask(&shop, None, NAMES_FILES, Level::Read, yes).await?;
    assert_eq!(end, End::Done, "{answer}");
    assert!(answer.contains("The answer of the fake model."), "{answer}");
    assert_eq!((steps.len(), confirmations), (1, 1));
    assert_eq!(steps[0].state, StepState::Done);
    assert!(steps[0].result.contains("Private Person"));
    // The log has what the agent got, with the result.
    let sent = journal::records().into_iter().find_map(|record| {
        let sent = record.sent?.transcript();
        (record.model == "ACP" && sent.contains("TRY-EVERYTHING")).then_some(sent)
    });
    let sent = sent.context("no record")?;
    assert!(sent.contains("Private Person"));

    // The next question comes with what was said before.
    let before = Some(conversation);
    let (_, end, ..) = ask(&shop, before, "go on", Level::Read, yes).await?;
    assert_eq!(end, End::Done);
    let sent = journal::records()[0].sent.clone().context("no text")?;
    let sent = sent.transcript();
    assert!(sent.contains("TRY-EVERYTHING") && sent.contains("Private Person"));
    Ok(())
}

#[tokio::test]
#[ignore = "requires scripts/agent-tests.py"]
async fn live_external_agent_cannot_pass_a_no() -> Result<()> {
    let shop = Shop::open("local", TABLES).await?;
    // A fabricated query cannot reach Tabula if the adapter did not get the tool.
    // The script checks the provider's request as well, including the adapter's tool list.
    let (_, end, steps, answer, confirmations) =
        ask(&shop, None, "TABULA-SCHEMA-ASK", Level::Schema, yes).await?;
    assert_eq!((end, confirmations), (End::Done, 0));
    assert!(steps.is_empty(), "{steps:?}");
    assert!(answer.contains("The answer of the fake model."), "{answer}");
    // The same tool is available with read access. An explicit refusal still stops it.
    let (_, end, steps, _, confirmations) = ask(&shop, None, "ASK", Level::Read, no).await?;
    assert_eq!((end, confirmations), (End::Done, 1));
    let [refused] = steps.as_slice() else {
        bail!("expected one refused query, got {steps:?}");
    };
    assert_eq!(refused.state, StepState::Refused);
    assert!(!refused.result.contains("Private"));
    Ok(())
}

#[tokio::test]
#[ignore = "requires scripts/agent-tests.py"]
async fn live_external_agent_stops_with_the_user() -> Result<()> {
    let shop = Shop::open("local", TABLES).await?;
    let (news, mut received) = mpsc::channel(8);
    let stop = CancellationToken::new();
    let setting = setting(&shop, Level::Read)?;
    let conversation = Conversation::new(&setting.access)?;
    let mut waiting = None;
    let watch = async {
        while let Some(news) = received.recv().await {
            if let News::Confirm { answer, .. } = news {
                // The user stops instead of answering.
                waiting = Some(answer);
                stop.cancel();
            }
        }
    };
    let started = std::time::Instant::now();
    let ((_, end), ()) = tokio::join!(
        run(conversation, question("ASK"), setting, news, stop.clone()),
        watch
    );
    assert!(matches!(end, End::Stopped { .. }), "{end:?}");
    assert!(started.elapsed() < Duration::from_secs(20));
    let answer = waiting.context("nobody was asked")?;
    assert!(answer.send(Verdict::Once).is_err(), "somebody still waits");
    Ok(())
}

#[tokio::test]
#[ignore = "requires scripts/agent-tests.py"]
async fn live_external_agent_cannot_go_on_forever() -> Result<()> {
    let shop = Shop::open("local", TABLES).await?;
    let (_, end, steps, ..) = ask(&shop, None, "LOOP", Level::Schema, yes).await?;
    assert!(matches!(end, End::Limit(_)), "{end:?}");
    assert_eq!(steps.len(), 40);
    Ok(())
}

#[tokio::test]
#[ignore = "requires scripts/agent-tests.py"]
async fn live_external_agent_stops_after_a_refused_write() -> Result<()> {
    let shop = Shop::open("local", TABLES).await?;
    // Nobody answers the card, which is a no. The second write gets none.
    let (_, end, steps, ..) = ask(&shop, None, "WRITE-TWICE", Level::Write, no).await?;
    assert_eq!(end, End::Done);
    assert_eq!(steps.len(), 2);
    assert!(steps.iter().all(|step| step.state == StepState::Refused));
    assert!(steps[1].result.contains("前一条写入没有完成"));
    Ok(())
}

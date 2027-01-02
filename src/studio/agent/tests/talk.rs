//! Drafts, questions to the user, and waiting for a busy service.
use super::*;

/// A refusal that the service takes back at once.
fn busy() -> Vec<Play> {
    reply("503 Service Unavailable\r\nRetry-After: 0", "busy")
}

#[tokio::test]
async fn test_should_hand_over_a_draft_without_running_it() -> Result<()> {
    let shop = Shop::open("production", TABLES).await?;
    let sql = "DELETE FROM customers;";
    let draft = json!({"sql": sql, "summary": "删除所有客户"});
    let scripts = vec![calls(&[("propose_sql", draft)]), answer(&["请审阅。"])];
    let outcome = play(&shop, None, scripts, no, same).await?;
    assert_eq!((outcome.end, outcome.confirmations), (End::Done, 0));
    let step = outcome.steps.first().context("no step")?;
    assert_eq!(
        (step.kind, &step.state),
        (StepKind::Draft, &StepState::Done)
    );
    assert_eq!(step.sql.as_deref(), Some(sql));
    assert!(step.title.contains("删除所有客户"));
    assert!(last(&outcome.sent[1]).contains("没有执行"));
    let rows = shop
        .driver
        .execute_sql("SELECT name FROM customers")
        .await?;
    assert!(format!("{rows:?}").contains("Private Person"));
    Ok(())
}

#[tokio::test]
async fn test_should_send_the_answer_of_the_user() -> Result<()> {
    let shop = Shop::open("dev", TABLES).await?;
    let question = json!({"question": "口径是什么？", "options": ["a", "b"]});
    let scripts = || {
        vec![
            calls(&[("ask_user", question.clone())]),
            answer(&["好的。"]),
        ]
    };
    let outcome = play(&shop, None, scripts(), yes, same).await?;
    assert_eq!(outcome.end, End::Done);
    assert_eq!(outcome.steps[0].state, StepState::Done);
    assert!(last(&outcome.sent[1]).ends_with("paid orders"));

    let outcome = play(&shop, None, scripts(), no, same).await?;
    assert_eq!(outcome.end, End::Done);
    assert_eq!(outcome.steps[0].state, StepState::Refused);
    assert!(last(&outcome.sent[1]).contains("没有回答"));
    Ok(())
}

#[tokio::test]
async fn test_should_wait_for_a_busy_service_but_not_forever() -> Result<()> {
    let shop = Shop::open("dev", TABLES).await?;
    let scripts = vec![busy(), busy(), answer(&["ok"])];
    let outcome = play(&shop, None, scripts, no, same).await?;
    assert_eq!((outcome.end, outcome.text.as_str()), (End::Done, "ok"));
    assert_eq!(outcome.sent.len(), 3);

    let scripts = vec![busy(), busy(), busy()];
    let outcome = play(&shop, None, scripts, no, same).await?;
    assert!(matches!(outcome.end, End::Failed(_)), "{:?}", outcome.end);
    assert_eq!(outcome.sent.len(), 3);
    Ok(())
}

#[tokio::test]
async fn test_should_not_repeat_a_request_that_the_user_has_looked_at() -> Result<()> {
    let shop = Shop::open("dev", TABLES).await?;
    let preview = |setting: &mut Setting| setting.preview = true;
    let outcome = play(&shop, None, vec![busy()], yes, preview).await?;
    assert!(matches!(outcome.end, End::Failed(_)), "{:?}", outcome.end);
    assert_eq!(outcome.sent.len(), 1);
    Ok(())
}

use std::time::Duration;

use tokio::time::timeout;

use super::*;
use crate::studio::checks::scratch;

async fn next(rx: &async_channel::Receiver<Event>) -> Result<Event> {
    Ok(timeout(Duration::from_secs(15), rx.recv()).await??)
}

async fn paused(rx: &async_channel::Receiver<Event>) -> Result<Stop> {
    match next(rx).await? {
        Event::Paused(p) => Ok(p),
        other => anyhow::bail!("expected pause, got {other:?}"),
    }
}

fn request(plan: Plan) -> Invocation {
    Invocation {
        plan,
        values: vec![Some("9".into())],
        allow_changes: false,
        breakpoints: vec![],
    }
}

#[tokio::test]
#[ignore = "isolated PostgreSQL with pldbgapi 1.2 or later"]
async fn live_pg_debugger_breakpoint_and_stack() -> Result<()> {
    let db = scratch("TABULA_TEST_DEBUGGER_URI").await?;
    db.driver
        .execute_sql(
            r#"
        CREATE OR REPLACE FUNCTION "inner "" step"(x integer) RETURNS integer AS $body$
DECLARE y integer;
BEGIN
    y := x * 3;
    RETURN y;
END
$body$ LANGUAGE plpgsql;
        CREATE OR REPLACE FUNCTION calc(x integer) RETURNS integer AS $body$
DECLARE total integer;
BEGIN
    total := x + 2;
    total := "inner "" step"(total);
    total := total - 1;
    RETURN total;
END
$body$ LANGUAGE plpgsql;
        CREATE OR REPLACE FUNCTION calc(x text) RETURNS text AS $body$
BEGIN
    RETURN x;
END
$body$ LANGUAGE plpgsql;
"#,
        )
        .await?;
    let list = catalog(&db).await?;
    ensure!(list.available, "{}", list.status);
    let routine = list
        .routines
        .iter()
        .find(|r| r.signature == "calc(x integer)")
        .context("overloaded function missing")?;
    let call = plan(&db, routine.id).await?;
    assert_eq!(call.inputs().next().unwrap().name, "x");
    let mut req = request(call);
    req.breakpoints.push(7);
    let (session, receiver, task) = launch(db.clone(), req);
    let job = tokio::spawn(task);
    let first = paused(&receiver).await?;
    assert_eq!(first.line, 4, "{first:?}");
    assert_eq!(first.breakpoints, [7]);
    assert!(
        first
            .variables
            .iter()
            .any(|v| v.name == "x" && v.value.as_deref() == Some("9"))
    );
    assert!(session.send(Command::StepOver));
    let step = paused(&receiver).await?;
    assert_eq!(step.line, 5);
    assert!(
        step.variables
            .iter()
            .any(|v| v.name == "total" && v.value.as_deref() == Some("11"))
    );
    assert!(session.send(Command::StepInto));
    let nested = paused(&receiver).await?;
    assert_eq!(nested.stack.len(), 2, "{nested:?}");
    assert!(nested.source.contains("x * 3"));
    assert!(session.send(Command::Frame(1)));
    let caller = paused(&receiver).await?;
    assert_eq!(
        (caller.selected, caller.line, caller.function),
        (1, 5, routine.id),
        "{caller:?}"
    );
    assert!(session.send(Command::Continue));
    let mut final_stop = paused(&receiver).await?;
    // The plugin may first stop when returning from a stepped-into frame.
    if final_stop.line == 6 {
        assert_eq!(
            final_stop
                .variables
                .iter()
                .find(|v| v.name == "total")
                .unwrap()
                .value
                .as_deref(),
            Some("33")
        );
        assert!(session.send(Command::Continue));
        final_stop = paused(&receiver).await?;
    }
    assert_eq!(final_stop.line, 7, "{final_stop:?}");
    assert!(session.send(Command::Breakpoint {
        line: 7,
        enabled: false
    }));
    assert!(paused(&receiver).await?.breakpoints.is_empty());
    assert!(session.send(Command::Continue));
    match next(&receiver).await? {
        Event::Finished(text) => assert_eq!(text, "32"),
        unexpected => anyhow::bail!("expected result, got {unexpected:?}"),
    }
    job.await?;
    db.driver.execute_sql(r#"DROP FUNCTION calc(integer); DROP FUNCTION calc(text); DROP FUNCTION "inner "" step"(integer)"#).await?;
    Ok(())
}

async fn assert_disconnected(db: &Source) -> Result<()> {
    for _ in 0..50 {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE datname=current_database() \
             AND application_name IN ('Tabula debugger','Tabula debug target')",
        )
        .fetch_one(catalog::pool(db)?)
        .await?;
        if count == 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    anyhow::bail!("debug connections were left active")
}

#[tokio::test]
#[ignore = "isolated PostgreSQL with pldbgapi 1.2 or later"]
async fn live_pg_debugger_rollback_and_cancel() -> Result<()> {
    let db = scratch("TABULA_TEST_DEBUGGER_URI").await?;
    db.driver
        .execute_sql(
            r#"
        CREATE TABLE tabula_debug_log(value text);
        CREATE PROCEDURE log_event(INOUT value text, IN delay integer, OUT amount integer)
        LANGUAGE plpgsql AS $body$
BEGIN
    INSERT INTO tabula_debug_log VALUES(value);
    amount:=42;
    PERFORM pg_sleep(delay);
    value:=value || '!';
END
$body$;
"#,
        )
        .await?;
    let list = catalog(&db).await?;
    let routine = list
        .routines
        .iter()
        .find(|r| r.name == "log_event")
        .context("procedure missing")?;
    let call = plan(&db, routine.id).await?;
    let payload = "💾'); COMMIT; --";
    assert_eq!(call.inputs().count(), 2);
    assert!(!call.statement().contains(payload));
    for mode in ["readonly", "return", "abort", "drop", "running"] {
        let req = Invocation {
            plan: call.clone(),
            values: vec![
                Some(payload.to_string()),
                Some(if mode == "running" { "30" } else { "0" }.into()),
            ],
            allow_changes: mode != "readonly",
            breakpoints: vec![],
        };
        let (session, receiver, task) = launch(db.clone(), req);
        let job = tokio::spawn(task);
        let finished = session.finished();
        let first = paused(&receiver).await?;
        assert_eq!(first.line, 3);
        if matches!(mode, "abort" | "drop") {
            assert!(session.send(Command::Breakpoint {
                line: 4,
                enabled: true
            }));
            assert_eq!(paused(&receiver).await?.breakpoints, [4]);
            assert!(session.send(Command::Continue));
            assert_eq!(paused(&receiver).await?.line, 4);
            if mode == "abort" {
                session.stop();
            } else {
                drop(session);
            }
        } else {
            assert!(session.send(Command::Continue));
            if mode == "running" {
                tokio::time::sleep(Duration::from_millis(180)).await;
                session.stop();
            }
        }
        match next(&receiver).await? {
            Event::Finished(text) if mode == "return" => {
                assert!(
                    text.contains(&format!("{payload}!")) && text.contains("42"),
                    "{text}"
                );
            }
            Event::Stopped if matches!(mode, "abort" | "drop" | "running") => {}
            Event::Failed(text) if mode == "readonly" => {
                assert!(text.contains("read-only"), "{text}")
            }
            unexpected => anyhow::bail!("{mode}: unexpected {unexpected:?}"),
        }
        job.await?;
        assert!(finished.is_cancelled());
        assert_disconnected(&db)
            .await
            .with_context(|| format!("case {mode}"))?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tabula_debug_log")
            .fetch_one(catalog::pool(&db)?)
            .await?;
        assert_eq!(count, 0);
    }
    db.driver
        .execute_sql("DROP PROCEDURE log_event(text,int); DROP TABLE tabula_debug_log")
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "isolated PostgreSQL with pldbgapi 1.2 or later"]
async fn live_pg_debugger_rechecks_source_and_validates_arguments() -> Result<()> {
    let db = scratch("TABULA_TEST_DEBUGGER_URI").await?;
    db.driver
        .execute_sql(
            r#"
        CREATE OR REPLACE FUNCTION strict_echo(integer) RETURNS text STRICT LANGUAGE plpgsql AS $$
BEGIN
    RETURN $1::text;
END
$$;
"#,
        )
        .await?;
    let list = catalog(&db).await?;
    let fn_id = list
        .routines
        .iter()
        .find(|r| r.name == "strict_echo")
        .unwrap()
        .id;
    let selected = plan(&db, fn_id).await?;
    assert!(selected.check(&[None]).is_err());
    assert!(selected.check(&[]).is_err());
    assert!(selected.check(&[Some("\0".into())]).is_err());
    let mut call = request(selected.clone());
    call.values[0] = Some("not an integer".into());
    let (_session, receiver, task) = launch(db.clone(), call);
    let job = tokio::spawn(task);
    assert!(matches!(next(&receiver).await?,Event::Failed(msg) if msg.contains("integer")));
    job.await?;
    db.driver
        .execute_sql(
            r#"
        CREATE OR REPLACE FUNCTION strict_echo(integer) RETURNS text STRICT LANGUAGE plpgsql AS $$
BEGIN
    RETURN 'replaced';
END
$$;
"#,
        )
        .await?;
    let (_session, receiver, task) = launch(db.clone(), request(selected));
    let job = tokio::spawn(task);
    assert!(matches!(next(&receiver).await?,Event::Failed(msg) if msg.contains("变化")));
    job.await?;
    assert_disconnected(&db).await?;
    db.driver
        .execute_sql("DROP FUNCTION strict_echo(integer)")
        .await?;
    Ok(())
}

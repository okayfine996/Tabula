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
        conditions: BTreeMap::new(),
        watches: vec![],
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
            conditions: BTreeMap::new(),
            watches: vec![],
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

#[tokio::test]
#[ignore = "isolated PostgreSQL with pldbgapi 1.2 or later"]
async fn live_pg_debugger_watches_conditions_and_assignments() -> Result<()> {
    let db = scratch("TABULA_TEST_DEBUGGER_URI").await?;
    db.driver
        .execute_sql(
            r#"
        CREATE FUNCTION doubled(n integer) RETURNS integer LANGUAGE sql AS 'SELECT n * 2';
        CREATE FUNCTION sum_to(n integer) RETURNS text AS $body$
DECLARE
    total integer := 0;
    label text;
    fixed CONSTANT integer := 7;
BEGIN
    FOR i IN 1..n LOOP
        total := total + i;
    END LOOP;
    RETURN total || coalesce(label, '-');
END
$body$ LANGUAGE plpgsql;
"#,
        )
        .await?;
    let list = catalog(&db).await?;
    let routine = list
        .routines
        .iter()
        .find(|r| r.name == "sum_to")
        .context("function missing")?;
    let mut call = request(plan(&db, routine.id).await?);
    call.breakpoints = vec![8];
    call.conditions = BTreeMap::from([(8, "i = 5 AND doubled(total) = 20".to_owned())]);
    call.watches = vec!["total + 1".into(), "missing_name".into()];
    let (session, receiver, task) = launch(db.clone(), call);
    let job = tokio::spawn(task);
    let send = |command| assert!(session.send(command));
    let watch = |stop: &Stop, name: &str| {
        let found = stop.watches.iter().find(|w| w.expression == name);
        found.map(|w| w.value.clone())
    };
    paused(&receiver).await?;
    send(Command::Continue);
    let stop = paused(&receiver).await?;
    assert_eq!((stop.line, stop.note.as_deref()), (8, None));
    assert_eq!(watch(&stop, "total + 1"), Some(Ok(Some("11".into()))));
    assert!(watch(&stop, "missing_name").is_some_and(|v| v.is_err()));
    let line = |stop: &Stop, name: &str| {
        let found = stop.variables.iter().find(|v| v.name == name);
        found.map(|v| v.line).unwrap_or_default()
    };
    send(Command::Assign {
        name: "total".into(),
        line: line(&stop, "total"),
        value: "100".into(),
    });
    let changed = paused(&receiver).await?;
    assert_eq!(changed.note, None);
    assert_eq!(watch(&changed, "total + 1"), Some(Ok(Some("101".into()))));
    send(Command::Assign {
        name: "label".into(),
        line: line(&stop, "label"),
        value: "' it''s'".into(),
    });
    assert_eq!(paused(&receiver).await?.note, None);
    send(Command::Assign {
        name: "fixed".into(),
        line: line(&stop, "fixed"),
        value: "8".into(),
    });
    assert!(paused(&receiver).await?.note.is_some());
    send(Command::Watch("missing_name".into()));
    assert_eq!(paused(&receiver).await?.watches.len(), 1);
    // A write in an expression is refused and leaves the session usable.
    send(Command::Watch("nextval('no_such_sequence')".into()));
    assert!(paused(&receiver).await?.watches[1].value.is_err());
    send(Command::Condition {
        line: 8,
        expression: Some("no_such_variable".into()),
    });
    assert!(paused(&receiver).await?.conditions.contains_key(&8));
    send(Command::Continue);
    let broken = paused(&receiver).await?;
    assert!(broken.note.is_some_and(|n| n.contains("no_such_variable")));
    send(Command::Condition {
        line: 8,
        expression: Some("false".into()),
    });
    paused(&receiver).await?;
    send(Command::Continue);
    match next(&receiver).await? {
        // 100 + 5 + 6 + 7 + 8 + 9
        Event::Finished(text) => assert_eq!(text, "135 it's"),
        unexpected => anyhow::bail!("expected result, got {unexpected:?}"),
    }
    job.await?;
    db.driver
        .execute_sql("DROP FUNCTION sum_to(integer); DROP FUNCTION doubled(integer)")
        .await?;
    Ok(())
}

const PACKAGE: &str = r#"CREATE TABLE debug_log (n NUMBER);
CREATE OR REPLACE PACKAGE debug_kit IS
  FUNCTION triple(x NUMBER) RETURN NUMBER;
  FUNCTION triple(x VARCHAR2) RETURN VARCHAR2;
END;
/
CREATE OR REPLACE PACKAGE BODY debug_kit IS
  base NUMBER := 3;
  FUNCTION triple(x NUMBER) RETURN NUMBER IS
    y NUMBER;
  BEGIN
    y := x * base;
    RETURN y;
  END;
  FUNCTION triple(x VARCHAR2) RETURN VARCHAR2 IS
  BEGIN
    RETURN x || x || x;
  END;
END;
/
CREATE OR REPLACE PROCEDURE debug_main(p IN NUMBER, q OUT VARCHAR2) IS
  total NUMBER;
  flag BOOLEAN := TRUE;
  label VARCHAR2(20);
  born DATE := DATE '2026-01-02';
BEGIN
  total := debug_kit.triple(p);
  FOR i IN 1..5 LOOP
    total := total + i;
  END LOOP;
  INSERT INTO debug_log VALUES (total);
  label := 'x' || total;
  q := label;
END;
/
CREATE OR REPLACE PROCEDURE debug_spin IS
  n NUMBER := 0;
BEGIN
  LOOP
    n := n + 1;
  END LOOP;
END;
/
"#;

/// Compiles the routine as the page suggests and returns its plan.
async fn prepared(db: &Source, signature: &str) -> Result<Plan> {
    let list = catalog(db).await?;
    ensure!(list.available, "{}", list.status);
    let found = list.routines.iter().find(|r| r.signature == signature);
    let id = found.context("routine missing")?.id;
    let first = plan(db, id).await?;
    if let Some(sql) = &first.compile {
        ensure!(first.issue.is_some() && first.check(&[]).is_err());
        db.driver.execute_sql(sql).await?;
    }
    let ready = plan(db, id).await?;
    ensure!(ready.issue.is_none(), "{:?}", ready.issue);
    Ok(ready)
}

fn value<'a>(stop: &'a Stop, name: &str) -> Option<&'a str> {
    let found = stop.variables.iter().find(|v| v.name == name)?;
    found.value.as_deref()
}

#[tokio::test]
#[ignore = "requires a disposable Oracle container started by scripts/docker-tests.py"]
async fn live_oracle_debugger_steps_through_packages() -> Result<()> {
    let db = scratch("TABULA_TEST_STUDIO_URI").await?;
    db.driver.execute_sql(PACKAGE).await?;
    let overload = prepared(&db, "DEBUG_KIT.TRIPLE #2").await?;
    let mut call = request(overload);
    call.values = vec![Some("a'b".into())];
    let (session, events, task) = launch(db.clone(), call);
    tokio::spawn(task);
    let entry = paused(&events).await?;
    assert_eq!(value(&entry, "X"), Some("a'b"), "{entry:?}");
    assert!(entry.source.contains("RETURN x || x || x"));
    assert!(session.send(Command::Continue));
    let Event::Finished(text) = next(&events).await? else {
        anyhow::bail!("the overload did not finish")
    };
    assert_eq!(text, "a'ba'ba'b");

    let main = prepared(&db, "DEBUG_MAIN").await?;
    let id = main.routine.id;
    let mut call = request(main);
    call.values = vec![Some("7".into())];
    call.allow_changes = true;
    call.breakpoints = vec![7, 9];
    call.conditions = BTreeMap::from([(9, "i = 4 AND flag".into())]);
    call.watches = vec!["total * 2".into(), "born + 1".into(), "nope".into()];
    let (session, events, task) = launch(db.clone(), call);
    tokio::spawn(task);
    let entry = paused(&events).await?;
    assert_eq!(
        (entry.function, value(&entry, "P")),
        (id, Some("7")),
        "{entry:?}"
    );
    assert_eq!(entry.breakpoints, [7, 9]);
    assert!(session.send(Command::Continue));
    let before = paused(&events).await?;
    assert_eq!(before.line, 7, "{before:?}");
    assert_eq!(value(&before, "FLAG"), Some("TRUE"));
    assert_eq!(value(&before, "BORN"), Some("2026-01-02 00:00:00"));
    assert_eq!(
        before.watches.first().map(|w| w.value.clone()),
        Some(Ok(None))
    );
    assert_eq!(
        before.watches.get(1).map(|w| w.value.clone()),
        Some(Ok(Some("2026-01-03 00:00:00".into())))
    );
    assert!(before.watches.get(2).is_some_and(|w| w.value.is_err()));

    // The first call into a package initializes it.
    assert!(session.send(Command::StepInto));
    let mut nested = paused(&events).await?;
    for _ in 0..6 {
        if value(&nested, "X").is_some() {
            break;
        }
        assert!(session.send(Command::StepInto));
        nested = paused(&events).await?;
    }
    assert_eq!(nested.stack.len(), 2, "{nested:?}");
    assert_eq!(value(&nested, "X"), Some("7"));
    assert_eq!(value(&nested, "BASE"), Some("3"), "{nested:?}");
    assert!(session.send(Command::Frame(1)));
    let caller = paused(&events).await?;
    assert_eq!((caller.function, caller.line), (id, 7), "{caller:?}");
    assert_eq!(value(&caller, "P"), Some("7"));
    assert!(session.send(Command::StepOut));
    let back = paused(&events).await?;
    assert_eq!(back.stack.len(), 1, "{back:?}");
    assert!(session.send(Command::Continue));
    let looping = paused(&events).await?;
    assert_eq!(
        (looping.line, value(&looping, "I")),
        (9, Some("4")),
        "{looping:?}"
    );
    assert_eq!(value(&looping, "TOTAL"), Some("27"));

    assert!(session.send(Command::Assign {
        name: "TOTAL".into(),
        line: 2,
        value: "100".into(),
    }));
    let assigned = paused(&events).await?;
    assert_eq!(value(&assigned, "TOTAL"), Some("100"), "{assigned:?}");
    assert!(session.send(Command::Assign {
        name: "TOTAL".into(),
        line: 2,
        value: "nope".into(),
    }));
    assert!(paused(&events).await?.note.is_some());
    assert!(session.send(Command::Breakpoint {
        line: 4,
        enabled: true
    }));
    assert!(paused(&events).await?.note.is_some());
    assert!(session.send(Command::Breakpoint {
        line: 9,
        enabled: false
    }));
    assert_eq!(paused(&events).await?.breakpoints, [7]);
    assert!(session.send(Command::Continue));
    let Event::Finished(text) = next(&events).await? else {
        anyhow::bail!("the procedure did not finish")
    };
    assert_eq!(text, "Q = x109");
    let left = db
        .driver
        .execute_sql("SELECT COUNT(*) FROM debug_log")
        .await?;
    assert_eq!(left[0].rows[0][0].display(), "0");
    remove_package(&db).await
}

/// The next test needs an empty schema.
async fn remove_package(db: &Source) -> Result<()> {
    db.driver
        .execute_sql(
            "DROP PROCEDURE debug_spin; DROP PROCEDURE debug_main; DROP PACKAGE debug_kit; DROP \
             TABLE debug_log",
        )
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable Oracle container started by scripts/docker-tests.py"]
async fn live_oracle_debugger_stops_targets() -> Result<()> {
    let db = scratch("TABULA_TEST_STUDIO_URI").await?;
    db.driver.execute_sql(PACKAGE).await?;
    // A read-only call may not write.
    let mut call = request(prepared(&db, "DEBUG_MAIN").await?);
    call.values = vec![Some("7".into())];
    let (session, events, task) = launch(db.clone(), call);
    tokio::spawn(task);
    paused(&events).await?;
    assert!(session.send(Command::Continue));
    let Event::Failed(error) = next(&events).await? else {
        anyhow::bail!("a read-only call wrote data")
    };
    assert!(error.contains("ORA-01456"), "{error}");

    let spin = prepared(&db, "DEBUG_SPIN").await?;
    for running in [false, true] {
        let mut call = request(spin.clone());
        call.values.clear();
        let (session, events, task) = launch(db.clone(), call);
        let job = tokio::spawn(task);
        paused(&events).await?;
        if running {
            assert!(session.send(Command::Continue));
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        session.stop();
        let ended = next(&events).await?;
        ensure!(matches!(ended, Event::Stopped), "{ended:?}");
        job.await?;
    }
    let left = "SELECT COUNT(*) FROM V$SESSION WHERE STATUS = 'ACTIVE' AND TYPE = 'USER' AND \
                SQL_ID IS NOT NULL AND SID <> SYS_CONTEXT('USERENV', 'SID') AND USERNAME = USER";
    let active = db.driver.execute_sql(left).await?;
    assert_eq!(active[0].rows[0][0].display(), "0");
    remove_package(&db).await
}

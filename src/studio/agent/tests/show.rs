//! Charts of results, and what the user points at with `@`.
use zeroize::Zeroizing;

use super::*;

const SALES: &str = "CREATE TABLE \"Order Items\"(id INTEGER PRIMARY KEY, month TEXT, region \
                     TEXT, amount REAL);
    INSERT INTO \"Order Items\"(month, region, amount) VALUES ('2026-01', 'north', 10.5), \
                     ('2026-01', 'south', 4), ('2026-02', 'north', 7), ('2026-02', 'south', NULL);
    CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)";

const MONTHS: &str =
    "SELECT month, sum(amount) AS total FROM \"Order Items\" GROUP BY month ORDER BY month DESC";

fn charted(sql: &str, chart: Value) -> Vec<Play> {
    calls(&[("run_query", json!({"sql": sql, "chart": chart}))])
}

async fn one(shop: &Shop, sql: &str, chart: Value) -> Result<(Step, String)> {
    let scripts = vec![charted(sql, chart), answer(&["done"])];
    let mut outcome = play(shop, None, scripts, yes, reads).await?;
    let told = last(&outcome.sent[1]).to_owned();
    Ok((outcome.steps.remove(0), told))
}

#[tokio::test]
async fn test_should_draw_the_numbers_of_the_database() -> Result<()> {
    let shop = Shop::open("local", SALES).await?;
    let chart = json!({"kind": "column", "x": "month", "y": "TOTAL", "title": "By\nmonth"});
    let (step, told) = one(&shop, MONTHS, chart).await?;
    let chart = step.chart.context("no chart")?;
    let points = chart.graph.points.iter();
    let points = points.map(|point| (point.label.as_str(), point.value));
    // The order of the query stays.
    assert_eq!(
        points.collect::<Vec<_>>(),
        [("2026-02", 7.), ("2026-01", 14.5)]
    );
    assert_eq!(chart.graph.title, "By month");
    assert!(!chart.partial);
    chart.graph.validate()?;
    // The table has the values of the result, and no sums.
    assert_eq!(chart.columns, ["month", "total"]);
    assert_eq!(chart.rows, [["2026-02", "7"], ["2026-01", "14.5"]]);
    assert!(told.contains("已向用户显示图表") && told.contains("[\"2026-01\",14.5]"));

    let series = json!({"kind": "stacked", "x": "month", "y": "amount", "series": "region"});
    let sql = "SELECT month, region, amount FROM \"Order Items\"";
    let (step, _) = one(&shop, sql, series).await?;
    let chart = step.chart.context("no chart")?;
    // A missing value stays missing and is not a zero.
    assert_eq!(chart.graph.points[0].cells, [Some(10.5), Some(4.)]);
    assert_eq!(chart.graph.points[1].cells, [Some(7.), None]);
    Ok(())
}

#[tokio::test]
async fn test_should_say_why_there_is_no_chart() -> Result<()> {
    let shop = Shop::open("local", SALES).await?;
    let all = "SELECT month, region, amount FROM \"Order Items\"";
    for (sql, chart, reason) in [
        (
            all,
            json!({"kind": "line", "x": "month", "y": "amount"}),
            "同一个 x 有多行",
        ),
        (
            MONTHS,
            json!({"kind": "bar", "x": "week", "y": "total"}),
            "没有列“week”",
        ),
        (
            MONTHS,
            json!({"kind": "bar", "x": "total", "y": "month"}),
            "y 必须是数值列",
        ),
        (
            "SELECT month, amount FROM \"Order Items\" WHERE id > 99",
            json!({"kind": "pie", "x": "month", "y": "amount"}),
            "结果没有行",
        ),
    ] {
        let (step, told) = one(&shop, sql, chart).await?;
        // The query itself has worked.
        assert_eq!(step.state, StepState::Done);
        assert!(step.chart.is_none() && told.contains(reason), "{told}");
    }
    for chart in [
        json!({"kind": "stacked", "x": "month", "y": "total"}),
        json!({"kind": "pie", "x": "month", "y": "total", "series": "region"}),
        json!({"kind": "html", "x": "month", "y": "total"}),
        json!({"kind": "bar", "x": "month", "y": "total", "values": [1, 2]}),
    ] {
        let (step, _) = one(&shop, MONTHS, chart).await?;
        assert_eq!(step.state, StepState::Failed);
    }
    Ok(())
}

#[tokio::test]
async fn test_should_keep_the_exact_numbers_and_refuse_ambiguous_names() -> Result<()> {
    let shop = Shop::open("local", SALES).await?;
    let sql = "SELECT 'a' AS name, 9007199254740993 AS big UNION ALL SELECT 'b', 12345678901234567";
    let (step, _) = one(&shop, sql, json!({"kind": "bar", "x": "name", "y": "big"})).await?;
    let chart = step.chart.context("no chart")?;
    assert_eq!(chart.rows[0][1], "9007199254740993");
    assert_eq!(chart.rows[1][1], "12345678901234567");
    assert_eq!(chart.graph.title, "big · name");

    let sql = "SELECT month, id AS total, amount AS total FROM \"Order Items\"";
    let (step, told) = one(
        &shop,
        sql,
        json!({"kind": "bar", "x": "month", "y": "total"}),
    )
    .await?;
    assert!(
        step.chart.is_none() && told.contains("多个列叫“total”"),
        "{told}"
    );
    Ok(())
}

#[tokio::test]
async fn test_should_draw_more_rows_than_it_sends() -> Result<()> {
    let shop = Shop::open("local", SALES).await?;
    let count = |rows: usize| {
        format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows}) \
             SELECT i, i * 2 AS twice FROM n"
        )
    };
    let chart = || json!({"kind": "line", "x": "i", "y": "twice"});
    let (step, told) = one(&shop, &count(80), chart()).await?;
    let drawn = step.chart.context("no chart")?;
    assert_eq!((drawn.graph.points.len(), drawn.partial), (80, false));
    assert!(told.contains("[50,100]") && !told.contains("[51,102]"));
    assert!(told.contains("前 50 行"));

    let (step, _) = one(&shop, &count(1_200), chart()).await?;
    let drawn = step.chart.context("no chart")?;
    assert!(drawn.partial);
    assert_eq!(
        (drawn.graph.points.len(), drawn.graph.total_groups),
        (100, 1_000)
    );
    Ok(())
}

async fn point_at(
    shop: &Shop,
    references: Vec<Reference>,
    scripts: Vec<Vec<Play>>,
    decide: Decide,
) -> Result<(Vec<Step>, Conversation, End, Vec<Value>)> {
    let (address, server) = serve(scripts).await?;
    let setting = Setting {
        access: shop.access(),
        brain: Brain::Service(Service::new(
            address.as_str().try_into()?,
            "model".try_into()?,
            None,
        )?),
        level: Dial::new(Level::Schema),
        rules: AgentRules::default(),
        preview: false,
        pictures: false,
        skills: Vec::new(),
        plugins: Vec::new(),
        guidance: Default::default(),
        limits: Limits::default(),
    };
    let conversation = Conversation::new(&setting.access)?;
    let (news, received) = mpsc::channel(8);
    let question = Question {
        text: "What is in @Order Items?".into(),
        references,
        files: Vec::new(),
    };
    let stop = CancellationToken::new();
    let ((conversation, end), (steps, ..)) = tokio::join!(
        run(conversation, question, setting, news, stop),
        watch(received, decide)
    );
    Ok((steps, conversation, end, sent(server).await?))
}

#[tokio::test]
async fn test_should_send_the_structure_of_what_the_user_points_at() -> Result<()> {
    let shop = Shop::open("local", SALES).await?;
    let table = |name: &str| Reference::Table {
        schema: None,
        name: name.into(),
    };
    let sql = Reference::Sql {
        name: "query 1".into(),
        text: "SELECT 'mine'".into(),
    };
    let references = vec![
        table("Order Items"),
        sql,
        table("Order Items"),
        table("gone"),
    ];
    let (steps, _, end, sent) =
        point_at(&shop, references, vec![answer(&["ok"])], |_| true).await?;
    assert_eq!(end, End::Done);
    // One step reads both tables, once each.
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].title, "读取结构：Order Items, gone");
    let told = last(&sent[0]);
    let place = |text: &str| told.find(text).with_context(|| format!("{text}: {told}"));
    assert!(place("\"amount\"")? < place("SELECT 'mine'")?);
    assert!(place("SELECT 'mine'")? < place("What is in @Order Items?")?);
    assert!(
        told.contains("\"gone\"：") && !told.contains("north"),
        "{told}"
    );
    Ok(())
}

#[tokio::test]
async fn test_should_ask_before_reading_references_in_production() -> Result<()> {
    let shop = Shop::open("production", SALES).await?;
    let references = vec![Reference::Table {
        schema: None,
        name: "notes".into(),
    }];
    let (steps, .., sent) = point_at(&shop, references, vec![answer(&["ok"])], |_| false).await?;
    assert_eq!(steps[0].state, StepState::Refused);
    assert!(!sent[0].to_string().contains("body"));
    Ok(())
}

/// A saved conversation keeps the chart, and a file from before there were charts still opens.
#[tokio::test]
async fn test_should_keep_the_chart_of_a_saved_step() -> Result<()> {
    let shop = Shop::open("local", SALES).await?;
    let (step, _) = one(
        &shop,
        MONTHS,
        json!({"kind": "pie", "x": "month", "y": "total"}),
    )
    .await?;
    let mut saved = serde_json::to_value(&step)?;
    let read = serde_json::from_value::<Step>(saved.clone())?;
    let chart = read.chart.context("no chart")?;
    chart.graph.validate()?;
    assert_eq!(chart.graph.points[1].value, 14.5);
    saved.as_object_mut().context("no object")?.remove("chart");
    assert!(serde_json::from_value::<Step>(saved)?.chart.is_none());
    Ok(())
}

/// The next request must not hold a question that the user has taken back.
#[tokio::test]
async fn test_should_forget_references_with_their_question() -> Result<()> {
    let shop = Shop::open("local", SALES).await?;
    let failing = vec![crate::ai::testing::head("500 Internal Server Error")];
    let references = vec![Reference::Table {
        schema: None,
        name: "notes".into(),
    }];
    let (_, conversation, end, _) = point_at(&shop, references, vec![failing], |_| true).await?;
    assert!(matches!(end, End::Failed(_)), "{end:?}");
    let scripts = vec![answer(&["fine"])];
    let outcome = play(&shop, Some(conversation), scripts, yes, |_| ()).await?;
    let told = outcome.sent[0].to_string();
    assert!(
        !told.contains("body") && !told.contains("What is in"),
        "{told}"
    );
    Ok(())
}

/// Names with spaces and quotes, in the schema of the conversation and in another one.
#[tokio::test]
#[ignore = "requires an empty disposable PostgreSQL server from scripts/docker-tests.py"]
async fn live_references_to_other_schemas() -> Result<()> {
    let uri = std::env::var("TABULA_TEST_STUDIO_URI")?;
    let config = ConnectionConfig::from_uri("test", &uri)?;
    let password = url::Url::parse(&uri)?
        .password()
        .map(|text| Zeroizing::new(text.to_owned()));
    let folder = tempfile::tempdir()?;
    let state = AppState::in_folder(folder.path());
    let driver = engine::open(
        &config,
        password.clone(),
        false,
        state.raw_query_logger("test"),
    );
    let driver = driver.await?;
    driver
        .execute_sql(
            "CREATE TABLE \"it's \"\"odd\"\"\"(here int);CREATE SCHEMA \"Old Sales\";
             CREATE TABLE \"Old Sales\".\"it's \"\"odd\"\"\"(there int, PRIMARY KEY (there))",
        )
        .await?;
    let schemas = driver.list_schemas().await?;
    assert!(schemas.contains(&"Old Sales".to_owned()));
    let tables = driver.list_tables("Old Sales").await?;
    assert_eq!(tables, ["it's \"odd\""]);

    let (address, server) =
        serve(vec![calls(&[("list_tables", json!({}))]), answer(&["ok"])]).await?;
    let setting = Setting {
        access: Access::new(config, password, state, driver.clone()),
        brain: Brain::Service(Service::new(
            address.as_str().try_into()?,
            "model".try_into()?,
            None,
        )?),
        level: Dial::new(Level::Schema),
        rules: AgentRules::default(),
        preview: false,
        pictures: false,
        skills: Vec::new(),
        plugins: Vec::new(),
        guidance: Default::default(),
        limits: Limits::default(),
    };
    let conversation = Conversation::new(&setting.access)?;
    let table = |schema: Option<&str>| Reference::Table {
        schema: schema.map(str::to_owned),
        name: "it's \"odd\"".into(),
    };
    let question = Question {
        text: "Compare them".into(),
        references: vec![table(None), table(Some("Old Sales"))],
        files: Vec::new(),
    };
    let (news, received) = mpsc::channel(8);
    let stop = CancellationToken::new();
    let ((_, end), (steps, ..)) = tokio::join!(
        run(conversation, question, setting, news, stop),
        watch(received, |_| true)
    );
    assert_eq!(end, End::Done);
    assert_eq!(steps.len(), 3);
    assert!(steps[0].result.contains("\"here\"") && !steps[0].result.contains("\"there\""));
    assert!(steps[1].result.contains("\"there\"") && steps[1].result.contains("\"Old Sales\"."));
    // The list only covers one schema, and says so without the names of the others.
    assert!(steps[2].result.contains("架构 \"public\""));
    assert!(!steps[2].result.contains("Old Sales"));
    let sent = sent(server).await?;
    assert!(last(&sent[0]).contains("\"there\""));
    driver
        .execute_sql("DROP SCHEMA \"Old Sales\" CASCADE;DROP TABLE \"it's \"\"odd\"\"\"")
        .await?;
    Ok(())
}

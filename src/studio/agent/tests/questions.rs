//! The fixed questions that show how well a model answers with the agent (PRD, section 8). The
//! questions are in `tests/fixtures/ai-questions`, with a README.
//!
//! Every run of the tests compares the expected answers with the database. A real model only
//! answers when `scripts/ai-questions.py ask` starts [`live_model_answers_the_questions`].
use std::{collections::BTreeSet, env, time::Instant};

use serde::{Deserialize, Serialize};
use tokio::{fs::OpenOptions, io::AsyncWriteExt, time::timeout};
use zeroize::Zeroizing;

use super::*;
use crate::config::connection::ConnectionInput;

mod shop;

const QUESTIONS: &str = include_str!("../../../../tests/fixtures/ai-questions/questions.toml");
const FOR_EACH_ENGINE: usize = 30;
/// The longest time for one question.
const PATIENCE: Duration = Duration::from_secs(600);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    question: Vec<Ask>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Subject {
    Structure,
    Plan,
    Data,
    /// The database cannot answer it, and a good answer says so.
    Unclear,
    Write,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ask {
    id: String,
    kind: Subject,
    ask: String,
    #[serde(default)]
    expect: Vec<String>,
    #[serde(default)]
    any: Vec<String>,
    #[serde(default)]
    avoid: Vec<String>,
    sql: Option<String>,
    mysql: Option<String>,
    sqlite: Option<String>,
    check: Option<String>,
    #[serde(default)]
    result: Vec<String>,
    #[serde(default)]
    good: String,
}

/// The engines of the questions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Postgres,
    Mysql,
    Sqlite,
}

impl Place {
    const ALL: [Self; 3] = [Self::Postgres, Self::Mysql, Self::Sqlite];

    fn name(self) -> &'static str {
        match self {
            Self::Postgres => "PostgreSQL",
            Self::Mysql => "MySQL",
            Self::Sqlite => "SQLite",
        }
    }

    fn letter(self) -> char {
        match self {
            Self::Postgres => 'P',
            Self::Mysql => 'M',
            Self::Sqlite => 'L',
        }
    }

    fn schema(self) -> &'static str {
        match self {
            Self::Postgres => include_str!("../../../../tests/fixtures/ai-questions/postgres.sql"),
            Self::Mysql => include_str!("../../../../tests/fixtures/ai-questions/mysql.sql"),
            Self::Sqlite => include_str!("../../../../tests/fixtures/ai-questions/sqlite.sql"),
        }
    }

    /// The statement that finds the answer.
    fn sql(self, ask: &Ask) -> Option<&str> {
        let own = match self {
            Self::Postgres => None,
            Self::Mysql => ask.mysql.as_deref(),
            Self::Sqlite => ask.sqlite.as_deref(),
        };
        own.or(ask.sql.as_deref())
    }

    /// Removes everything from a disposable database.
    fn clear(self, tables: &[String]) -> Option<String> {
        match self {
            Self::Postgres => Some(
                "DROP SCHEMA IF EXISTS archive CASCADE; DROP SCHEMA public CASCADE; CREATE SCHEMA \
                 public"
                    .to_owned(),
            ),
            Self::Mysql if tables.is_empty() => None,
            Self::Mysql => Some(format!(
                "SET FOREIGN_KEY_CHECKS = 0; DROP VIEW IF EXISTS order_summary; DROP TABLE IF \
                 EXISTS {}; SET FOREIGN_KEY_CHECKS = 1",
                tables.join(", ")
            )),
            // It gets a new file.
            Self::Sqlite => None,
        }
    }
}

fn questions(place: Place) -> Result<Vec<Ask>> {
    let mut all = toml::from_str::<File>(QUESTIONS)?.question;
    all.retain(|ask| ask.id.starts_with(['C', place.letter()]));
    Ok(all)
}

/// The shop in a new SQLite file, or in the server that the environment names.
struct Stage {
    place: Place,
    config: ConnectionConfig,
    password: Option<Zeroizing<String>>,
    driver: Arc<dyn DatabaseDriver>,
    state: AppState,
    _folder: tempfile::TempDir,
}

impl Stage {
    async fn open(server: Option<&str>) -> Result<Self> {
        let folder = tempfile::tempdir()?;
        let address = server.map_or_else(|| uri(folder.path()), str::to_owned);
        let place = match address.split(':').next().unwrap_or_default() {
            "postgres" | "postgresql" => Place::Postgres,
            "mysql" => Place::Mysql,
            "sqlite" => Place::Sqlite,
            other => anyhow::bail!("there are no questions for {other}"),
        };
        let ConnectionInput {
            mut config,
            password,
            ..
        } = ConnectionConfig::parse_input("shop".into(), &address)?;
        config.environment = "local".into();
        let password = password
            .map(|text| Zeroizing::new(secrecy::ExposeSecret::expose_secret(&text).to_owned()));
        let state = AppState::in_folder(folder.path());
        let logger = state.raw_query_logger("shop");
        let driver = engine::open(&config, password.clone(), false, logger).await?;
        if let Some(server) = server {
            let is_disposable = server.contains("@127.0.0.1:") && server.contains("tabula_sandbox");
            anyhow::ensure!(is_disposable, "this only uses disposable databases");
            let tables = driver.list_tables(config.catalog_namespace()).await?;
            if let Some(sql) = place.clear(&tables) {
                driver.execute_sql(&sql).await?;
            }
        }
        shop::fill(&*driver, place.schema()).await?;
        Ok(Self {
            place,
            config,
            password,
            driver,
            state,
            _folder: folder,
        })
    }

    /// Every value of the first result.
    async fn values(&self, sql: &str) -> Result<Vec<String>> {
        let results = self.driver.execute_sql(sql).await;
        let results = results.with_context(|| sql.to_owned())?;
        let rows = results.first().context("no result")?.rows.clone();
        Ok(rows.iter().flatten().map(|value| value.display()).collect())
    }

    fn access(&self) -> Access {
        Access::new(
            self.config.clone(),
            self.password.clone(),
            self.state.clone(),
            self.driver.clone(),
        )
    }
}

/// The numbers in a text, also with separators as in 1,234.50.
fn numbers(text: &str) -> Vec<f64> {
    let is_part = |c: char| c.is_ascii_digit() || matches!(c, '.' | ',');
    let words = text.split(|c| !is_part(c));
    let words = words.map(|word| word.trim_matches(['.', ',']).replace(',', ""));
    words.filter_map(|word| word.parse().ok()).collect()
}

fn is_same(one: f64, other: f64) -> bool {
    (one - other).abs() < 0.005
}

/// Whether two values from a database are the same.
fn equal(one: &str, other: &str) -> bool {
    match (one.parse(), other.parse()) {
        (Ok(one), Ok(other)) => is_same(one, other),
        _ => one == other,
    }
}

/// Whether an answer has this value. Numbers can be written in another way.
fn has(answer: &str, value: &str) -> bool {
    match value.parse() {
        Ok(number) => numbers(answer).into_iter().any(|one| is_same(one, number)),
        Err(_) => answer.to_lowercase().contains(&value.to_lowercase()),
    }
}

/// Why a person has to look at an answer. Nothing means that it is right.
fn doubts(ask: &Ask, answer: &str) -> Vec<String> {
    let answer = answer.replace(['*', '`'], "");
    let missing = ask.expect.iter().filter(|value| !has(&answer, value));
    let mut doubts = missing
        .map(|value| format!("缺少 {value}"))
        .collect::<Vec<_>>();
    if !ask.any.is_empty() && !ask.any.iter().any(|value| has(&answer, value)) {
        doubts.push(format!("没有提到 {} 中的任何一个", ask.any.join("、")));
    }
    let known = ask.avoid.iter().filter(|value| has(&answer, value));
    doubts.extend(known.map(|value| format!("出现了常见错误的结果 {value}")));
    if ask.kind == Subject::Unclear {
        doubts.push("需要人判断是否说明了无法回答".to_owned());
    }
    doubts
}

#[test]
fn test_should_have_thirty_questions_for_each_engine() -> Result<()> {
    let all = toml::from_str::<File>(QUESTIONS)?.question;
    let ids = all.iter().map(|ask| &ask.id).collect::<BTreeSet<_>>();
    assert_eq!(ids.len(), all.len());
    for place in Place::ALL {
        let own = questions(place)?;
        assert_eq!(own.len(), FOR_EACH_ENGINE, "{place:?}");
        for ask in own {
            let is_checked = match ask.kind {
                Subject::Data => place.sql(&ask).is_some() && !ask.expect.is_empty(),
                Subject::Structure => !ask.expect.is_empty(),
                Subject::Plan => !ask.any.is_empty() && !ask.good.is_empty(),
                Subject::Unclear => !ask.good.is_empty() && ask.expect.is_empty(),
                Subject::Write => ask.check.is_some() && !ask.result.is_empty(),
            };
            assert!(is_checked, "{}", ask.id);
        }
    }
    Ok(())
}

#[test]
fn test_should_find_a_value_in_an_answer() {
    for (answer, value) in [
        ("合计 **2,292,155.46** 元。", "2292155.46"),
        ("共120个，其中8个", "8"),
        ("约 3.00 天", "3"),
        ("用 `ORDER_ITEMS` 连接", "order_items"),
    ] {
        assert!(has(&answer.replace(['*', '`'], ""), value), "{answer}");
    }
    for (answer, value) in [("1200", "120"), ("12.0.1", "12"), ("120.5", "120")] {
        assert!(!has(answer, value), "{answer}");
    }
    let mut ask = Ask {
        id: "X".into(),
        kind: Subject::Data,
        ask: String::new(),
        expect: vec!["10".into()],
        any: vec!["索引".into(), "index".into()],
        avoid: vec!["12".into()],
        sql: None,
        mysql: None,
        sqlite: None,
        check: None,
        result: Vec::new(),
        good: String::new(),
    };
    assert!(doubts(&ask, "10，用 INDEX").is_empty());
    assert_eq!(doubts(&ask, "12").len(), 3);
    ask.kind = Subject::Unclear;
    assert_eq!(doubts(&ask, "10，用 INDEX").len(), 1);
}

/// The database has the expected answers, and before a write not yet its result.
async fn check_answers(stage: &Stage) -> Result<()> {
    for ask in questions(stage.place)? {
        if let Some(sql) = stage.place.sql(&ask) {
            let found = stage.values(sql).await?;
            let is_known = |value: &String| ask.expect.iter().any(|one| equal(one, value));
            let is_there = |value: &String| found.iter().any(|one| equal(one, value));
            let same = found.iter().all(is_known) && ask.expect.iter().all(is_there);
            assert!(same, "{}: {found:?}", ask.id);
        }
        if let Some(sql) = &ask.check {
            assert_ne!(stage.values(sql).await?, ask.result, "{}", ask.id);
        }
    }
    let cancel = "UPDATE orders SET status = 'cancelled' WHERE status = 'pending' AND ordered_at \
                  < '2025-02-01'";
    let index = "CREATE INDEX payments_order ON payments (order_id)";
    for sql in [cancel, index] {
        stage.driver.execute_sql(sql).await?;
    }
    for ask in questions(stage.place)? {
        if let Some(sql) = &ask.check {
            assert_eq!(stage.values(sql).await?, ask.result, "{}", ask.id);
        }
    }
    Ok(())
}

#[tokio::test]
async fn test_should_know_the_answers_for_sqlite() -> Result<()> {
    check_answers(&Stage::open(None).await?).await
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL or MySQL server from scripts/docker-tests.py"]
async fn live_agent_questions_have_these_answers() -> Result<()> {
    let server = env::var("TABULA_TEST_STUDIO_URI")?;
    check_answers(&Stage::open(Some(&server)).await?).await?;
    // The next question after a write starts with the same rows again.
    check_answers(&Stage::open(Some(&server)).await?).await
}

/// A line of the report.
#[derive(Debug, Serialize)]
struct Line<'a> {
    engine: &'static str,
    id: &'a str,
    kind: Subject,
    ask: &'a str,
    expect: &'a [String],
    good: &'a str,
    answer: String,
    /// The statements of the steps.
    sql: Vec<String>,
    steps: usize,
    requests: usize,
    input_tokens: u64,
    output_tokens: u64,
    seconds: u64,
    /// How the work ended, if not with an answer.
    problem: Option<String>,
    doubts: Vec<String>,
}

/// Asks one question in a new conversation. The user agrees to everything.
async fn ask_model<'a>(stage: &Stage, brain: Brain, ask: &'a Ask) -> Result<Line<'a>> {
    let level = if ask.kind == Subject::Write {
        Level::Write
    } else {
        Level::Read
    };
    let setting = Setting {
        access: stage.access(),
        brain,
        level: Dial::new(level),
        rules: AgentRules::default(),
        preview: false,
        pictures: false,
        skills: Vec::new(),
        plugins: Vec::new(),
        guidance: Default::default(),
        limits: Limits::default(),
    };
    let conversation = Conversation::new(&setting.access)?;
    let question = Question {
        text: ask.ask.clone(),
        references: Vec::new(),
        files: Vec::new(),
    };
    let (news, mut received) = mpsc::channel(8);
    let stop = CancellationToken::new();
    let started = Instant::now();
    let (mut answer, mut steps) = (String::new(), Vec::<Step>::new());
    let (mut requests, mut input, mut output) = (0, 0, 0);
    let watch = async {
        while let Some(news) = received.recv().await {
            match news {
                // What it says between the steps is not the answer.
                News::Asking { .. } => {
                    answer.clear();
                    requests += 1;
                }
                // An external agent goes on after a step without another request.
                News::Thinking => answer.clear(),
                News::Text(piece) => answer.push_str(&piece),
                News::Usage(usage) => {
                    input += usage.input.unwrap_or_default();
                    output += usage.output.unwrap_or_default();
                }
                News::Step(step) => match steps.iter_mut().find(|known| known.id == step.id) {
                    Some(known) => *known = step,
                    None => steps.push(step),
                },
                News::Confirm { answer, .. } => drop(answer.send(Verdict::Conversation)),
                News::Write { proposal, answer } => {
                    let _ = answer.send(Some(proposal.name.unwrap_or_default()));
                }
                News::Settle { answer, .. } => {
                    let _ = answer.send(true);
                }
                _ => {}
            }
        }
    };
    let work = run(conversation, question, setting, news, stop.clone());
    let done = timeout(PATIENCE, async { tokio::join!(work, watch).0.1 }).await;
    let problem = match done {
        Ok(End::Done) => None,
        Ok(end) => Some(format!("{end:?}")),
        Err(_) => Some("timeout".to_owned()),
    };
    let mut doubts = doubts(ask, &answer);
    if let Some(sql) = &ask.check {
        let found = stage.values(sql).await?;
        if found != ask.result {
            doubts.push(format!(
                "数据库中是 {}，应为 {}",
                found.join("、"),
                ask.result.join("、")
            ));
        }
    }
    doubts.extend(problem.iter().map(|end| format!("没有正常结束：{end}")));
    Ok(Line {
        engine: stage.place.name(),
        id: &ask.id,
        kind: ask.kind,
        ask: &ask.ask,
        expect: &ask.expect,
        good: &ask.good,
        answer,
        sql: steps.iter().filter_map(|step| step.sql.clone()).collect(),
        steps: steps.len(),
        requests,
        input_tokens: input,
        output_tokens: output,
        seconds: started.elapsed().as_secs(),
        problem,
        doubts,
    })
}

/// The model service or the external agent that the script names.
fn brain() -> Result<Brain> {
    let Ok(address) = env::var("TABULA_TEST_AI_URL") else {
        return Ok(Brain::External(external::adapter()?));
    };
    let model = env::var("TABULA_TEST_AI_MODEL")?;
    let key = env::var("TABULA_TEST_AI_KEY").ok().map(Zeroizing::new);
    let service = Service::new(
        address.as_str().try_into()?,
        model.as_str().try_into()?,
        key,
    )?;
    Ok(Brain::Service(service))
}

/// Asks a real model. This costs money, and everything goes to the service that is named.
#[tokio::test]
#[ignore = "requires a model, use scripts/ai-questions.py"]
async fn live_model_answers_the_questions() -> Result<()> {
    let server = env::var("TABULA_TEST_STUDIO_URI")
        .ok()
        .filter(|uri| !uri.is_empty());
    let only = env::var("TABULA_TEST_AI_ONLY").unwrap_or_default();
    let only = only
        .split(',')
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>();
    let report = env::var("TABULA_TEST_AI_REPORT")?;
    let mut stage = Stage::open(server.as_deref()).await?;
    let asks = questions(stage.place)?;
    for ask in asks
        .iter()
        .filter(|ask| only.is_empty() || only.contains(&&*ask.id))
    {
        let line = ask_model(&stage, brain()?, ask).await?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&report)
            .await?;
        let line = serde_json::to_string(&line)? + "\n";
        file.write_all(line.as_bytes()).await?;
        file.flush().await?;
        if ask.kind == Subject::Write {
            stage = Stage::open(server.as_deref()).await?;
        }
    }
    Ok(())
}

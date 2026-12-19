use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::*;
use crate::studio::check_cancel;

pub(super) struct TestSource {
    config: ConnectionConfig,
    db: Source,
}
impl TestSource {
    pub(super) async fn demo() -> Result<Self> {
        Ok(Self {
            config: ConnectionConfig::demo(),
            db: crate::studio::demo().await?,
        })
    }
    fn step(&self, action: Action) -> Step {
        Step {
            source: Binding::try_from(&self.config).expect("valid test binding"),
            action,
        }
    }
}
#[async_trait::async_trait]
impl Connector for TestSource {
    async fn open(&self, binding: &Binding) -> Result<Source> {
        self.readonly(binding)?;
        Ok(self.db.clone())
    }
    fn readonly(&self, binding: &Binding) -> Result<bool> {
        Ok(binding
            .resolve(std::slice::from_ref(&self.config))?
            .read_only)
    }
}
pub(super) fn job(source: &TestSource, dir: &Path) -> Result<Job> {
    let mut job = Job::new("日报".into(), dir.to_owned())?;
    job.steps.push(source.step(Action::Query {
        sql: "SELECT count(*) AS total FROM orders".into(),
        format: Format::Stream(StreamFormat::Csv),
    }));
    job.steps.push(source.step(Action::Export {
        table: "orders".into(),
        format: Format::Excel,
    }));
    Ok(job)
}

#[test]
fn validation_rejects_credential_commands_writes_and_replaced_bindings() -> Result<()> {
    assert!(check_query(&Db::Redis, "AUTH username password").is_err());
    assert!(check_query(&Db::Redis, "GET x\nDEL x").is_err());
    assert!(
        check_query(
            &Db::Postgres,
            "WITH ids AS (DELETE FROM a RETURNING id) SELECT * FROM ids"
        )
        .is_err()
    );
    assert!(check_query(&Db::Postgres, "SELECT 1;DROP TABLE x").is_err());
    assert!(
        check_query(
            &Db::MongoDb,
            r#"{"aggregate":"orders","pipeline":[{"$out":"archive"}],"cursor":{}}"#
        )
        .is_err()
    );
    let mut cfg = ConnectionConfig::from_uri("live", "mysql://user:topsecret@host/test")?;
    let b = Binding::try_from(&cfg)?;
    assert!(!serde_json::to_string(&b)?.contains("topsecret"));
    cfg.name = "new label".into();
    b.resolve(&[cfg.clone()])?;
    cfg.database = Some("other".into());
    assert!(b.resolve(&[cfg]).is_err());
    Ok(())
}

#[tokio::test]
async fn local_jobs_are_revisioned_and_bound_to_sources() -> Result<()> {
    let mut p = TestSource::demo().await?;
    let folder = tempfile::tempdir()?;
    let mut job = job(&p, folder.path())?;
    let backing = Library::for_test(folder.path().join("jobs.json"));
    let mut current = backing.load::<Vec<Job>>()?;
    let old = current.clone();
    current.data.push(job.clone());
    backing.save(current)?;
    assert!(backing.save(old).is_err());
    let stored = backing.load::<Vec<Job>>()?.data.remove(0);
    stored.review(&[p.config.clone()])?;
    let token = CancellationToken::new();
    for action in [
        Action::Backup,
        Action::Dictionary,
        Action::Model,
        Action::Metrics,
    ] {
        execute::run(&p.step(action), &p, folder.path(), &token).await?;
    }
    for name in [
        "database.sqlite",
        "dictionary.html",
        "dictionary.json",
        "model.json",
        "model.svg",
        "metrics.csv",
    ] {
        let output = folder.path().join(name);
        ensure!(output.metadata()?.len() > 10, "{name} not generated");
    }
    let path = folder.path().join("test.csv");
    tokio::fs::write(&path, "id,name\n1,测试\n2,第二行").await?;
    p.db.driver
        .execute_sql("CREATE TABLE imported(id INTEGER PRIMARY KEY,name TEXT NOT NULL)")
        .await?;
    let task = p.step(Action::Import {
        table: "imported".into(),
        path,
    });
    job.steps.push(task.clone());
    assert!(job.writes());
    execute::run(&task, &p, folder.path(), &token).await?;
    assert_eq!(p.db.driver.count_rows("imported", None).await?, 2);
    assert!(
        execute::run(&task, &p, folder.path(), &token)
            .await
            .is_err()
    );
    assert_eq!(p.db.driver.count_rows("imported", None).await?, 2);
    p.config.read_only = true;
    assert!(job.review(&[p.config.clone()]).is_err());
    let mut read_job = job.clone();
    read_job.steps = vec![p.step(task.action.clone())];
    assert!(read_job.review(&[p.config.clone()]).is_err());
    token.cancel();
    assert!(check_cancel(&token).is_err());
    assert!(
        execute::run(&p.step(Action::Metrics), &p, folder.path(), &token)
            .await
            .is_err()
    );
    Ok(())
}

async fn network() -> Result<TestSource> {
    let uri = std::env::var("TABULA_TEST_STUDIO_URI")?;
    let url = url::Url::parse(&uri)?;
    ensure!(
        url.host_str() == Some("127.0.0.1")
            && url.port().is_some()
            && matches!(url.path(), "/tabula_sandbox" | "/0")
    );
    Ok(TestSource {
        config: ConnectionConfig::from_uri("qa", &uri)?,
        db: crate::studio::checks::temporary().await?,
    })
}

#[tokio::test]
#[ignore = "local disposable Docker test database"]
async fn live_job_steps_and_artifacts() -> Result<()> {
    let p = network().await?;
    let db = &p.db;
    let dir = tempfile::tempdir()?;
    let folder = dir.path();
    let token = CancellationToken::new();
    let table = "tabula_task_data";
    let mut steps = vec![Action::Metrics, Action::Backup];
    let csv = Format::Stream(StreamFormat::Csv);
    let (query, cleanup, backup) = match db.kind {
        Db::MongoDb => {
            db.driver
                .execute_sql(
                    r#"{"insert":"tabula_task_data","documents":[{"id":1,"city":"宁波"}]}"#,
                )
                .await?;
            steps.push(Action::MongoExport {
                collection: table.into(),
                filter: "{}".into(),
            });
            steps.push(Action::MongoImport {
                collection: "tabula_task_import".into(),
                path: folder.join("documents.ndjson"),
            });
            (
                r#"{"find":"tabula_task_data","filter":{"id":1}}"#.to_string(),
                r#"{"drop":"tabula_task_import"}
{"drop":"tabula_task_data"}"#
                    .to_string(),
                "mongodb.zip",
            )
        }
        Db::Redis => {
            db.driver.execute_sql("SET tabula_task_data 宁波").await?;
            (
                "GET tabula_task_data".into(),
                "DEL tabula_task_data".into(),
                "keys.tredis",
            )
        }
        _ => {
            let ddl = if db.kind == Db::Clickhouse {
                "CREATE TABLE tabula_task_data(id UInt32, city String) ENGINE=MergeTree ORDER BY id"
            } else {
                "CREATE TABLE tabula_task_data(id INT PRIMARY KEY, city VARCHAR(32))"
            };
            db.driver.execute_sql(ddl).await?;
            db.driver
                .execute_sql("INSERT INTO tabula_task_data VALUES (1,'Ningbo')")
                .await?;
            steps.push(Action::Dictionary);
            steps.push(Action::Export {
                table: table.into(),
                format: Format::Excel,
            });
            if db.kind != Db::Clickhouse {
                steps.push(Action::Model);
                let path = folder.join("incoming.csv");
                tokio::fs::write(&path, "id,city\n2,Shanghai\n3,Seoul\n").await?;
                steps.push(Action::Import {
                    table: table.into(),
                    path,
                });
            }
            (
                "SELECT city FROM tabula_task_data WHERE id=1".into(),
                "DROP TABLE tabula_task_data".into(),
                "database.sql",
            )
        }
    };
    steps.push(Action::Query {
        sql: query,
        format: csv,
    });
    let run = async {
        for action in steps {
            let title = action.title();
            execute::run(&p.step(action), &p, folder, &token)
                .await
                .with_context(|| title)?;
        }
        if super::super::relational(&db.kind) {
            assert_eq!(db.driver.count_rows(table, None).await?, 3);
            ensure!(folder.join("model.svg").is_file());
        }
        ensure!(folder.join(backup).metadata()?.len() > 12);
        let data = tokio::fs::read_to_string(folder.join("result-01.csv")).await?;
        ensure!(
            data.contains("宁波") || data.contains("Ningbo"),
            "query output differs from input"
        );
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let cleanup = db.driver.execute_sql(&cleanup).await;
    run?;
    cleanup?;
    Ok(())
}

struct Pair(Arc<TestSource>, Arc<TestSource>);
#[async_trait::async_trait]
impl Connector for Pair {
    async fn open(&self, b: &Binding) -> Result<Source> {
        if b.id == self.0.config.id {
            self.0.open(b).await
        } else {
            self.1.open(b).await
        }
    }
    fn readonly(&self, b: &Binding) -> Result<bool> {
        if b.id == self.0.config.id {
            self.0.readonly(b)
        } else {
            self.1.readonly(b)
        }
    }
}
#[tokio::test]
#[ignore = "a pair of disposable servers launched by scripts/docker-tests.py"]
async fn live_job_cross_server_sequence() -> Result<()> {
    use crate::studio::checks::scratch;
    let a = network().await?;
    let b = TestSource {
        config: ConnectionConfig::from_uri("dest", &std::env::var("TABULA_TEST_DESTINATION_URI")?)?,
        db: scratch("TABULA_TEST_DESTINATION_URI").await?,
    };
    let dir = tempfile::tempdir()?;
    let provider = Arc::new(Pair(Arc::new(a), Arc::new(b)));
    provider
        .0
        .db
        .driver
        .execute_sql("CREATE TABLE job_items(id INT PRIMARY KEY)")
        .await?;
    provider
        .0
        .db
        .driver
        .execute_sql("INSERT INTO job_items VALUES(1),(2)")
        .await?;
    let mut recipe = Job::new("两库".into(), dir.path().into())?;
    recipe.steps = vec![
        provider.0.step(Action::Backup),
        provider.0.step(Action::Transfer {
            target: Binding::try_from(&provider.1.config)?,
            options: bulk::Options {
                tables: vec!["job_items".into()],
                ..Default::default()
            },
        }),
        provider.1.step(Action::Query {
            sql: "SELECT COUNT(*) AS total FROM copy_job_items".into(),
            format: Format::Stream(StreamFormat::Csv),
        }),
    ];
    let hub = Hub::default();
    ensure!(
        hub.test_run(recipe.clone(), provider.clone(), false, dir.path())
            .await
            .is_err()
    );
    hub.test_run(recipe.clone(), provider.clone(), true, dir.path())
        .await?;
    let log = hub.status(&recipe.id).history;
    ensure!(log[0].ok, "{:?}", log[0].events);
    assert_eq!(
        tokio::fs::read_to_string(log[0].directory.join("03/result-01.csv"))
            .await?
            .trim(),
        "total\n2"
    );
    provider
        .0
        .db
        .driver
        .execute_sql("DROP TABLE job_items")
        .await?;
    provider
        .1
        .db
        .driver
        .execute_sql("DROP TABLE copy_job_items")
        .await?;
    Ok(())
}

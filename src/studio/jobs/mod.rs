//! Session-armed local jobs. Definitions store connection references and
//! parameters. A reference includes the endpoint fingerprint, so replacing
//! an entry or switching a database cannot silently redirect a write.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    Source, bulk,
    charts::board::Board,
    library::Library,
    mail::{self, Account},
    maintenance,
    synthesis::Setting,
};
use crate::{
    config::connection::{ConnectionConfig, DatabaseKind as Db},
    db::value::hex_bytes,
    engine::{self, DataModel},
    export::StreamFormat,
    i18n::{tf, tr},
};

mod execute;
mod manager;
mod schedule;
pub use manager::{Hub, Status};
pub use schedule::Schedule;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Binding {
    pub id: String,
    pub label: String,
    pub kind: Db,
    fingerprint: String,
}
impl TryFrom<&ConnectionConfig> for Binding {
    type Error = anyhow::Error;
    fn try_from(cfg: &ConnectionConfig) -> Result<Self> {
        // The digest intentionally contains no password. Refreshing a
        // keychain item does not invalidate references to the same server.
        let mut identity = cfg.clone();
        identity.name.clear();
        identity.folder = None;
        identity.profile_of = None;
        let bytes = serde_json::to_vec(&identity).context(tr("无法生成连接指纹"))?;
        Ok(Self {
            id: cfg.id.clone(),
            label: format!(
                "{} · {}",
                cfg.name,
                if cfg.kind.spans_schemas() {
                    let ns = cfg.catalog_namespace();
                    let db = cfg.database.as_deref().unwrap_or_default();
                    if ns.is_empty() {
                        db.to_string()
                    } else {
                        format!("{db}.{ns}")
                    }
                } else {
                    cfg.catalog_namespace().to_string()
                }
            ),
            kind: cfg.kind.clone(),
            fingerprint: hex_bytes(&Sha256::digest(bytes)),
        })
    }
}
impl Binding {
    pub fn resolve<'a>(&self, all: &'a [ConnectionConfig]) -> Result<&'a ConnectionConfig> {
        let cfg = all.iter().find(|c| c.id == self.id).with_context(|| {
            tf!(
                "找不到连接 {}，请重新选择",
                "Connection {} was not found. Select it again",
                self.label
            )
        })?;
        ensure!(
            cfg.kind == self.kind && Self::try_from(cfg)?.fingerprint == self.fingerprint,
            tf!(
                "连接 {} 的目标或安全设置已更改，请重新选择",
                "The target or security settings of connection {} changed. Select it again",
                self.label
            )
        );
        Ok(cfg)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Format {
    Stream(StreamFormat),
    Excel,
}
impl Format {
    pub fn choices() -> Vec<Self> {
        let mut items = vec![Self::Excel];
        items.extend(
            StreamFormat::ALL
                .iter()
                .filter(|v| **v != StreamFormat::Sql)
                .copied()
                .map(Self::Stream),
        );
        items
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Excel => "Excel",
            Self::Stream(f) => f.label(),
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Self::Excel => "xlsx",
            Self::Stream(f) => f.extension(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Query {
        sql: String,
        format: Format,
    },
    Export {
        table: String,
        format: Format,
    },
    Import {
        table: String,
        path: PathBuf,
    },
    Backup,
    Dictionary,
    Model,
    Dashboard,
    Metrics,
    Transfer {
        target: Binding,
        options: bulk::Options,
    },
    Generate {
        table: String,
        settings: Vec<Setting>,
        count: usize,
        seed: u64,
    },
    Mask {
        table: String,
        settings: Vec<Setting>,
        copy: String,
    },
    MongoExport {
        collection: String,
        filter: String,
    },
    MongoImport {
        collection: String,
        path: PathBuf,
    },
    /// Runs statements that change data or structure.
    Script {
        sql: String,
    },
    SqlFile {
        path: PathBuf,
        /// Allows statements such as `DROP TABLE` or `DELETE` without a condition.
        destructive: bool,
    },
    /// Adds missing tables, fields and indexes to the target. Never removes anything.
    Structure {
        target: Binding,
        alter: bool,
    },
    Maintain {
        task: maintenance::Task,
        table: String,
    },
}

impl Action {
    /// The connection that this step writes to, when it is not the source.
    pub fn target(&self) -> Option<&Binding> {
        match self {
            Self::Transfer { target, .. } | Self::Structure { target, .. } => Some(target),
            _ => None,
        }
    }
    pub fn title(&self) -> &'static str {
        match self {
            Self::Query { .. } => tr("查询并导出"),
            Self::Export { .. } => tr("导出表"),
            Self::Import { .. } => tr("导入文件"),
            Self::Backup => tr("数据库备份"),
            Self::Dictionary => tr("数据字典"),
            Self::Model => tr("模型快照"),
            Self::Dashboard => tr("刷新看板并导出"),
            Self::Metrics => tr("服务器指标"),
            Self::Transfer { options, .. } => match options.method {
                super::transfer::Method::Sync => tr("数据同步"),
                super::transfer::Method::Create => tr("复制新表"),
                super::transfer::Method::Append => tr("追加数据"),
            },
            Self::Generate { .. } => tr("生成数据"),
            Self::Mask { .. } => tr("脱敏副本"),
            Self::MongoExport { .. } => tr("导出文档"),
            Self::MongoImport { .. } => tr("导入文档"),
            Self::Script { .. } => tr("执行脚本"),
            Self::SqlFile { .. } => tr("执行 SQL 文件"),
            Self::Structure { .. } => tr("结构同步"),
            Self::Maintain { .. } => tr("数据库维护"),
        }
    }
    pub fn writes(&self) -> bool {
        matches!(
            self,
            Self::Import { .. }
                | Self::Transfer { .. }
                | Self::Generate { .. }
                | Self::Mask { .. }
                | Self::MongoImport { .. }
                | Self::Script { .. }
                | Self::SqlFile { .. }
                | Self::Structure { .. }
                | Self::Maintain { .. }
        )
    }
    pub fn description(&self) -> String {
        match self {
            Self::Query { sql, format } => format!("{} · {}", format.label(), brief(sql)),
            Self::Script { sql } => brief(sql),
            Self::SqlFile { path, .. } => path.display().to_string(),
            Self::Structure { target, alter } => format!(
                "→ {} · {}",
                target.label,
                if *alter {
                    tr("新增并修改字段")
                } else {
                    tr("仅新增")
                }
            ),
            Self::Maintain { task, table } => {
                if table.is_empty() {
                    task.title().into()
                } else {
                    format!("{} · {table}", task.title())
                }
            }
            Self::Export { table, format } => format!("{table} → {}", format.label()),
            Self::Import { table, path }
            | Self::MongoImport {
                collection: table,
                path,
            } => format!("{} → {table}", path.display()),
            Self::Backup => tr("当前数据库").into(),
            Self::Dictionary => "HTML + JSON".into(),
            Self::Model => "SVG + JSON".into(),
            Self::Dashboard => tr("全部页面 · HTML").into(),
            Self::Metrics => "CSV".into(),
            Self::Transfer { target, options } => tf!(
                "{} 张表 → {} · {}表名{}",
                "{} tables → {} · {}table name{}",
                options.tables.len(),
                target.label,
                options.prefix,
                options.suffix
            ),
            Self::Generate { table, count, .. } => {
                tf!("{table} · {count} 行", "{table} · Rows: {count}")
            }
            Self::Mask { table, copy, .. } => format!("{table} → {copy}"),
            Self::MongoExport { collection, .. } => format!("{collection} → JSONL"),
        }
    }
    pub fn validate(&self, kind: &Db) -> Result<()> {
        let table_name = |name: &str| ensure_name(name, tr("表或集合"));
        match self {
            Self::Query { sql, format } => {
                ensure!(
                    !sql.trim().is_empty() && sql.len() <= 1024 * 1024,
                    tr("请输入 1 MiB 以内的一条查询")
                );
                check_query(kind, sql)?;
                ensure!(
                    !matches!(format, Format::Stream(StreamFormat::Sql)),
                    tr("请选择结果文件格式")
                );
            }
            Self::Export { table, format } => {
                table_name(table)?;
                ensure!(kind.is_sql(), tr("文档或键请使用专用导出、备份或查询"));
                ensure!(
                    !matches!(format, Format::Stream(StreamFormat::Sql)),
                    tr("请选择数据文件格式")
                );
            }
            Self::Import { table, path } => {
                table_name(table)?;
                ensure!(super::relational(kind), tr("文件导入需要关系数据库"));
                ensure!(path.is_absolute(), tr("请选择导入文件"));
                crate::import::Format::path(path)?;
            }
            Self::Model => ensure!(super::relational(kind), tr("模型快照需要关系数据库")),
            Self::Dictionary => ensure!(
                kind.info().model != DataModel::KeyValue,
                tr("键值数据库不支持数据字典")
            ),
            Self::Transfer { options, target } => {
                options.validate()?;
                ensure!(
                    super::relational(kind) && super::relational(&target.kind),
                    tr("表传输需要关系数据库")
                );
                ensure!(
                    !options.delete,
                    tr("删除目标独有行需要在多表传输中手动预览并确认")
                );
            }
            Self::Generate {
                table,
                settings,
                count,
                ..
            } => {
                table_name(table)?;
                ensure!(
                    super::relational(kind) && !settings.is_empty() && (1..=10000).contains(count),
                    tr("请核对生成规则和行数")
                );
            }
            Self::Mask {
                table,
                settings,
                copy,
            } => {
                table_name(table)?;
                table_name(copy)?;
                ensure!(
                    super::relational(kind) && !settings.is_empty() && table != copy,
                    tr("脱敏任务需要独立的新表")
                );
            }
            Self::MongoExport { collection, .. } | Self::MongoImport { collection, .. } => {
                ensure!(
                    kind.info().model == DataModel::Document,
                    tr("请连接 MongoDB")
                );
                table_name(collection)?;
                if let Self::MongoImport { path, .. } = self {
                    ensure!(path.is_absolute(), tr("请选择文档文件"));
                    mongo_format(path)?;
                }
            }
            Self::Script { sql } => {
                ensure!(
                    !sql.trim().is_empty() && sql.len() <= 1024 * 1024,
                    tr("请输入 1 MiB 以内的脚本")
                );
                ensure!(
                    !kind.has_credentials(sql),
                    tr("脚本会保存在本机，不能包含密码")
                );
            }
            Self::SqlFile { path, .. } => {
                ensure!(kind.is_sql(), tr("SQL 文件需要 SQL 数据库"));
                ensure!(path.is_absolute(), tr("请选择 SQL 文件"));
            }
            Self::Structure { target, .. } => ensure!(
                super::relational(kind) && super::relational(&target.kind),
                tr("结构同步需要关系数据库")
            ),
            Self::Maintain { task, table } => {
                ensure!(
                    maintenance::Task::available(kind).contains(task),
                    tf!(
                        "此数据库不支持{}",
                        "This database does not support: {}",
                        task.title()
                    )
                );
                if task.needs_table(kind) {
                    table_name(table)?;
                }
            }
            Self::Backup | Self::Dashboard | Self::Metrics => (),
        }
        Ok(())
    }
}

fn brief(text: &str) -> String {
    text.trim()
        .replace(['\n', '\r'], " ")
        .chars()
        .take(96)
        .collect()
}

fn ensure_name(name: &str, label: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty() && !name.chars().any(char::is_control),
        tf!("请填写有效的{label}名称", "Enter a valid name: {label}")
    );
    Ok(())
}

fn mongo_format(path: &Path) -> Result<super::mongo::archive::Format> {
    use super::mongo::archive::Format;
    match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "json" => Ok(Format::Json),
        "bson" => Ok(Format::Bson),
        "jsonl" | "ndjson" => Ok(Format::Lines),
        _ => bail!(tr("请选择 JSON、JSONL 或 BSON 文件")),
    }
}

fn check_query(kind: &Db, sql: &str) -> Result<()> {
    let script = kind.parse_script(sql)?;
    let read = script.len() == 1
        && script.iter().all(|statement| statement.reads_data)
        && !kind.has_credentials(sql);
    ensure!(
        read,
        tr("查询步骤只接受单条读取命令，请通过专用步骤配置写入")
    );
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub source: Binding,
    pub action: Action,
}
/// Who hears about a finished run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notify {
    pub to: Vec<String>,
    pub on_success: bool,
    pub on_failure: bool,
    /// Sends the files that the steps created.
    pub attach: bool,
}

impl Notify {
    fn validate(&self) -> Result<()> {
        mail::recipients(&self.to.join(","))?;
        ensure!(
            self.on_success || self.on_failure,
            tr("请选择在成功或失败时发送邮件")
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub output: PathBuf,
    pub steps: Vec<Step>,
    pub schedule: Schedule,
    pub keep_going: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<Notify>,
}
impl Job {
    pub fn new(name: String, output: PathBuf) -> Result<Self> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(Self {
            id: hex_bytes(&bytes),
            name,
            output,
            steps: vec![],
            schedule: Schedule::Manual,
            keep_going: false,
            notify: None,
        })
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.id.len() == 32 && self.id.bytes().all(|c| c.is_ascii_hexdigit()),
            tr("任务标识无效")
        );
        ensure_name(&self.name, tr("任务"))?;
        ensure!(
            self.name.chars().count() <= 80,
            tr("任务名称最多 80 个字符")
        );
        ensure!(self.output.is_absolute(), tr("请选择输出目录"));
        ensure!(
            (1..=64).contains(&self.steps.len()),
            tr("每个任务需要 1 到 64 个步骤")
        );
        self.schedule.next(chrono::Local::now())?;
        if let Some(notify) = &self.notify {
            notify.validate().context(tr("邮件通知"))?;
        }
        for (i, step) in self.steps.iter().enumerate() {
            step.action
                .validate(&step.source.kind)
                .with_context(|| tf!("第 {} 步", "Step {}", i + 1))?;
        }
        Ok(())
    }
    pub fn writes(&self) -> bool {
        self.steps.iter().any(|s| s.action.writes())
    }
    pub fn review(&self, configs: &[ConnectionConfig]) -> Result<()> {
        self.validate()?;
        ensure!(self.output.is_dir(), tr("输出目录不存在或无法访问"));
        for step in &self.steps {
            let from = step.source.resolve(configs)?;
            let writer = match step.action.target() {
                Some(target) => target.resolve(configs)?,
                None => from,
            };
            ensure!(
                !step.action.writes() || !writer.read_only,
                tf!("{} 为只读连接", "{} is a read-only connection", writer.name)
            );
            if let Action::Import { path, .. }
            | Action::MongoImport { path, .. }
            | Action::SqlFile { path, .. } = &step.action
            {
                ensure!(
                    path.is_file(),
                    tf!(
                        "文件不存在 · {}",
                        "The file does not exist · {}",
                        path.display()
                    )
                );
            }
        }
        Ok(())
    }
}

#[async_trait::async_trait]
pub trait Connector: Send + Sync {
    async fn open(&self, binding: &Binding) -> Result<Source>;
    fn readonly(&self, binding: &Binding) -> Result<bool>;
    fn board(&self, _: &Binding) -> Result<Board> {
        bail!(tr("没有可用的看板"))
    }
    /// The mail account for notifications.
    fn mail(&self) -> Result<Account> {
        Account::saved()
    }
}

pub fn find_job<'a>(jobs: &'a [Job], key: &str) -> Result<&'a Job> {
    let trimmed = key.trim();
    ensure!(!trimmed.is_empty(), tr("请输入任务名称或 ID"));
    if let Some(exact) = jobs.iter().find(|j| j.id == trimmed) {
        return Ok(exact);
    }
    let matches: Vec<&Job> = jobs
        .iter()
        .filter(|j| j.name.eq_ignore_ascii_case(trimmed))
        .collect();
    match matches.as_slice() {
        [only] => Ok(*only),
        [] => bail!(tf!("找不到任务 {trimmed}", "Job {trimmed} was not found")),
        _ => bail!(tf!(
            "存在多个同名任务 {trimmed}，请使用任务 ID",
            "Several jobs are named {trimmed}. Use the job ID"
        )),
    }
}

pub struct HeadlessConnector {
    pub all: Vec<ConnectionConfig>,
    pub state: crate::state::AppState,
}

#[async_trait::async_trait]
impl Connector for HeadlessConnector {
    fn readonly(&self, binding: &Binding) -> Result<bool> {
        Ok(binding.resolve(&self.all)?.read_only)
    }
    fn board(&self, binding: &Binding) -> Result<Board> {
        let cfg = binding.resolve(&self.all)?;
        Ok(Library::scoped("dashboards.json", cfg)?
            .load::<Board>()?
            .data)
    }
    async fn open(&self, binding: &Binding) -> Result<Source> {
        let config = binding.resolve(&self.all)?;
        ensure!(
            !config.prompt_password,
            tf!(
                "连接 {} 需要交互输入密码，无法在命令行无头模式下运行",
                "Connection {} asks for a password and cannot run without a window",
                config.name
            )
        );
        ensure!(
            !config.is_in_memory(),
            tr("内存 SQLite 连接无法在命令行无头模式下重新打开")
        );
        let logger = self.state.raw_query_logger(config.name.clone());
        let driver = engine::open(config, None, true, logger).await?;
        let namespace = super::namespace(config, driver.as_ref()).await?;
        Ok(Source {
            driver,
            kind: config.kind.clone(),
            namespace,
        })
    }
}

pub fn library() -> Result<Library> {
    Library::local("jobs.json")
}
#[cfg(test)]
mod tests;

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn test_should_find_job_by_id_or_unique_name() -> Result<()> {
        let j1 = Job::new("Nightly".into(), PathBuf::from("/tmp"))?;
        let j2 = Job::new("nightly".into(), PathBuf::from("/tmp"))?;
        let j3 = Job::new("Hourly".into(), PathBuf::from("/tmp"))?;
        let list = [j1.clone(), j2.clone(), j3.clone()];
        assert_eq!(find_job(&list, &j2.id)?.id, j2.id);
        assert_eq!(find_job(&list, "hourly")?.id, j3.id);
        assert!(find_job(&list, "nightly").is_err());
        assert!(find_job(&list, "missing").is_err());
        Ok(())
    }
}

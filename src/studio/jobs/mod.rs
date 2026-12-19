//! Session-armed local jobs. Definitions store connection references and
//! parameters. A reference includes the endpoint fingerprint, so replacing
//! an entry or switching a database cannot silently redirect a write.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Source, bulk, charts::board::Board, library::Library, synthesis::Setting};
use crate::{
    config::connection::{ConnectionConfig, DatabaseKind as Db},
    db::{self, value::hex_bytes},
    export::StreamFormat,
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
        let bytes = serde_json::to_vec(&identity).context("无法生成连接指纹")?;
        Ok(Self {
            id: cfg.id.clone(),
            label: format!(
                "{} · {}",
                cfg.name,
                if cfg.kind == Db::Postgres {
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
        let cfg = all
            .iter()
            .find(|c| c.id == self.id)
            .with_context(|| format!("找不到连接 {}，请重新选择", self.label))?;
        ensure!(
            cfg.kind == self.kind && Self::try_from(cfg)?.fingerprint == self.fingerprint,
            "连接 {} 的目标或安全设置已更改，请重新选择",
            self.label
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
}

impl Action {
    pub fn title(&self) -> &'static str {
        match self {
            Self::Query { .. } => "查询并导出",
            Self::Export { .. } => "导出表",
            Self::Import { .. } => "导入文件",
            Self::Backup => "数据库备份",
            Self::Dictionary => "数据字典",
            Self::Model => "模型快照",
            Self::Dashboard => "刷新看板并导出",
            Self::Metrics => "服务器指标",
            Self::Transfer { options, .. } => match options.method {
                super::transfer::Method::Sync => "数据同步",
                super::transfer::Method::Create => "复制新表",
                super::transfer::Method::Append => "追加数据",
            },
            Self::Generate { .. } => "生成数据",
            Self::Mask { .. } => "脱敏副本",
            Self::MongoExport { .. } => "导出文档",
            Self::MongoImport { .. } => "导入文档",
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
        )
    }
    pub fn description(&self) -> String {
        match self {
            Self::Query { sql, format } => format!(
                "{} · {}",
                format.label(),
                sql.trim()
                    .replace(['\n', '\r'], " ")
                    .chars()
                    .take(96)
                    .collect::<String>()
            ),
            Self::Export { table, format } => format!("{table} → {}", format.label()),
            Self::Import { table, path }
            | Self::MongoImport {
                collection: table,
                path,
            } => format!("{} → {table}", path.display()),
            Self::Backup => "当前数据库".into(),
            Self::Dictionary => "HTML + JSON".into(),
            Self::Model => "SVG + JSON".into(),
            Self::Dashboard => "全部页面 · HTML".into(),
            Self::Metrics => "CSV".into(),
            Self::Transfer { target, options } => format!(
                "{} 张表 → {} · {}表名{}",
                options.tables.len(),
                target.label,
                options.prefix,
                options.suffix
            ),
            Self::Generate { table, count, .. } => format!("{table} · {count} 行"),
            Self::Mask { table, copy, .. } => format!("{table} → {copy}"),
            Self::MongoExport { collection, .. } => format!("{collection} → JSONL"),
        }
    }
    pub fn validate(&self, kind: &Db) -> Result<()> {
        let table_name = |name: &str| ensure_name(name, "表或集合");
        match self {
            Self::Query { sql, format } => {
                ensure!(
                    !sql.trim().is_empty() && sql.len() <= 1024 * 1024,
                    "请输入 1 MiB 以内的一条查询"
                );
                check_query(kind, sql)?;
                ensure!(
                    !matches!(format, Format::Stream(StreamFormat::Sql)),
                    "请选择结果文件格式"
                );
            }
            Self::Export { table, format } => {
                table_name(table)?;
                ensure!(
                    !matches!(kind, Db::MongoDb | Db::Redis),
                    "文档或键请使用专用导出、备份或查询"
                );
                ensure!(
                    !matches!(format, Format::Stream(StreamFormat::Sql)),
                    "请选择数据文件格式"
                );
            }
            Self::Import { table, path } => {
                table_name(table)?;
                ensure!(super::relational(kind), "文件导入需要关系数据库");
                ensure!(path.is_absolute(), "请选择导入文件");
                crate::import::Format::path(path)?;
            }
            Self::Model => ensure!(super::relational(kind), "模型快照需要关系数据库"),
            Self::Dictionary => ensure!(*kind != Db::Redis, "键值数据库不支持数据字典"),
            Self::Transfer { options, target } => {
                options.validate()?;
                ensure!(
                    super::relational(kind) && super::relational(&target.kind),
                    "表传输需要关系数据库"
                );
                ensure!(
                    !options.delete,
                    "删除目标独有行需要在多表传输中手动预览并确认"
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
                    "请核对生成规则和行数"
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
                    "脱敏任务需要独立的新表"
                );
            }
            Self::MongoExport { collection, .. } | Self::MongoImport { collection, .. } => {
                ensure!(*kind == Db::MongoDb, "请连接 MongoDB");
                table_name(collection)?;
                if let Self::MongoImport { path, .. } = self {
                    ensure!(path.is_absolute(), "请选择文档文件");
                    mongo_format(path)?;
                }
            }
            _ => (),
        }
        Ok(())
    }
}

fn ensure_name(name: &str, label: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty() && !name.chars().any(char::is_control),
        "请填写有效的{label}名称"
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
        _ => bail!("请选择 JSON、JSONL 或 BSON 文件"),
    }
}

fn check_query(kind: &Db, sql: &str) -> Result<()> {
    let read = match kind {
        Db::Redis => {
            let commands = db::redis::parse_commands(sql)?;
            commands.len() == 1
                && !db::redis::is_write_command(&commands[0])
                && !db::redis::contains_credentials(sql)
        }
        Db::MongoDb => {
            let commands = db::mongodb::parse_commands(sql)?;
            commands.len() == 1
                && !db::mongodb::is_write_command(&commands[0])
                && commands[0].keys().next().is_some_and(|k| {
                    matches!(k.as_str(), "find" | "aggregate" | "count" | "distinct")
                })
        }
        _ => {
            let statements = db::sql_splitter::split_sql_with_kind(sql, Some(kind));
            statements.len() == 1
                && !db::sql_splitter::is_write_statement_with_kind(&statements[0], Some(kind))
                && !db::sql_splitter::is_unsafe_statement_with_kind(&statements[0], Some(kind))
        }
    };
    ensure!(read, "查询步骤只接受单条读取命令，请通过专用步骤配置写入");
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub source: Binding,
    pub action: Action,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub output: PathBuf,
    pub steps: Vec<Step>,
    pub schedule: Schedule,
    pub keep_going: bool,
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
        })
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.id.len() == 32 && self.id.bytes().all(|c| c.is_ascii_hexdigit()),
            "任务标识无效"
        );
        ensure_name(&self.name, "任务")?;
        ensure!(self.name.chars().count() <= 80, "任务名称最多 80 个字符");
        ensure!(self.output.is_absolute(), "请选择输出目录");
        ensure!(
            (1..=64).contains(&self.steps.len()),
            "每个任务需要 1 到 64 个步骤"
        );
        self.schedule.next(chrono::Local::now())?;
        for (i, step) in self.steps.iter().enumerate() {
            step.action
                .validate(&step.source.kind)
                .with_context(|| format!("第 {} 步", i + 1))?;
        }
        Ok(())
    }
    pub fn writes(&self) -> bool {
        self.steps.iter().any(|s| s.action.writes())
    }
    pub fn review(&self, configs: &[ConnectionConfig]) -> Result<()> {
        self.validate()?;
        ensure!(self.output.is_dir(), "输出目录不存在或无法访问");
        for step in &self.steps {
            let from = step.source.resolve(configs)?;
            let writer = if let Action::Transfer { target, .. } = &step.action {
                target.resolve(configs)?
            } else {
                from
            };
            ensure!(
                !step.action.writes() || !writer.read_only,
                "{} 为只读连接",
                writer.name
            );
            if let Action::Import { path, .. } | Action::MongoImport { path, .. } = &step.action {
                ensure!(path.is_file(), "导入文件不存在 · {}", path.display());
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
        bail!("没有可用的看板")
    }
}

pub fn library() -> Result<Library> {
    Library::local("jobs.json")
}
#[cfg(test)]
mod tests;

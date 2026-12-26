//! The commands that the agent may run. MongoDB has no session that refuses writes, so everything
//! that is not listed here is refused: commands, their fields and the stages of an aggregation.
//!
//! JavaScript can stand almost anywhere in a filter, a projection or a stage, so the whole command
//! is searched for it. `docs/research/spike-nosql-reading.md` has what the server does.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    sync::Arc,
    time::Instant,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::TryStreamExt;
use mongodb::{
    bson::{Bson, Document, doc},
    error::ErrorKind,
};

use super::driver::{MongoDriver, parse_commands};
use crate::{
    db::{Column, QueryResultSet, value::DbValue},
    engine::ReadCommands,
    i18n::{tf, tr},
};

/// The fields that each command can have. The first one names the collection.
const COMMANDS: [(&str, &[&str]); 4] = [
    (
        "find",
        &[
            "filter",
            "sort",
            "projection",
            "hint",
            "skip",
            "limit",
            "batchSize",
            "collation",
            "let",
            "min",
            "max",
        ],
    ),
    (
        "aggregate",
        &["pipeline", "cursor", "hint", "collation", "let"],
    ),
    ("count", &["query", "limit", "skip", "hint", "collation"]),
    ("distinct", &["key", "query", "hint", "collation"]),
];
/// `$out` and `$merge` write. The others that are missing read the state of the server.
const STAGES: [&str; 26] = [
    "$addFields",
    "$bucket",
    "$bucketAuto",
    "$count",
    "$densify",
    "$facet",
    "$fill",
    "$geoNear",
    "$graphLookup",
    "$group",
    "$limit",
    "$lookup",
    "$match",
    "$project",
    "$redact",
    "$replaceRoot",
    "$replaceWith",
    "$sample",
    "$set",
    "$setWindowFields",
    "$skip",
    "$sort",
    "$sortByCount",
    "$unionWith",
    "$unset",
    "$unwind",
];
const SCRIPTS: [&str; 3] = ["$where", "$function", "$accumulator"];
/// How many documents show which fields there are.
const SAMPLE: i64 = 100;
/// The sample ends when its documents together have more bytes.
const MAX_SAMPLE: usize = 16 * 1024 * 1024;
const MAX_FIELDS: usize = 200;
const MAX_DEPTH: usize = 5;

pub(super) struct Reading;

impl ReadCommands for Reading {
    fn check(&self, script: &str) -> Result<String> {
        let command = one(script)?;
        Ok(serde_json::to_string(
            &Bson::Document(command).into_relaxed_extjson(),
        )?)
    }

    fn guide(&self) -> &'static str {
        tr(
            "可用的命令：find、aggregate、count 和 distinct，写成 mongosh 语法或 JSON 命令，例如 \
             db.orders.find({status: 'paid'}, {total: 1}).sort({_id: -1}).limit(20)。_id 是 24 \
             位十六进制文字时，用 ObjectId('…') 查询。结果中缺少的字段和空值都显示为 null，用 \
             {$exists: false} 区分。不能使用 \
             $out、$merge、服务器端脚本（$where、$function、$accumulator）、其他数据库和 system. \
             开头的集合。",
        )
    }
}

/// Reads the one command in the script, if it is allowed.
fn one(script: &str) -> Result<Document> {
    let mut commands = parse_commands(script)?;
    let command = commands.pop().context(tr("请写一条 MongoDB 命令"))?;
    ensure!(commands.is_empty(), tr("每次只能执行一条命令"));
    allow(&command)?;
    Ok(command)
}

fn allow(command: &Document) -> Result<()> {
    let (name, target) = command.iter().next().context(tr("MongoDB 命令为空"))?;
    let known = COMMANDS.iter().find(|(known, _)| known == name);
    let Some((_, fields)) = known else {
        bail!(tf!(
            "不能执行 {name}：它不在 Agent 可用的读取命令中",
            "Cannot run {name}: it is not one of the reading commands that the agent can use"
        ));
    };
    collection(target)?;
    for (field, value) in command.iter().skip(1) {
        ensure!(
            fields.contains(&field.as_str()),
            tf!(
                "{name} 不能使用 {field}",
                "{name} cannot be used with {field}"
            )
        );
        without_script(field, value)?;
    }
    if name == "aggregate" {
        let stages = command.get("pipeline").and_then(Bson::as_array);
        pipeline(stages.context(tr("aggregate 需要 pipeline 数组"))?)?;
    }
    Ok(())
}

/// The accounts, the profile and stored functions are in collections with this prefix.
fn collection(name: &Bson) -> Result<()> {
    ensure!(
        name.as_str()
            .is_some_and(|name| !name.is_empty() && !name.starts_with("system.")),
        tr("请指定当前数据库中的一个集合，不能是 system. 开头的集合")
    );
    Ok(())
}

fn without_script(key: &str, value: &Bson) -> Result<()> {
    ensure!(
        !SCRIPTS.contains(&key),
        tf!(
            "不能使用 {key}，因为它会在服务器上运行脚本",
            "{key} cannot be used, because it runs a script on the server"
        )
    );
    match value {
        Bson::Document(inner) => inner
            .iter()
            .try_for_each(|(key, value)| without_script(key, value)),
        Bson::Array(values) => values
            .iter()
            .try_for_each(|value| without_script("", value)),
        Bson::JavaScriptCode(_) | Bson::JavaScriptCodeWithScope(_) => {
            bail!(tr("不能发送 JavaScript"))
        }
        _ => Ok(()),
    }
}

fn pipeline(stages: &[Bson]) -> Result<()> {
    for stage in stages {
        let stage = stage.as_document().filter(|stage| stage.len() == 1);
        let (name, value) = stage
            .and_then(|stage| stage.iter().next())
            .context(tr("每个聚合阶段需要正好一个名称"))?;
        ensure!(
            STAGES.contains(&name.as_str()),
            tf!(
                "不能使用 {name}：它不在 Agent 可用的聚合阶段中",
                "{name} cannot be used: it is not one of the stages that the agent can use"
            )
        );
        match name.as_str() {
            "$lookup" | "$graphLookup" => {
                let value = value.as_document().context(tr("聚合阶段需要一个文档"))?;
                // Without `from`, a lookup can only use documents that it makes itself.
                collection(value.get("from").unwrap_or(&Bson::Null))?;
                nested(value)?;
            }
            "$unionWith" => match value.as_document() {
                Some(value) => {
                    // Some servers also accept the name of another database here.
                    let is_known = |field: &String| matches!(field.as_str(), "coll" | "pipeline");
                    ensure!(
                        value.keys().all(is_known),
                        tr("$unionWith 只能使用 coll 和 pipeline")
                    );
                    collection(value.get("coll").unwrap_or(&Bson::Null))?;
                    nested(value)?;
                }
                None => collection(value)?,
            },
            "$facet" => {
                let value = value.as_document().context(tr("聚合阶段需要一个文档"))?;
                for stages in value.values() {
                    pipeline(stages.as_array().context(tr("聚合阶段需要一个数组"))?)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn nested(value: &Document) -> Result<()> {
    match value.get("pipeline") {
        Some(stages) => pipeline(stages.as_array().context(tr("聚合阶段需要一个数组"))?),
        None => Ok(()),
    }
}

/// Limits the reply, whatever the command asks for.
fn limited(mut command: Document, limit: usize) -> Result<Document> {
    // One more shows that there are more.
    let most = i64::try_from(limit)?.saturating_add(1);
    match command.keys().next().map(String::as_str) {
        Some("find") => {
            let own = match command.get("limit") {
                Some(Bson::Int32(own)) => i64::from(*own),
                Some(Bson::Int64(own)) => *own,
                Some(_) => bail!(tr("limit 需要整数")),
                None => 0,
            };
            let own = i64::try_from(own.unsigned_abs()).unwrap_or(most);
            command.insert("limit", if own == 0 { most } else { own.min(most) });
            command.remove("batchSize");
            // A sort that needs the disk of the server is too large for an agent.
            command.insert("allowDiskUse", false);
        }
        Some("aggregate") => {
            let stages = command.get_array_mut("pipeline")?;
            stages.push(doc! {"$limit": most}.into());
            command.insert("cursor", doc! {"batchSize": most});
            command.insert("allowDiskUse", false);
        }
        _ => {}
    }
    Ok(command)
}

/// The kinds of values at a path, and in how many documents it is.
#[derive(Default)]
struct Field {
    kinds: BTreeSet<String>,
    count: usize,
}

fn collect(prefix: &str, document: &Document, depth: usize, fields: &mut BTreeMap<String, Field>) {
    for (name, value) in document {
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        if fields.len() >= MAX_FIELDS && !fields.contains_key(&path) {
            continue;
        }
        let field = fields.entry(path.clone()).or_default();
        field.kinds.insert(format!("{:?}", value.element_type()));
        field.count += 1;
        if depth >= MAX_DEPTH {
            continue;
        }
        match value {
            Bson::Document(inner) => collect(&path, inner, depth + 1, fields),
            // The first document of an array stands for the others.
            Bson::Array(values) => {
                if let Some(inner) = values.iter().find_map(Bson::as_document) {
                    collect(&format!("{path}[]"), inner, depth + 1, fields);
                }
            }
            _ => {}
        }
    }
}

impl MongoDriver {
    /// Runs one command from the list and returns its first rows and whether there are more.
    pub(super) async fn read_command(
        &self,
        script: &str,
        limit: usize,
    ) -> Result<(QueryResultSet, bool)> {
        let mut commands = parse_commands(script)?;
        let is_plan = commands.len() == 1 && commands[0].contains_key("explain");
        let mut command = if is_plan {
            let plan = commands.remove(0);
            ensure!(
                plan.len() == 2 && plan.get_str("verbosity") == Ok("queryPlanner"),
                tr("只能读取不执行命令的计划")
            );
            allow(plan.get_document("explain")?)?;
            plan
        } else {
            limited(one(script)?, limit)?
        };
        command.insert("maxTimeMS", self.time_limit());
        let distinct = command.get_str("distinct").is_ok();
        let started = Instant::now();
        let log = serde_json::to_string(&command).unwrap_or_default();
        let result = self
            .run_document(self.database(), command, &log, started, self.preference())
            .await;
        // While the server chooses a plan, it can already try documents, and its message has values
        // from them. A plan is allowed without the permission to read values.
        let result = if is_plan {
            result.map_err(|error| without_values(&error))
        } else {
            result
        };
        self.log(
            &log,
            started,
            result.as_ref().map_or(0, |set| set.rows.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        let set = result?;
        let mut set = if distinct { values(set) } else { set };
        let more = set.rows.len() > limit;
        if more {
            set.rows = Arc::new(set.rows.iter().take(limit).cloned().collect());
        }
        Ok((set, more))
    }

    /// The fields of a collection as a sample shows them, and its indexes. No values.
    pub(super) async fn collection_facts(
        &self,
        database: &str,
        name: &str,
    ) -> Result<Option<String>> {
        collection(&Bson::from(name))?;
        let known = self.collection_catalog(database).await?;
        let Some(entry) = known.iter().find(|entry| entry.get_str("name") == Ok(name)) else {
            return Ok(None);
        };
        let is_view = entry.get_str("type") == Ok("view");
        let found = self.db(database).collection::<Document>(name);
        let wait = std::time::Duration::from_millis(self.time_limit().unsigned_abs());
        let mut sample = found
            .find(doc! {})
            .limit(SAMPLE)
            .batch_size(10)
            .max_time(wait)
            .await?;
        let mut fields = BTreeMap::new();
        let (mut count, mut bytes) = (0, 0);
        while let Some(document) = sample.try_next().await? {
            collect("", &document, 1, &mut fields);
            count += 1;
            bytes += mongodb::bson::to_vec(&document)?.len();
            if bytes > MAX_SAMPLE {
                break;
            }
        }
        let mut text = if is_view {
            tr("视图").to_owned()
        } else {
            let count = found.estimated_document_count().max_time(wait).await?;
            tf!(
                "集合，约 {count} 个文档",
                "collection, about {count} documents"
            )
        };
        let _ = write!(
            text,
            "{}",
            tf!(
                "。以下字段来自 {} 个文档的抽样，最多 {MAX_DEPTH} 层，其他文档可能不同：",
                ". These fields are from a sample of {} documents, up to {MAX_DEPTH} levels deep. \
                 Others can differ:",
                count
            )
        );
        for (path, field) in &fields {
            let kinds = field.kinds.iter().map(String::as_str).collect::<Vec<_>>();
            let path = serde_json::to_string(path)?;
            let _ = write!(text, "\n  {path} · {} · {}", kinds.join(" | "), field.count);
        }
        if fields.len() >= MAX_FIELDS {
            text.push_str(tr("\n  （字段过多，其余未列出）"));
        }
        if !is_view {
            let mut indexes = found.list_indexes().await?;
            while let Some(index) = indexes.try_next().await? {
                let is_unique = index
                    .options
                    .and_then(|options| options.unique)
                    .unwrap_or_default();
                let keys = serde_json::to_string(&index.keys)?;
                let unique = if is_unique { tr(" · 唯一") } else { "" };
                let _ = write!(text, "\n  {} {keys}{unique}", tr("索引"));
            }
        }
        Ok(Some(text))
    }
}

/// The error of a plan with its name only.
fn without_values(error: &anyhow::Error) -> anyhow::Error {
    let name = error.chain().find_map(|cause| {
        let cause = cause.downcast_ref::<mongodb::error::Error>()?;
        match cause.kind.as_ref() {
            ErrorKind::Command(command) => Some(command.code_name.clone()),
            _ => None,
        }
    });
    let name = name.unwrap_or_else(|| tr("未知错误").to_owned());
    anyhow!(tf!(
        "无法读取执行计划：{name}（详细信息可能含有数据，因此没有列出）",
        "The plan cannot be read: {name} (the details can hold data and are left out)"
    ))
}

/// `distinct` returns one document with a list. As rows it can be cut and drawn.
fn values(set: QueryResultSet) -> QueryResultSet {
    let index = set
        .columns
        .iter()
        .position(|column| column.name == "values");
    let list = index
        .and_then(|index| set.rows.first()?.get(index))
        .and_then(|value| match value {
            DbValue::Json(text) => serde_json::from_str::<Vec<serde_json::Value>>(text).ok(),
            _ => None,
        });
    let Some(list) = list else {
        return set;
    };
    let rows = list.into_iter().map(|value| {
        vec![match value {
            serde_json::Value::Null => DbValue::Null,
            serde_json::Value::Bool(value) => DbValue::Bool(value),
            serde_json::Value::String(text) => DbValue::Text(text),
            value => match (value.as_i64(), value.as_f64()) {
                (Some(number), _) => DbValue::Int(number),
                (None, Some(number)) => DbValue::Float(number),
                (None, None) => DbValue::Json(value.to_string()),
            },
        }]
    });
    let rows = rows.collect::<Vec<_>>();
    QueryResultSet {
        columns: vec![Column {
            name: "value".into(),
        }],
        affected_rows: rows.len() as u64,
        rows: Arc::new(rows),
    }
}

#[cfg(test)]
mod tests;

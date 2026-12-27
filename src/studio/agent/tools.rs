//! What the model can ask for, and what it gets back.
use std::fmt::Write as _;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{
    change::{Change, turns_text},
    chart::{self, Chart, Drawing},
    permission::Operation,
    session::Open,
};
use crate::{
    ai::{Call, Tool},
    config::connection::DatabaseKind,
    db::{
        Entries, Facts, QueryResultSet, Rest,
        explain::{explain_sql, render_plan},
        reading::read_statement,
        schema::TableSchema,
        value::DbValue,
    },
    engine::{CommandLanguage, DataModel},
    i18n::{tf, tr},
};

pub(super) const MAX_TABLES: usize = 10;
/// The only tool that changes something.
pub(super) const WRITE: &str = "run_write";
const MAX_NAMES: usize = 500;
const MAX_COLUMNS: usize = 200;
const MAX_COMMENT: usize = 200;
/// The longest name that a tool accepts, in bytes.
const MAX_NAME: usize = 512;
const MAX_ROWS: usize = 50;
/// The longest value of a row, in characters.
const MAX_CELL: usize = 200;
/// A value or a part of a document is often the whole result.
const MAX_VALUE: usize = 2_000;
/// The longest plan, in rows.
const MAX_PLAN: usize = 2_000;
/// The longest explanation of a write, in characters.
const MAX_PURPOSE: usize = 300;
const MAX_SQL: usize = 32 * 1024;
/// The longest result, in characters.
const MAX_RESULT: usize = 12_000;

/// A call with checked arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Request {
    Databases,
    Tables {
        filter: String,
    },
    Describe {
        /// Another schema than the one of the conversation. Only the user can name one.
        schema: Option<String>,
        tables: Vec<String>,
    },
    Explain {
        sql: String,
    },
    Query {
        sql: String,
        drawing: Option<Drawing>,
    },
    Write {
        change: Change,
        purpose: String,
    },
}

/// What the model gets for a call, and how many rows were read.
pub(super) struct Found {
    pub text: String,
    pub rows: u64,
    /// What the user sees of it.
    pub chart: Option<Chart>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Nothing {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    #[serde(default, alias = "pattern")]
    filter: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tables {
    #[serde(alias = "keys", alias = "collections")]
    tables: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sql {
    #[serde(alias = "command")]
    sql: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reading {
    #[serde(alias = "command")]
    sql: String,
    #[serde(default)]
    chart: Option<Drawing>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Writing {
    sql: String,
    purpose: String,
}

/// The tools for a database. They stay the same for a whole conversation.
pub(super) fn offered(kind: &DatabaseKind) -> Vec<Tool> {
    let schema = |properties: Value, required: Value| {
        json!({
            "type": "object", "properties": properties, "required": required,
            "additionalProperties": false,
        })
    };
    match kind.info().model {
        DataModel::Relational | DataModel::Analytical | DataModel::Bridge => {}
        DataModel::KeyValue => return offered_keys(kind, &schema),
        DataModel::Document => return offered_collections(kind, &schema),
    }
    let mut tools = vec![
        Tool {
            name: "list_databases".into(),
            description: tr("列出此连接上的数据库。只能查看当前数据库中的表。").into(),
            arguments: schema(json!({}), json!([])),
        },
        Tool {
            name: "list_tables".into(),
            description: tr("列出当前数据库中的表和视图。filter 只保留名称包含该文字的对象。")
                .into(),
            arguments: schema(json!({"filter": {"type": "string"}}), json!([])),
        },
        Tool {
            name: "describe_tables".into(),
            description: tr("读取表的列、类型、主键、外键、索引和注释。每次最多 10 张表。").into(),
            arguments: schema(
                json!({"tables": {"type": "array", "items": {"type": "string"}}}),
                json!(["tables"]),
            ),
        },
    ];
    if kind.engine().explain().is_some() {
        tools.push(Tool {
            name: "explain_query".into(),
            description: tr("读取一条 SQL 语句的执行计划。不会执行该语句。").into(),
            arguments: schema(json!({"sql": {"type": "string"}}), json!(["sql"])),
        });
    }
    // It stays here at every level, because the tools of a conversation never change.
    if kind.engine().read_only() {
        let description = tr("运行一条只读查询，返回前 50 \
                              行。需要“只读”或更高权限。数据库会拒绝写入。请先查看表结构，\
                              并尽量在 SQL 中汇总，不要读取明细。适合用图表示结果时，用 chart \
                              让应用根据结果为用户画图：x、y、series 是结果中的列名，每个 x（和 \
                              series）只能有一行，y 是数值。");
        tools.push(Tool {
            name: "run_query".into(),
            description: description.into(),
            arguments: schema(
                json!({"sql": {"type": "string"}, "chart": chart::schema()}),
                json!(["sql"]),
            ),
        });
    }
    if kind.engine().writes().is_some() {
        let description = tr(
            "执行一条修改数据或结构的语句。需要“读写”权限，用户每次都会确认。purpose \
             用一句话向用户说明要改什么、为什么。结果是实际影响的行数，不返回数据行。不接受账号、\
             权限、设置和事务语句。",
        );
        tools.push(Tool {
            name: WRITE.into(),
            description: description.into(),
            arguments: schema(
                json!({"sql": {"type": "string"}, "purpose": {"type": "string"}}),
                json!(["sql", "purpose"]),
            ),
        });
    }
    tools
}

const DATABASES: &str = "列出此连接上的数据库。只能查看当前数据库中的内容。";

/// The tools for an engine that keeps values under keys.
fn offered_keys(kind: &DatabaseKind, schema: &dyn Fn(Value, Value) -> Value) -> Vec<Tool> {
    let mut tools = vec![
        Tool {
            name: "list_databases".into(),
            description: tr(DATABASES).into(),
            arguments: schema(json!({}), json!([])),
        },
        Tool {
            name: "list_keys".into(),
            description: tr(
                "按名称查找键。pattern 是名称的一部分，或带 * 和 ? 的模式，例如 \
                 user:*:cart。键很多时只检查其中一部分，并说明检查了多少。",
            )
            .into(),
            arguments: schema(json!({"pattern": {"type": "string"}}), json!([])),
        },
        Tool {
            name: "describe_keys".into(),
            description: tr(
                "查看键的类型、元素数量、过期时间和占用内存，不读取内容。每次最多 10 个键。",
            )
            .into(),
            arguments: schema(
                json!({"keys": {"type": "array", "items": {"type": "string"}}}),
                json!(["keys"]),
            ),
        },
    ];
    let reading = kind.commands().and_then(CommandLanguage::reading);
    tools.extend(reading.map(|reading| Tool {
        name: "run_command".into(),
        description: tf!(
            "执行一条读取命令，返回前 50 行。需要“只读”权限。先用 describe_keys \
             查看键的类型和大小。{}",
            "Runs one command that reads and returns the first 50 rows. It needs the permission \
             “Read-only”. Look at the type and the size of a key with describe_keys first. {}",
            reading.guide()
        ),
        arguments: schema(json!({"command": {"type": "string"}}), json!(["command"])),
    }));
    tools
}

/// The tools for an engine that keeps documents in collections.
fn offered_collections(kind: &DatabaseKind, schema: &dyn Fn(Value, Value) -> Value) -> Vec<Tool> {
    let mut tools = vec![
        Tool {
            name: "list_databases".into(),
            description: tr(DATABASES).into(),
            arguments: schema(json!({}), json!([])),
        },
        Tool {
            name: "list_collections".into(),
            description: tr("列出当前数据库中的集合和视图。filter 只保留名称包含该文字的对象。")
                .into(),
            arguments: schema(json!({"filter": {"type": "string"}}), json!([])),
        },
        Tool {
            name: "describe_collections".into(),
            description: tr("读取集合的字段、类型、索引和文档数量。字段来自 100 \
                             个文档的抽样，不返回值。每次最多 10 个集合。")
            .into(),
            arguments: schema(
                json!({"collections": {"type": "array", "items": {"type": "string"}}}),
                json!(["collections"]),
            ),
        },
    ];
    let command = json!({"command": {"type": "string"}});
    if kind.engine().explain().is_some() {
        tools.push(Tool {
            name: "explain_query".into(),
            description: tr("读取一条 find 或 aggregate 命令的执行计划。不会执行该命令。").into(),
            arguments: schema(command, json!(["command"])),
        });
    }
    let reading = kind.commands().and_then(CommandLanguage::reading);
    tools.extend(reading.map(|reading| Tool {
        name: "run_query".into(),
        description: tf!(
            "执行一条读取命令，返回前 50 \
             个文档。需要“只读”权限。请先查看集合的字段，用投影只取需要的字段，并尽量用 aggregate \
             汇总。适合用图表示结果时，用 chart 让应用根据结果画图：x、y、series \
             是结果中的字段名，每个 x（和 series）只能有一行，y 是数值。{}",
            "Runs one command that reads and returns the first 50 documents. It needs the \
             permission “Read-only”. Look at the fields of the collection first, ask only for the \
             fields that you need, and aggregate where possible. If a chart suits the result, use \
             chart to let the app draw it: x, y and series are fields of the result, each x (with \
             its series) can have only one row, and y is a number. {}",
            reading.guide()
        ),
        arguments: schema(
            json!({"command": {"type": "string"}, "chart": chart::schema()}),
            json!(["command"]),
        ),
    }));
    tools
}

/// Checks a query before anyone is asked about it. The database or the driver checks it again.
fn readable(kind: &DatabaseKind, text: &str) -> Result<String> {
    match kind.commands() {
        None => read_statement(kind, text),
        Some(commands) => commands
            .reading()
            .context(tr("尚未验证这种数据库能阻止写入，只能查看结构"))?
            .check(text),
    }
}

impl Request {
    /// Reads a call. The error is a result for the model.
    pub(super) fn read(call: &Call, kind: &DatabaseKind) -> Result<Self> {
        ensure!(
            offered(kind).iter().any(|tool| tool.name == call.name),
            tr("没有这个工具")
        );
        let arguments = call.object().context(tr("参数不是有效的 JSON 对象"))?;
        match call.name.as_str() {
            "list_databases" => arguments_of::<Nothing>(arguments).map(|_| Self::Databases),
            "list_tables" | "list_keys" | "list_collections" => {
                let filter = arguments_of::<Filter>(arguments)?
                    .filter
                    .unwrap_or_default();
                ensure!(filter.len() <= MAX_NAME, tr("参数过长"));
                Ok(Self::Tables { filter })
            }
            "describe_tables" | "describe_keys" | "describe_collections" => {
                let tables = arguments_of::<Tables>(arguments)?.tables;
                ensure!(
                    (1..=MAX_TABLES).contains(&tables.len()),
                    tr("每次请查看 1 到 10 张表")
                );
                ensure!(
                    tables
                        .iter()
                        .all(|name| !name.is_empty() && name.len() <= MAX_NAME),
                    tr("表名为空或过长")
                );
                Ok(Self::Describe {
                    schema: None,
                    tables,
                })
            }
            "run_query" | "run_command" => {
                let Reading { sql, chart } = arguments_of(arguments)?;
                ensure!(sql.len() <= MAX_SQL, tr("SQL 过长"));
                if let Some(drawing) = &chart {
                    drawing.validate()?;
                }
                Ok(Self::Query {
                    sql: readable(kind, &sql)?,
                    drawing: chart,
                })
            }
            WRITE => {
                let Writing { sql, purpose } = arguments_of(arguments)?;
                ensure!(sql.len() <= MAX_SQL, tr("SQL 过长"));
                let purpose = purpose.replace(|c: char| c.is_control() || turns_text(c), " ");
                Ok(Self::Write {
                    change: Change::read(kind, &sql)?,
                    purpose: shorten(purpose.trim(), MAX_PURPOSE),
                })
            }
            _ => {
                let sql = arguments_of::<Sql>(arguments)?.sql;
                ensure!(sql.len() <= MAX_SQL, tr("SQL 过长"));
                // Refuses more than one statement and anything that could write.
                explain_sql(kind, &sql, false)?;
                if !kind.is_sql() {
                    readable(kind, &sql)?;
                }
                Ok(Self::Explain { sql })
            }
        }
    }

    pub(super) fn operation(&self) -> Operation {
        match self {
            Self::Databases | Self::Tables { .. } | Self::Describe { .. } => Operation::Structure,
            Self::Explain { .. } => Operation::Plan,
            Self::Query { .. } => Operation::Query,
            Self::Write { .. } => Operation::Write,
        }
    }

    /// What the user reads about the step.
    pub(super) fn title(&self, model: DataModel) -> String {
        match self {
            Self::Databases => tr("列出数据库").into(),
            Self::Tables { filter } if filter.is_empty() => match model {
                DataModel::KeyValue => tr("列出键"),
                DataModel::Document => tr("列出集合"),
                DataModel::Relational | DataModel::Analytical | DataModel::Bridge => {
                    tr("列出表和视图")
                }
            }
            .into(),
            Self::Tables { filter } => match model {
                DataModel::KeyValue => tf!("查找键“{filter}”", "Find keys “{filter}”"),
                DataModel::Document => tf!(
                    "查找名称包含“{filter}”的集合",
                    "Find collections named like “{filter}”"
                ),
                DataModel::Relational | DataModel::Analytical | DataModel::Bridge => tf!(
                    "查找名称包含“{filter}”的表",
                    "Find tables named like “{filter}”"
                ),
            },
            Self::Describe {
                schema: Some(schema),
                tables,
            } => tf!(
                "读取架构 {schema} 的结构：{}",
                "Read structure in the schema {schema}: {}",
                tables.join(", ")
            ),
            Self::Describe { tables, .. } if model == DataModel::KeyValue => {
                tf!("查看键：{}", "Look at the keys {}", tables.join(", "))
            }
            Self::Describe { tables, .. } => tf!(
                "读取结构：{}",
                "Read the structure of {}",
                tables.join(", ")
            ),
            Self::Explain { .. } => tr("读取执行计划，不执行语句").into(),
            Self::Query { sql, .. } => tf!("查询：{}", "Query: {}", first_words(sql)),
            Self::Write { change, .. } => tf!("写入：{}", "Write: {}", first_words(&change.sql)),
        }
    }

    pub(super) fn sql(&self) -> Option<&str> {
        match self {
            Self::Explain { sql } | Self::Query { sql, .. } => Some(sql),
            Self::Write { change, .. } => Some(&change.sql),
            Self::Databases | Self::Tables { .. } | Self::Describe { .. } => None,
        }
    }

    /// Reads from the database and writes the result for the model.
    pub(super) async fn run(&self, open: &Open, kind: &DatabaseKind) -> Result<Found> {
        let text = match self {
            Self::Databases => databases(open).await?,
            Self::Tables { filter } => tables(open, filter).await?,
            Self::Describe { schema, tables } => describe(open, schema.as_deref(), tables).await?,
            // It needs a confirmation of its own, which only `Run::write` asks for.
            Self::Write { .. } => anyhow::bail!(tr("没有这个工具")),
            Self::Query { sql, drawing } => {
                // The chart stays on this computer, so it can show more than the model gets.
                let limit = drawing.as_ref().map_or(MAX_ROWS, |_| chart::MAX_ROWS);
                let (set, rest) = open.driver.read_for_agent(sql, limit).await?;
                let more = rest != Rest::Nothing;
                let cell = if kind.is_sql() { MAX_CELL } else { MAX_VALUE };
                let mut text = rows(&set, rest, cell);
                let chart = match drawing.as_ref().map(|drawing| drawing.draw(&set, more)) {
                    None => None,
                    Some(Ok(chart)) => {
                        text.push('\n');
                        text.push_str(tr("（已向用户显示图表）"));
                        Some(chart)
                    }
                    Some(Err(error)) => {
                        let error = shorten(&crate::error_text::error_text(&error), 500);
                        text.push_str(&tf!(
                            "\n（查询已执行，但没有画出图表：{error}）",
                            "\n(The query ran, but there is no chart: {error})"
                        ));
                        None
                    }
                };
                return Ok(Found {
                    text,
                    rows: u64::try_from(set.rows.len())?,
                    chart,
                });
            }
            Self::Explain { sql } => {
                // A function can run while a plan is made, so this also has to be unable to write.
                let results = if kind.engine().read_only() {
                    let command = explain_sql(kind, sql, false)?;
                    vec![open.driver.read_only_query(&command, MAX_PLAN).await?.0]
                } else {
                    open.driver.explain_query(kind, sql, false).await?
                };
                render_plan(kind, &results).context(tr("数据库没有返回可读取的执行计划"))?
            }
        };
        Ok(Found {
            text: shorten(&text, MAX_RESULT),
            rows: 0,
            chart: None,
        })
    }
}

/// The arguments of a tool. The message of the parser names the field that is wrong.
fn arguments_of<T: serde::de::DeserializeOwned>(arguments: Map<String, Value>) -> Result<T> {
    serde_json::from_value(Value::Object(arguments)).context(tr("参数不符合工具的说明"))
}

/// The start of a statement on one line, for a title.
fn first_words(sql: &str) -> String {
    const MAX_TITLE: usize = 80;
    let mut line = String::new();
    for word in sql.split_whitespace() {
        if line.chars().count() + word.chars().count() > MAX_TITLE {
            line.push('…');
            break;
        }
        line.push_str(if line.is_empty() { "" } else { " " });
        line.push_str(word);
    }
    line
}

/// Cuts a long text and says so, because the model must not take a part for the whole.
pub(super) fn shorten(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!(
            "{}\n{}",
            text.get(..end).unwrap_or_default(),
            tr("（内容过长，其余部分已省略）")
        ),
        None => text.to_owned(),
    }
}

/// The rows as JSON, one on each line. It always says whether there are more, because a part of a
/// result leads to wrong answers when it is taken for the whole.
fn rows(set: &QueryResultSet, rest: Rest, longest: usize) -> String {
    let names = set.columns.iter().map(|column| json!(column.name));
    let mut text = tf!("列：{}", "Columns: {}", Value::Array(names.collect()));
    let mut length = text.chars().count();
    let mut shown = 0;
    for row in set.rows.iter().take(MAX_ROWS) {
        let line = Value::Array(row.iter().map(|value| cell(value, longest)).collect()).to_string();
        length += line.chars().count() + 1;
        if length > MAX_RESULT {
            break;
        }
        text.push('\n');
        text.push_str(&line);
        shown += 1;
    }
    text.push('\n');
    text.push_str(&if rest == Rest::Unknown && shown == set.rows.len() {
        tf!(
            "（找到 {shown} 行，但没有查完，不能确定是否还有）",
            "(Found {shown} rows, but not everything was searched. There can be more.)"
        )
    } else if rest != Rest::Nothing || shown < set.rows.len() {
        tf!(
            "（只有前 {shown} 行，还有更多行没有返回）",
            "(Only the first {shown} rows. There are more that were not returned.)"
        )
    } else {
        tf!("（共 {shown} 行）", "({shown} rows in total)")
    });
    text
}

fn cell(value: &DbValue, longest: usize) -> Value {
    let text = match value {
        DbValue::Null => return Value::Null,
        DbValue::Bool(value) => return json!(value),
        DbValue::Int(value) => return json!(value),
        DbValue::Float(value) if value.is_finite() => return json!(value),
        DbValue::Bytes(bytes) => {
            return json!(tf!("（二进制，{} 字节）", "({} bytes)", bytes.len()));
        }
        DbValue::Float(_) | DbValue::Text(_) | DbValue::Json(_) | DbValue::DateTime(_) => {
            value.display()
        }
    };
    match text.char_indices().nth(longest) {
        Some((end, _)) => json!(format!("{}…", text.get(..end).unwrap_or_default())),
        None => json!(text),
    }
}

/// Names are data that anyone with rights on the database can choose. As JSON strings they cannot
/// start a new line, so they cannot look like something else than a name.
fn quoted(name: &str) -> String {
    json!(name).to_string()
}

fn names(names: &[String]) -> String {
    let mut text = names
        .iter()
        .take(MAX_NAMES)
        .map(|name| quoted(name))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(more) = names.len().checked_sub(MAX_NAMES).filter(|more| *more > 0) {
        text.push_str(&tf!(
            "\n（还有 {more} 个未列出，请用 filter 缩小范围）",
            "\n({more} more are not listed. Use filter to narrow the list.)"
        ));
    }
    text
}

async fn databases(open: &Open) -> Result<String> {
    let all = open.driver.list_databases().await?;
    let current = quoted(&open.namespace);
    Ok(tf!(
        "当前：{current}\n数据库（{}）：\n{}",
        "Current: {current}\nDatabases ({}):\n{}",
        all.len(),
        names(&all)
    ))
}

fn entries(found: &Entries) -> String {
    let (count, total) = (found.names.len(), found.total);
    let mut text = tf!(
        "找到 {count} 个，数据库中共有 {total} 个键：\n{}",
        "Found {count}. The database has {total} keys:\n{}",
        names(&found.names)
    );
    if !found.is_whole {
        text.push_str(tr(
            "\n（键太多，只检查了一部分，可能还有符合条件的键。请缩小模式的范围）"
        ));
    }
    if found.unreadable > 0 {
        text.push_str(&tf!(
            "\n（还有 {} 个键的名称不是文本，没有列出）",
            "\n(The names of {} more keys are not text and are not listed)",
            found.unreadable
        ));
    }
    text
}

async fn tables(open: &Open, asked: &str) -> Result<String> {
    let filter = asked.to_lowercase();
    let mut text = String::new();
    if let Some(found) = open.driver.find_entries(asked).await? {
        return Ok(entries(&found));
    }
    let tables = open.driver.list_tables(&open.namespace).await?;
    let views = open.driver.list_views(&open.namespace).await?;
    let tables = tables
        .into_iter()
        .filter(|name| !views.contains(name))
        .collect::<Vec<_>>();
    for (title, all) in [(tr("表"), tables), (tr("视图"), views)] {
        let found = all
            .into_iter()
            .filter(|name| name.to_lowercase().contains(&filter))
            .collect::<Vec<_>>();
        if !found.is_empty() {
            let _ = writeln!(text, "{title} ({}):\n{}", found.len(), names(&found));
        }
    }
    if text.is_empty() {
        text.push_str(tr("没有符合条件的表或视图"));
        text.push('\n');
    }
    // Without this, a model takes a table of another schema for one that does not exist. If the
    // schemas cannot be read, the list is still worth having.
    let schemas = open.driver.list_schemas().await.unwrap_or_default();
    if schemas.iter().any(|schema| *schema != open.namespace) {
        text.push_str(&tf!(
            "（只列出了架构 {} \
             中的对象。此数据库还有其他架构，其中的表没有列出，需要时用“架构.表”查询）",
            "(Only objects of the schema {} are listed. This database has other schemas, whose \
             tables are not listed. Query them as schema.table if you need them.)",
            quoted(&open.namespace)
        ));
    }
    Ok(text)
}

async fn describe(open: &Open, schema: Option<&str>, tables: &[String]) -> Result<String> {
    let namespace = schema.unwrap_or(&open.namespace);
    let mut parts = Vec::with_capacity(tables.len());
    for table in tables {
        let name = match schema {
            Some(schema) => format!("{}.{}", quoted(schema), quoted(table)),
            None => quoted(table),
        };
        let missing = || {
            tf!(
                "{name}：当前数据库中没有它",
                "{name}: there is nothing with this name in the current database"
            )
        };
        let described = match open.driver.describe_entry(namespace, table).await {
            Ok(Facts::Table) => open.driver.describe_table(namespace, table).await,
            Ok(Facts::Text(text)) => {
                parts.push(tf!("{name}：{text}", "{name}: {text}"));
                continue;
            }
            Ok(Facts::Missing) => {
                parts.push(missing());
                continue;
            }
            Err(error) => Err(error),
        };
        let text = match described {
            Ok(schema) if !schema.columns.is_empty() => structure(&name, &schema),
            Ok(_) => missing(),
            Err(error) => {
                let error = shorten(&crate::error_text::error_text(&error), 500);
                tf!(
                    "{name}：无法读取：{error}",
                    "{name}: cannot be read: {error}"
                )
            }
        };
        parts.push(text);
    }
    Ok(parts.join("\n\n"))
}

/// Defaults and the conditions of indexes are left out, because they can hold values.
fn structure(name: &str, schema: &TableSchema) -> String {
    let mut text = tf!("表 {name}", "Table {name}");
    for column in schema.columns.iter().take(MAX_COLUMNS) {
        let _ = write!(
            text,
            "\n  {} · {}{}{}",
            quoted(&column.name),
            column.data_type.replace(char::is_control, " "),
            if column.primary_key {
                tr(" · 主键")
            } else {
                ""
            },
            if column.nullable {
                ""
            } else {
                tr(" · 非空")
            },
        );
        if let Some(comment) = column.comment.as_deref().filter(|c| !c.is_empty()) {
            let comment = comment.chars().take(MAX_COMMENT).collect::<String>();
            text.push_str(&tf!(" · 注释 {}", " · comment {}", quoted(&comment)));
        }
    }
    if let Some(more) = schema
        .columns
        .len()
        .checked_sub(MAX_COLUMNS)
        .filter(|more| *more > 0)
    {
        text.push_str(&tf!(
            "\n  （还有 {more} 列未列出）",
            "\n  ({more} more columns are not listed)"
        ));
    }
    for key in &schema.foreign_keys {
        let target = match &key.referenced_schema {
            Some(schema) => format!("{}.{}", quoted(schema), quoted(&key.referenced_table)),
            None => quoted(&key.referenced_table),
        };
        text.push_str(&tf!(
            "\n  外键 {} → {target}.{}",
            "\n  Foreign key {} → {target}.{}",
            quoted(&key.column),
            quoted(&key.referenced_column)
        ));
    }
    for index in &schema.indexes {
        let columns = index.columns.iter().map(|column| quoted(column));
        text.push_str(&tf!(
            "\n  索引 {}（{}）{}",
            "\n  Index {} ({}){}",
            quoted(&index.name),
            columns.collect::<Vec<_>>().join(", "),
            if index.unique { tr(" · 唯一") } else { "" }
        ));
        if index.partial {
            text.push_str(tr(
                " · 部分索引，只包含符合条件的行。条件可能含有数据，因此没有列出"
            ));
        }
    }
    text
}

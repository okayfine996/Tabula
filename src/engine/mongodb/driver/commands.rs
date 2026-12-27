use anyhow::{bail, ensure};
use serde_json::Value;

use super::*;
use crate::i18n::{tf, tr};
const MAX_RESULTS: usize = 10_000;
const MAX_RESULT_BYTES: usize = 64 * 1024 * 1024;

// Convert via Value to handle serde_json's arbitrary_precision numbers and
// Extended JSON, preserving insertion order. The first key identifies a
// command and key order also matters in sort objects and compound indexes.
pub fn parse_value(raw: &str) -> Result<Bson> {
    let value: Value = serde_json::from_str(raw)?;
    decode(value)
}

pub(super) fn decode(value: Value) -> Result<Bson> {
    match value {
        Value::Array(values) => Ok(Bson::Array(
            values.into_iter().map(decode).collect::<Result<_>>()?,
        )),
        Value::Object(map)
            if map.keys().any(|k| {
                matches!(
                    k.as_str(),
                    "$oid"
                        | "$date"
                        | "$binary"
                        | "$numberDecimal"
                        | "$numberInt"
                        | "$numberLong"
                        | "$numberDouble"
                        | "$uuid"
                        | "$regularExpression"
                        | "$timestamp"
                        | "$code"
                        | "$symbol"
                        | "$dbPointer"
                        | "$undefined"
                        | "$minKey"
                        | "$maxKey"
                )
            }) =>
        {
            Ok(Bson::try_from(Value::Object(map))?)
        }
        Value::Object(map) => Ok(Bson::Document(document(map)?)),
        Value::Number(ref n)
            if n.as_i64().is_none() && !n.to_string().contains(['.', 'E', 'e']) =>
        {
            bail!(tr("整数超出 BSON Int64 范围，请显式使用 $numberDecimal"))
        }
        _ => Ok(Bson::try_from(value)?),
    }
}
pub(super) fn document(map: serde_json::Map<String, Value>) -> Result<Document> {
    map.into_iter()
        .map(|(k, v)| {
            ensure!(!k.contains('\0'), tr("字段名包含空字符"));
            Ok((k, decode(v)?))
        })
        .collect()
}

pub fn parse_document(raw: &str) -> Result<Document> {
    let value: Value = serde_json::from_str(raw)?;
    let Value::Object(map) = value else {
        bail!(tr("请输入 JSON 对象"))
    };
    document(map)
}

/// Render editable Extended JSON without narrowing Int64 or non-finite values.
pub(crate) fn value_json(value: Bson) -> Result<String> {
    fn shorten(v: &mut Value) {
        if let Value::Object(m) = v
            && m.len() == 1
        {
            if let Some(n) = m
                .get("$numberInt")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i32>().ok())
            {
                *v = Value::from(n);
                return;
            }
            if let Some(n) = m
                .get("$numberDouble")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|n| n.is_finite())
            {
                *v = Value::from(n);
                return;
            }
        }
        match v {
            Value::Array(a) => a.iter_mut().for_each(shorten),
            Value::Object(map) => map.values_mut().for_each(shorten),
            _ => (),
        }
    }
    let mut json = value.into_canonical_extjson();
    shorten(&mut json);
    Ok(serde_json::to_string_pretty(&json)?)
}

pub fn parse_commands(input: &str) -> Result<Vec<Document>> {
    Ok(shell::parse(input)?
        .into_iter()
        .map(|s| s.command)
        .collect())
}

fn integer(command: &Document, key: &str, default: i64) -> Result<i64> {
    match command.get(key) {
        Some(Bson::Int32(n)) => Ok(i64::from(*n)),
        Some(Bson::Int64(n)) => Ok(*n),
        None => Ok(default),
        _ => bail!(tf!("{key} 需要整数", "{key} needs an integer")),
    }
}

fn prepare(command: &mut Document) -> Result<bool> {
    let (key, value) = command_name(command).context(tr("MongoDB 命令为空"))?;
    match key.as_str() {
        "find" => {
            ensure!(
                value.as_str().is_some_and(|s| !s.is_empty()),
                tr("find 需要集合名")
            );
            let limit = integer(command, "limit", 200)?;
            let skip = integer(command, "skip", 0)?;
            ensure!(skip >= 0, tr("skip 不能为负"));
            ensure!(
                limit.unsigned_abs() <= MAX_RESULTS as u64,
                tf!(
                    "结果网格上限为 {MAX_RESULTS} 条，更多记录请使用集合导出",
                    "The result grid holds at most {MAX_RESULTS} records. Export the collection \
                     for more"
                )
            );
            if limit < 0 {
                command.insert("singleBatch", true);
            }
            command.insert(
                "limit",
                if limit == 0 {
                    MAX_RESULTS as i64
                } else {
                    limit.abs()
                },
            );
        }
        "aggregate" => {
            command
                .get_array("pipeline")
                .context(tr("aggregate 需要 pipeline 数组"))?;
            if !command.contains_key("cursor") {
                command.insert("cursor", doc! {});
            }
        }
        "listCollections" | "listIndexes" => {}
        _ => return Ok(false),
    }
    Ok(true)
}

fn check_write_result(result: &Document) -> Result<()> {
    if let Some(error) = result
        .get_array("writeErrors")
        .ok()
        .and_then(|a| a.first())
        .and_then(Bson::as_document)
        .or_else(|| result.get_document("writeConcernError").ok())
    {
        let applied = integer(result, "n", 0).unwrap_or_default();
        bail!(tf!(
            "MongoDB 写入异常（服务器报告 n={applied}，部分操作可能已生效）· {}",
            "MongoDB write error (the server reports n={applied}, some operations may have taken \
             effect) · {}",
            error.get_str("errmsg").unwrap_or(tr("写入被拒绝"))
        ))
    }
    Ok(())
}

impl MongoDriver {
    pub(in crate::engine::mongodb) async fn run_document(
        &self,
        db: &str,
        mut command: Document,
        log: &str,
        started: Instant,
        preference: Option<SelectionCriteria>,
    ) -> Result<QueryResultSet> {
        let handle = self.db(db);
        if !prepare(&mut command)? {
            let map_reduce = command.contains_key("mapReduce");
            let mut result = {
                let run = handle.run_command(command);
                match preference {
                    Some(preference) => run.selection_criteria(preference).await?,
                    None => run.await?,
                }
            };
            check_write_result(&result)?;
            // An inline map-reduce returns its rows inside the reply.
            if map_reduce && let Ok(rows) = result.get_array_mut("results") {
                return Ok(documents_result(
                    std::mem::take(rows)
                        .into_iter()
                        .filter_map(|row| match row {
                            Bson::Document(row) => Some(row),
                            _ => None,
                        })
                        .collect(),
                ));
            }
            return Ok(documents_result(vec![result]));
        }
        let query_id = self.begin_cursor_query(log.to_owned(), started);
        let result = async {
            // Use the wire command so projection, collation, hint, batchSize,
            // allowDiskUse etc. are checked by the server, never discarded.
            let run = handle.run_cursor_command(command);
            let mut cursor = match preference {
                Some(preference) => run.selection_criteria(preference).await?,
                None => run.await?,
            };
            let mut size = 0;
            let mut docs = vec![];
            let mut names = BTreeSet::new();
            while let Some(doc) = cursor.try_next().await? {
                size += mongodb::bson::to_vec(&doc)?.len();
                names.extend(doc.keys().cloned());
                ensure!(
                    docs.len() < MAX_RESULTS
                        && size <= MAX_RESULT_BYTES
                        && names.len().saturating_mul(docs.len() + 1) <= 2_000_000,
                    tr("结果超过网格容量，请使用 limit、projection 或导出集合")
                );
                docs.push(doc);
            }
            Ok(documents_result(docs))
        }
        .await;
        self.finish_cursor_query(query_id);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_commands_keep_order_and_numeric_precision() -> Result<()> {
        let mut queries = parse_commands(
            r#"// 调试
        {"find":"items",
        "filter":{"price":{"$gt":3.25},"at":{"$date":"2026-06-01T08:30:00Z"},"id":{"$numberLong":"9007199254740993"}},
        "sort":{"z":1,"a":-1},"skip":2,"limit":1}
        {"count":"items"}"#,
        )?;
        assert_eq!(queries.len(), 2);
        let q = &mut queries[0];
        assert!(prepare(q)?);
        assert_eq!(q.get_i64("limit")?, 1);
        let f = q.get_document("filter")?;
        assert_eq!(f.get_i64("id")?, 9007199254740993);
        assert_eq!(f.get_document("price")?.get_f64("$gt")?, 3.25);
        assert!(f.get_datetime("at").is_ok());
        assert_eq!(q.get_document("sort")?.keys().next().unwrap(), "z");
        assert!(parse_document(r#"{"n":9223372036854775808}"#).is_err());
        assert!(prepare(&mut doc! {"find":"orders","limit":"all"}).is_err());
        assert!(prepare(&mut doc! {"find":"orders","skip":-1}).is_err());
        assert!(prepare(&mut doc! {"aggregate":"orders"}).is_err());
        Ok(())
    }
    #[test]
    fn write_errors_and_output_stages_are_guarded() -> Result<()> {
        for kind in ["$out", "$merge"] {
            let command = doc! {"aggregate":"orders","pipeline":[{kind:"output"}]};
            assert!(is_write_command(&command) && is_unsafe_command(&command));
            assert!(explain_command(&serde_json::to_string(&command)?, false).is_err());
        }
        assert!(check_write_result(&doc! {"ok":1,"n":1,"writeErrors":[{"errmsg":"dup"}]}).is_err());
        assert!(
            check_write_result(&doc! {"ok":1,"writeConcernError":{"errmsg":"timeout"}}).is_err()
        );
        Ok(())
    }
}

/// Preserve byte offsets so a single Cmd+Enter never dispatches adjacent
/// commands, even when a JSON value spans lines or contains punctuation.
pub fn at_cursor(raw: &str, cursor: usize) -> Option<String> {
    let statements = shell::parse(raw).ok()?;
    let spans = statements.iter().map(|s| &s.span);
    let here = spans.clone().find(|p| p.contains(&cursor)).or_else(|| {
        spans.rev().find(|p| {
            p.end <= cursor
                && raw
                    .get(p.end..cursor)
                    .is_some_and(|s| s.trim().is_empty() && !s.contains('\n'))
        })
    })?;
    raw.get(here.clone()).map(str::to_owned)
}
pub fn format_commands(raw: &str) -> Result<String> {
    let statements = shell::parse(raw)?;
    let mut formatted = String::with_capacity(raw.len());
    let mut last = 0;
    for statement in statements {
        let p = statement.span;
        let segment = raw.get(p.clone()).context(tr("命令范围无效"))?;
        if last > 0 && last == p.start {
            formatted.push('\n');
        }
        formatted.push_str(raw.get(last..p.start).context(tr("命令边界无效"))?);
        // Preserve comments nested inside a multi-line command verbatim.
        if segment.lines().any(|l| l.trim_start().starts_with("//"))
            || (statement.shorthand && (segment.contains("//") || segment.contains("/*")))
        {
            formatted.push_str(segment)
        } else if statement.shorthand {
            formatted.push_str(&value_json(Bson::Document(statement.command))?);
        } else {
            let value: Value = serde_json::from_str(segment)?;
            formatted.push_str(&serde_json::to_string_pretty(&value)?);
        }
        last = p.end;
    }
    formatted.push_str(raw.get(last..).context(tr("命令结束位置无效"))?);
    Ok(formatted)
}

#[test]
fn separate_multiline_commands_and_keep_comments() {
    let raw = "// 说明\n{\"find\":\"x\",\"filter\":{\"v\":\"; \
               }\"}}\n{\n\"delete\":\"b\",\"deletes\":[]\n}";
    let one = at_cursor(raw, raw.find("filter").unwrap()).unwrap();
    assert!(!one.contains("delete"));
    assert!(at_cursor(raw, raw.len()).unwrap().contains("delete"));
    assert!(at_cursor(raw, 2).is_none());
    assert!(format_commands(raw).unwrap().contains("// 说明"));
}

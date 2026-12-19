use anyhow::{bail, ensure};
use serde_json::Value;

use super::*;
const MAX_RESULTS: usize = 10_000;
const MAX_RESULT_BYTES: usize = 64 * 1024 * 1024;

// Convert via Value to handle serde_json's arbitrary_precision numbers and
// Extended JSON, preserving insertion order. The first key identifies a
// command and key order also matters in sort objects and compound indexes.
pub fn parse_value(raw: &str) -> Result<Bson> {
    let value: Value = serde_json::from_str(raw)?;
    decode(value)
}

fn decode(value: Value) -> Result<Bson> {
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
            bail!("整数超出 BSON Int64 范围，请显式使用 $numberDecimal")
        }
        _ => Ok(Bson::try_from(value)?),
    }
}
fn document(map: serde_json::Map<String, Value>) -> Result<Document> {
    map.into_iter()
        .map(|(k, v)| {
            ensure!(!k.contains('\0'), "字段名包含空字符");
            Ok((k, decode(v)?))
        })
        .collect()
}

pub fn parse_document(raw: &str) -> Result<Document> {
    let value: Value = serde_json::from_str(raw)?;
    let Value::Object(map) = value else {
        bail!("请输入 JSON 对象")
    };
    document(map)
}

pub fn parse_commands(input: &str) -> Result<Vec<Document>> {
    let trimmed = input
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut commands = vec![];
    for item in serde_json::Deserializer::from_str(&trimmed).into_iter::<Value>() {
        let Value::Object(map) = item.context("MongoDB 命令需要有效的 JSON 对象")? else {
            bail!("请按顺序输入一个或多个 MongoDB 命令对象")
        };
        let command = document(map)?;
        let key = command
            .keys()
            .find(|k| k.as_str() != "$db")
            .context("MongoDB 命令为空")?;
        ensure!(!key.starts_with('$'), "请把 MongoDB 命令名放在首位");
        commands.push(command);
    }
    Ok(commands)
}

fn integer(command: &Document, key: &str, default: i64) -> Result<i64> {
    match command.get(key) {
        Some(Bson::Int32(n)) => Ok(i64::from(*n)),
        Some(Bson::Int64(n)) => Ok(*n),
        None => Ok(default),
        _ => bail!("{key} 需要整数"),
    }
}

fn prepare(command: &mut Document) -> Result<bool> {
    let (key, value) = command_name(command).context("MongoDB 命令为空")?;
    match key.as_str() {
        "find" => {
            ensure!(
                value.as_str().is_some_and(|s| !s.is_empty()),
                "find 需要集合名"
            );
            let limit = integer(command, "limit", 200)?;
            let skip = integer(command, "skip", 0)?;
            ensure!(skip >= 0, "skip 不能为负");
            ensure!(
                limit.unsigned_abs() <= MAX_RESULTS as u64,
                "结果网格上限为 {MAX_RESULTS} 条，更多记录请使用集合导出"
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
                .context("aggregate 需要 pipeline 数组")?;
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
        bail!(
            "MongoDB 写入异常（服务器报告 n={applied}，部分操作可能已生效）· {}",
            error.get_str("errmsg").unwrap_or("写入被拒绝")
        )
    }
    Ok(())
}

impl MongoDriver {
    pub(super) async fn run_document(
        &self,
        db: &str,
        mut command: Document,
        log: &str,
        started: Instant,
    ) -> Result<QueryResultSet> {
        let handle = self.db(db);
        if !prepare(&mut command)? {
            let result = handle.run_command(command).await?;
            check_write_result(&result)?;
            return Ok(documents_result(vec![result]));
        }
        let query_id = self.begin_cursor_query(log.to_owned(), started);
        let result = async {
            // Use the wire command so projection, collation, hint, batchSize,
            // allowDiskUse etc. are checked by the server, never discarded.
            let mut cursor = handle.run_cursor_command(command).await?;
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
                    "结果超过网格容量，请使用 limit、projection 或导出集合"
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
fn ranges(raw: &str) -> Result<Vec<std::ops::Range<usize>>> {
    let mut masked = Vec::with_capacity(raw.len());
    for line in raw.split_inclusive('\n') {
        if line.trim_start().starts_with("//") {
            masked.resize(masked.len() + line.len(), b' ');
        } else {
            masked.extend_from_slice(line.as_bytes())
        }
    }
    let mut stream = serde_json::Deserializer::from_slice(&masked).into_iter::<Value>();
    let mut spans = vec![];
    let mut start = 0;
    while let Some(item) = stream.next() {
        ensure!(item?.is_object(), "请输入 JSON 命令对象");
        let end = stream.byte_offset();
        while start < end && masked[start].is_ascii_whitespace() {
            start += 1
        }
        spans.push(start..end);
        start = end;
    }
    Ok(spans)
}
pub fn at_cursor(raw: &str, cursor: usize) -> Option<String> {
    let spans = ranges(raw).ok()?;
    let here = spans.iter().find(|p| p.contains(&cursor)).or_else(|| {
        spans.iter().rev().find(|p| {
            p.end <= cursor
                && raw
                    .get(p.end..cursor)
                    .is_some_and(|s| s.trim().is_empty() && !s.contains('\n'))
        })
    })?;
    Some(raw[here.clone()].to_owned())
}
pub fn format_commands(raw: &str) -> Result<String> {
    let spans = ranges(raw)?;
    let mut formatted = String::with_capacity(raw.len());
    let mut last = 0;
    for p in spans {
        let segment = &raw[p.clone()];
        formatted.push_str(&raw[last..p.start]);
        // Preserve comments nested inside a multi-line command verbatim.
        if segment.lines().any(|l| l.trim_start().starts_with("//")) {
            formatted.push_str(segment)
        } else {
            let value: Value = serde_json::from_str(segment)?;
            formatted.push_str(&serde_json::to_string_pretty(&value)?)
        }
        last = p.end;
    }
    formatted.push_str(&raw[last..]);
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

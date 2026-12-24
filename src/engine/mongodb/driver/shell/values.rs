//! Bounded literal grammar. BSON constructors become tagged Extended JSON;
//! the regular command decoder validates the payloads and integer ranges.
use serde_json::{Map, json};

use super::*;
use crate::i18n::{tf, tr};

const MAX_VALUES: usize = 200_000;
const MAX_DEPTH: usize = 48;

impl Reader<'_> {
    pub(super) fn list(&mut self, end: char, depth: usize) -> Result<Vec<Value>> {
        let mut result = vec![];
        loop {
            self.skip()?;
            if self.take(end) {
                return Ok(result);
            }
            result.push(self.value(depth)?);
            self.skip()?;
            if self.take(end) {
                return Ok(result);
            }
            ensure!(
                self.take(','),
                tf!("需要逗号或 {end}", "Expected a comma or {end}")
            );
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value> {
        let mut map = Map::new();
        loop {
            self.skip()?;
            if self.take('}') {
                break;
            }
            let key = if self.rest.starts_with(['\'', '"']) {
                self.string()?
            } else {
                self.word()?.to_owned()
            };
            ensure!(
                key.len() <= 4096 && !key.contains('\0'),
                tr("字段名无效或超过 4 KiB")
            );
            ensure!(!map.contains_key(&key), tr("同一对象有重复字段"));
            self.expect_char(':')?;
            map.insert(key, self.value(depth)?);
            self.skip()?;
            if self.take('}') {
                break;
            }
            ensure!(self.take(','), tr("对象需要逗号或右花括号"));
        }
        Ok(Value::Object(map))
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        self.skip()?;
        ensure!(depth <= MAX_DEPTH, tr("表达式嵌套超过 48 层"));
        ensure!(self.values < MAX_VALUES, tr("命令包含超过 200,000 个值"));
        self.values += 1;
        match self.rest.chars().next().context(tr("缺少参数值"))? {
            '{' => {
                self.take('{');
                self.object(depth + 1)
            }
            '[' => {
                self.take('[');
                Ok(Value::Array(self.list(']', depth + 1)?))
            }
            '\'' | '"' => Ok(Value::String(self.string()?)),
            '/' => self.pattern(),
            '0'..='9' | '-' => {
                let n = take_while::<_, _, ContextError>(1.., |c: char| {
                    c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')
                })
                .parse_next(&mut self.rest)
                .map_err(|_| anyhow::anyhow!(tr("数字格式无效")))?;
                ensure!(n.len() <= 128, tr("数字过长"));
                Ok(Value::Number(
                    serde_json::from_str(n).context(tr("数字格式无效"))?,
                ))
            }
            _ => {
                let name = self.word()?;
                let kind = match name {
                    "true" => return Ok(Value::Bool(true)),
                    "false" => return Ok(Value::Bool(false)),
                    "null" => return Ok(Value::Null),
                    "new" => self.word()?,
                    other => other,
                };
                self.expect_char('(')?;
                constructor(kind, &self.list(')', depth + 1)?)
            }
        }
    }

    fn string(&mut self) -> Result<String> {
        let mut it = self.rest.chars();
        let quote = it.next().context(tr("缺少字符串"))?;
        let mut json = String::from("\"");
        while let Some(ch) = it.next() {
            match ch {
                c if c == quote => {
                    self.rest = it.as_str();
                    json.push('"');
                    return serde_json::from_str(&json).context(tr("字符串转义无效"));
                }
                '\\' => {
                    let next = it.next().context(tr("字符串转义不完整"))?;
                    if next != '\'' {
                        json.push('\\');
                    }
                    json.push(next);
                }
                '"' => json.push_str("\\\""),
                c => json.push(c),
            }
        }
        bail!(tr("字符串没有闭合引号"))
    }

    fn pattern(&mut self) -> Result<Value> {
        self.expect_char('/')?;
        let mut chars = self.rest.chars();
        let mut pattern = String::new();
        let mut in_class = false;
        while let Some(c) = chars.next() {
            match c {
                '/' if !in_class => {
                    self.rest = chars.as_str();
                    let flags =
                        take_while::<_, _, ContextError>(0.., |ch: char| ch.is_ascii_alphabetic())
                            .parse_next(&mut self.rest)
                            .map_err(|_| anyhow::anyhow!(tr("正则选项无效")))?;
                    ensure!(
                        flags.len() <= 5 && flags.chars().all(|f| "imsxu".contains(f)),
                        tr("仅支持正则选项 i、m、s、x、u")
                    );
                    return Ok(json!({"$regularExpression":{"pattern":pattern,"options":flags}}));
                }
                '\\' => {
                    let next = chars.next().context(tr("正则转义不完整"))?;
                    if next != '/' {
                        pattern.push('\\');
                    }
                    pattern.push(next);
                    continue;
                }
                '[' => in_class = true,
                ']' => in_class = false,
                '\n' | '\r' | '\0' => bail!(tr("正则包含非法字符")),
                _ => (),
            }
            pattern.push(c);
            ensure!(pattern.len() <= 32 * 1024, tr("正则表达式过长"));
        }
        bail!(tr("正则表达式缺少结束斜杠"))
    }
}

fn constructor(kind: &str, args: &[Value]) -> Result<Value> {
    let value = match (kind, args) {
        ("ObjectId", [Value::String(s)]) => json!({"$oid":s}),
        ("UUID", [Value::String(s)]) => json!({"$uuid":s}),
        ("ISODate" | "Date", [Value::String(s)]) => json!({"$date":s}),
        ("Date", [Value::Number(n)]) if n.is_i64() => {
            json!({"$date":{"$numberLong":n.to_string()}})
        }
        ("NumberLong" | "Long", [Value::String(s)]) => json!({"$numberLong":s}),
        ("Int32" | "NumberInt", [Value::Number(n)]) => json!({"$numberInt":n.to_string()}),
        ("Int32" | "NumberInt", [Value::String(s)]) => json!({"$numberInt":s}),
        ("Decimal128" | "NumberDecimal", [Value::String(s)]) => json!({"$numberDecimal":s}),
        ("Double" | "NumberDouble", [Value::Number(n)]) => json!({"$numberDouble":n.to_string()}),
        ("Double" | "NumberDouble", [Value::String(s)]) => json!({"$numberDouble":s}),
        ("Timestamp", [Value::Number(t), Value::Number(i)]) => json!({"$timestamp":{"t":t,"i":i}}),
        ("Timestamp", [Value::Object(o)]) => json!({"$timestamp":o}),
        ("BinData", [Value::Number(n), Value::String(data)]) => {
            let subtype = n
                .as_u64()
                .and_then(|v| u8::try_from(v).ok())
                .context(tr("BinData 子类型应在 0 到 255 之间"))?;
            json!({"$binary":{"base64":data,"subType":format!("{subtype:02x}")}})
        }
        _ => bail!(tr("不支持该构造函数或参数。日期和 ObjectId \
                       需要明确的值，NumberLong 与 Decimal128 使用字符串")),
    };
    Ok(value)
}

//! Parse just the data-bearing portion of mongosh. No script runtime,
//! process launch or global variables. All input paths produce the same
//! BSON commands for classification, preview, execution and history.
use std::{fmt, ops::Range};

use anyhow::{Context, Result, bail, ensure};
use mongodb::bson::{Bson, Document};
use serde_json::Value;
use winnow::{Parser, error::ContextError, token::take_while};

use super::commands::{decode, document};
use crate::i18n::{tf, tr};

mod methods;
#[cfg(test)]
mod tests;
mod values;

const MAX_INPUT: usize = 32 * 1024 * 1024;
const MAX_STATEMENTS: usize = 1024;

pub(super) struct Statement {
    pub command: Document,
    pub span: Range<usize>,
    pub shorthand: bool,
}

#[derive(Debug)]
struct Location {
    statement: usize,
    start: usize,
    offset: usize,
}
impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            tf!(
                "第 {} 条命令无效",
                "Command {} is not valid",
                self.statement
            )
        )
    }
}

/// Report a local parse error on the line being edited. Byte ranges are in
/// the original input, before any comments are masked or JSON is expanded.
pub(crate) fn syntax_warning(raw: &str) -> Option<(Range<usize>, String)> {
    let err = parse(raw).err()?;
    let mut offset = 0;
    if let Some(location) = err.downcast_ref::<Location>() {
        offset = location.offset;
        if let Some(json) = err.downcast_ref::<serde_json::Error>()
            && location.start == offset
            && json.line() > 0
        {
            let before = raw
                .get(location.start..)?
                .split_inclusive('\n')
                .take(json.line().saturating_sub(1))
                .map(str::len)
                .sum::<usize>();
            offset = location.start.saturating_add(before).min(raw.len());
        }
    }
    let prefix = if offset >= raw.len() {
        raw.trim_end()
    } else {
        raw.get(..offset)?
    };
    let start = prefix.rfind('\n').map_or(0, |n| n + 1);
    let text = raw.get(start..)?.lines().next()?;
    let end = start + text.len();
    let start = end - text.trim_start().len();
    Some((start..end, format!("{err:#}").chars().take(240).collect()))
}

struct Reader<'a> {
    rest: &'a str,
    values: usize,
}

struct Call<'a> {
    name: &'a str,
    args: Vec<Bson>,
}

impl<'a> Reader<'a> {
    fn skip(&mut self) -> Result<()> {
        loop {
            self.rest = self.rest.trim_start();
            if self.rest.starts_with("//") {
                self.rest = self.rest.split_once('\n').map_or("", |(_, tail)| tail);
            } else if let Some(comment) = self.rest.strip_prefix("/*") {
                self.rest = comment.split_once("*/").context(tr("块注释未闭合"))?.1;
            } else {
                return Ok(());
            }
        }
    }

    fn take(&mut self, token: char) -> bool {
        if let Some(rest) = self.rest.strip_prefix(token) {
            self.rest = rest;
            return true;
        }
        false
    }

    fn expect_char(&mut self, token: char) -> Result<()> {
        self.skip()?;
        ensure!(
            self.take(token),
            tf!("需要字符 {token}", "Expected {token}")
        );
        Ok(())
    }

    fn word(&mut self) -> Result<&'a str> {
        self.skip()?;
        let ident = take_while::<_, _, ContextError>(1.., |ch: char| {
            ch.is_alphanumeric() || matches!(ch, '_' | '$')
        })
        .parse_next(&mut self.rest)
        .map_err(|_| anyhow::anyhow!(tr("需要标识符，含特殊字符的键请使用引号")))?;
        ensure!(ident.len() <= 1024, tr("标识符超过 1,024 字节"));
        Ok(ident)
    }

    fn args(&mut self, name: &'a str) -> Result<Call<'a>> {
        self.expect_char('(')?;
        let values = self.list(')', 0)?;
        ensure!(values.len() <= 8, tr("方法参数过多"));
        let args = values.into_iter().map(decode).collect::<Result<Vec<_>>>()?;
        Ok(Call { name, args })
    }

    fn shorthand(&mut self) -> Result<Document> {
        ensure!(self.word()? == "db", tr("请使用 db. 开头的集合命令"));
        self.expect_char('.')?;
        let first = self.word()?;
        self.skip()?;
        let (collection, name) = if first == "getCollection" && self.rest.starts_with('(') {
            let call = self.args(first)?;
            let [Bson::String(name)] = call.args.as_slice() else {
                bail!(tr("getCollection 需要一个字符串集合名"))
            };
            self.expect_char('.')?;
            (name.clone(), self.word()?)
        } else if self.rest.starts_with('(') {
            return methods::database(self.args(first)?);
        } else {
            let mut name = first.to_owned();
            loop {
                self.expect_char('.')?;
                let next = self.word()?;
                self.skip()?;
                if self.rest.starts_with('(') {
                    break (name, next);
                }
                name.push('.');
                name.push_str(next);
                ensure!(name.len() <= 255, tr("集合名过长"));
            }
        };
        ensure!(
            !collection.is_empty()
                && collection.len() <= 255
                && collection.chars().all(|c| !c.is_control()),
            tr("集合名无效")
        );
        let mut command = methods::collection(&collection, self.args(name)?)?;
        loop {
            let end = self.rest;
            self.skip()?;
            if !self.take('.') {
                self.rest = end;
                break;
            }
            let name = self.word()?;
            methods::chain(&mut command, self.args(name)?)?;
        }
        Ok(command)
    }

    fn json(&mut self) -> Result<Document> {
        let mut json = serde_json::Deserializer::from_str(self.rest).into_iter::<Value>();
        let item = json
            .next()
            .context(tr("命令不能为空"))?
            .context(tr("MongoDB 命令需要有效的 JSON 对象或 db. 简写"))?;
        self.rest = self
            .rest
            .get(json.byte_offset()..)
            .context(tr("JSON 边界无效"))?;
        let Value::Object(map) = item else {
            bail!(tr("请按顺序输入 JSON 命令对象或 db. 语句"))
        };
        document(map)
    }
}

pub(super) fn parse(raw: &str) -> Result<Vec<Statement>> {
    ensure!(
        raw.len() <= MAX_INPUT,
        tr("MongoDB 命令输入超过 32 MiB，请使用集合导入")
    );
    // Keep byte offsets in the original buffer including full-line comments
    // embedded in JSON objects, even when comments contain Unicode.
    let mut masked = String::with_capacity(raw.len());
    for line in raw.split_inclusive('\n') {
        if line.trim_start().starts_with("//") {
            masked.extend(std::iter::repeat_n(' ', line.trim_end_matches('\n').len()));
            if line.ends_with('\n') {
                masked.push('\n');
            }
        } else {
            masked.push_str(line);
        }
    }
    let mut reader = Reader {
        rest: &masked,
        values: 0,
    };
    let mut statements = vec![];
    loop {
        reader.skip()?;
        if reader.rest.is_empty() {
            return Ok(statements);
        }
        ensure!(
            statements.len() < MAX_STATEMENTS,
            tr("一次最多执行 1,024 条 MongoDB 命令")
        );
        let start = masked.len() - reader.rest.len();
        let shorthand = reader.rest.starts_with("db");
        let command = if shorthand {
            reader.shorthand()
        } else {
            reader.json()
        }
        .with_context(|| Location {
            statement: statements.len() + 1,
            start,
            offset: masked.len() - reader.rest.len(),
        })?;
        let key = command
            .keys()
            .find(|k| k.as_str() != "$db")
            .context(tr("MongoDB 命令为空"))?;
        ensure!(!key.starts_with('$'), tr("请把 MongoDB 命令名放在首位"));
        if shorthand {
            let tail = reader.rest.trim_start_matches([' ', '\t']);
            if let Some(rest) = tail.strip_prefix(';') {
                reader.rest = rest;
            } else {
                ensure!(
                    tail.is_empty()
                        || tail.starts_with(['\n', '\r'])
                        || tail.starts_with("//")
                        || tail.starts_with("/*"),
                    tr("简写命令后需要分号或换行")
                );
            }
        }
        statements.push(Statement {
            command,
            span: start..masked.len() - reader.rest.len(),
            shorthand,
        });
    }
}

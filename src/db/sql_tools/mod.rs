//! Offline editor operations. All edits use byte ranges in the original text.
//! SQL is never round-tripped through the AST printer.
pub(crate) mod document;
pub mod insight;
pub mod names;
pub mod parse;
pub mod refactor;
use std::{collections::BTreeSet, ops::Range};

use anyhow::{Context, Result, ensure};
use sqlparser::{
    keywords::Keyword,
    tokenizer::{Location, Token, Tokenizer, Whitespace},
};

use crate::{config::connection::DatabaseKind as Db, i18n::tr};

struct Lexeme {
    token: Token,
    bytes: Range<usize>,
    start: Location,
}
impl Lexeme {
    fn trivia(&self) -> bool {
        matches!(self.token, Token::Whitespace(_))
    }
}

/// The tokenizer reports Unicode character positions, while GPUI stores byte
/// offsets. Walk the original text once, also preserving CRLFs and escapes.
fn scan(sql: &str, kind: &Db) -> Result<Vec<Lexeme>> {
    // MySqlDialect normally expands executable comments into virtual tokens.
    // Neutralize that marker in the scanner only, retaining the original
    // bytes for exact output (including markers inside strings).
    let mask;
    let input = if kind.rules().lexical.executable_comments && sql.contains("/*!") {
        mask = sql.replace("/*!", "/*?");
        &mask
    } else {
        sql
    };
    let tokens = Tokenizer::new(kind.engine().parser(), input).tokenize_with_location()?;
    let mut line = 1;
    let mut column = 1;
    let mut bytes = 0;
    let mut items: Vec<Lexeme> = Vec::with_capacity(tokens.len());
    for item in tokens {
        ensure!(
            !matches!(item.token, Token::CopyData { .. }),
            tr("请单独处理 COPY 的数据区")
        );
        let start = item.span.start;
        while (line, column) < (start.line, start.column) {
            let c = sql[bytes..]
                .chars()
                .next()
                .context(tr("无法定位 SQL 词元"))?;
            bytes += c.len_utf8();
            if c == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        ensure!(
            (line, column) == (start.line, start.column),
            tr("SQL 文本位置无法匹配")
        );
        if let Some(previous) = items.last_mut() {
            previous.bytes.end = bytes;
        }
        items.push(Lexeme {
            token: item.token,
            start,
            bytes: bytes..sql.len(),
        });
    }
    Ok(items)
}

#[derive(Clone, Copy, Debug)]
pub enum SqlStyle {
    Keyword,
    Literal,
    Number,
    Comment,
}

/// The names that the `DECLARE` sections introduce. Many of them, such as `result`, are also
/// keywords somewhere in SQL.
fn plpgsql_variables(items: &[Lexeme]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut declares = false;
    let mut starts = false;
    for item in items.iter().filter(|item| !item.trivia()) {
        match &item.token {
            Token::Word(word) if word.value.eq_ignore_ascii_case("DECLARE") => {
                (declares, starts) = (true, true);
            }
            Token::Word(word) if word.value.eq_ignore_ascii_case("BEGIN") => declares = false,
            Token::Word(word) if declares && starts => {
                names.insert(word.value.to_ascii_lowercase());
                starts = false;
            }
            Token::SemiColon => starts = true,
            _ => {}
        }
    }
    names
}

/// Syntax colors for line-based read-only views. Preserve original byte
/// ranges across dollar-quoted strings and multiline comments.
pub fn plpgsql_styles(sql: &str) -> Vec<(Range<usize>, SqlStyle)> {
    let items = scan(sql, &Db::Postgres).unwrap_or_default();
    let variables = plpgsql_variables(&items);
    items
        .into_iter()
        .filter_map(|item| {
            let style = match item.token {
                Token::Word(word)
                    if word.quote_style.is_none()
                        && !variables.contains(&word.value.to_ascii_lowercase())
                        && (word.keyword != Keyword::NoKeyword
                            || matches!(
                                word.value.to_ascii_uppercase().as_str(),
                                "PERFORM"
                                    | "ELSIF"
                                    | "LOOP"
                                    | "EXCEPTION"
                                    | "RAISE"
                                    | "RETURN"
                                    | "FOUND"
                                    | "RETURNING"
                                    | "NOTICE"
                            )) =>
                {
                    SqlStyle::Keyword
                }
                Token::Number(..) | Token::Placeholder(_) => SqlStyle::Number,
                Token::SingleQuotedString(_)
                | Token::DollarQuotedString(_)
                | Token::EscapedStringLiteral(_) => SqlStyle::Literal,
                Token::Whitespace(
                    Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_),
                ) => SqlStyle::Comment,
                _ => return None,
            };
            Some((item.bytes, style))
        })
        .collect()
}

/// Words that no engine accepts as an unquoted table name. Other keywords can be names.
const NEVER_NAMES: &[Keyword] = &[
    Keyword::AND,
    Keyword::AS,
    Keyword::CASE,
    Keyword::ELSE,
    Keyword::FROM,
    Keyword::GROUP,
    Keyword::HAVING,
    Keyword::IN,
    Keyword::IS,
    Keyword::JOIN,
    Keyword::NOT,
    Keyword::NULL,
    Keyword::ON,
    Keyword::OR,
    Keyword::ORDER,
    Keyword::SELECT,
    Keyword::SET,
    Keyword::THEN,
    Keyword::UNION,
    Keyword::WHEN,
    Keyword::WHERE,
];

/// A name in SQL, such as `sales.orders`.
#[derive(Debug, PartialEq, Eq)]
pub struct NamePath {
    pub parts: Vec<String>,
    /// It follows a word that a table comes after, such as `FROM`.
    pub after_from: bool,
}

/// The names outside of strings and comments. The SQL does not have to be valid, but its quotes
/// have to be closed.
///
/// # Errors
/// Returns an error if the text cannot be split into tokens.
pub fn name_paths(sql: &str, kind: &Db) -> Result<Vec<NamePath>> {
    let items = scan(sql, kind)?;
    let code = items.iter().filter(|item| !item.trivia());
    let mut paths: Vec<NamePath> = Vec::new();
    // Whether the last path goes on, and whether a table comes next.
    let (mut open, mut table_next) = (false, false);
    for item in code {
        let Token::Word(word) = &item.token else {
            open = matches!(item.token, Token::Period) && !paths.is_empty();
            continue;
        };
        if open && let Some(path) = paths.last_mut() {
            path.parts.push(word.value.clone());
        } else if word.quote_style.is_some() || !NEVER_NAMES.contains(&word.keyword) {
            paths.push(NamePath {
                parts: vec![word.value.clone()],
                after_from: table_next,
            });
        }
        open = false;
        table_next = word.quote_style.is_none()
            && matches!(
                word.keyword,
                Keyword::FROM | Keyword::JOIN | Keyword::UPDATE | Keyword::INTO
            );
    }
    Ok(paths)
}

fn meaningful_comment(raw: &str) -> bool {
    let text = raw.as_bytes();
    text.starts_with(b"/*+")
        || text.starts_with(b"/*!")
        || text.starts_with(b"--+")
        || text
            .get(..4)
            .is_some_and(|v| v.eq_ignore_ascii_case(b"/*M!") || v.eq_ignore_ascii_case(b"/*T!"))
}

/// A statement without the comments before it, for a place that shows only its start. Hints stay,
/// and so does a text that has nothing else.
pub fn without_leading_comments(sql: &str) -> &str {
    let mut rest = sql.trim();
    while !meaningful_comment(rest) {
        let after = if rest.starts_with("--") {
            rest.split_once('\n')
        } else if rest.starts_with("/*") {
            rest.split_once("*/")
        } else {
            break;
        };
        rest = after.map_or("", |(_, after)| after.trim_start());
    }
    if rest.is_empty() { sql.trim() } else { rest }
}

fn signature<'a>(items: &[Lexeme], source: &'a str) -> Vec<&'a str> {
    items
        .iter()
        .filter_map(|t| {
            let raw = &source[t.bytes.clone()];
            (!t.trivia() || meaningful_comment(raw)).then_some(raw)
        })
        .collect()
}

/// Remove ordinary comments and redundant spaces. Never join adjacent tokens
/// that might become a comment, a string introducer or a different operator.
pub fn minify(sql: &str, kind: &Db) -> Result<String> {
    ensure!(kind.is_sql(), tr("仅支持 SQL 查询"));
    ensure!(sql.len() <= 256 * 1024, tr("请选取不超过 256 KiB 的 SQL"));
    for line in sql.lines() {
        let text = line.trim();
        ensure!(
            !text.eq_ignore_ascii_case("GO")
                && !text.starts_with('\\')
                && !text
                    .split_whitespace()
                    .next()
                    .is_some_and(|a| a.eq_ignore_ascii_case("DELIMITER")),
            tr("包含按行执行的命令，请单独选择 SQL 语句")
        );
    }
    let items = scan(sql, kind)?;
    let mut buf = String::with_capacity(sql.len());
    let mut gap = false;
    let mut newline = false;
    let mut previous: Option<&Token> = None;
    for item in &items {
        let raw = &sql[item.bytes.clone()];
        if item.trivia() && !meaningful_comment(raw) {
            if kind.rules().lexical.executable_comments
                && raw.starts_with("--")
                && raw
                    .as_bytes()
                    .get(2)
                    .is_some_and(|b| !b.is_ascii_whitespace())
            {
                anyhow::bail!(tr("存在有歧义的 MySQL 双减号，请先核对语句"));
            }
            gap = true;
            newline |= raw.contains(['\n', '\r']);
            continue;
        }
        if let Some(prev) = previous
            && gap
            && !buf.ends_with('\n')
        {
            if newline && buf.ends_with('\'') && raw.starts_with('\'') {
                // PostgreSQL concatenates adjacent strings across newlines.
                buf.push('\n');
            } else if !matches!(prev, Token::Comma | Token::LParen)
                && !matches!(item.token, Token::RParen | Token::Comma | Token::SemiColon)
            {
                buf.push(' ');
            }
        }
        buf.push_str(raw);
        if matches!(
            &item.token,
            Token::Whitespace(Whitespace::SingleLineComment { .. })
        ) && !raw.ends_with('\n')
        {
            buf.push('\n');
        }
        previous = Some(&item.token);
        gap = false;
        newline = false;
    }
    ensure!(!buf.trim().is_empty(), tr("选区中没有 SQL"));
    let check = scan(&buf, kind)?;
    ensure!(
        signature(&items, sql) == signature(&check, &buf),
        tr("压缩会改变 SQL 词元，已保留原文")
    );
    Ok(buf)
}

#[cfg(test)]
mod minify_tests {
    use super::*;
    #[test]
    fn preserve_quoted_sql_parameters_hints_and_operators() -> Result<()> {
        let pg = "  SELECT   '北京  🪴'  AS \"姓 名\", -- 备注\r\n  'one'\n 'two', $tag$ -- \
                  literal \n content $tag$, a - -5, :user_id /* note */ FROM   data; ";
        let result = minify(pg, &Db::Postgres)?;
        assert_eq!(
            result,
            "SELECT '北京  🪴' AS \"姓 名\",'one'\n'two',$tag$ -- literal \n content $tag$,a - \
             -5,:user_id FROM data;"
        );
        assert_eq!(minify(&result, &Db::Postgres)?, result);
        let mysql = "SELECT  /*+ MAX_EXECUTION_TIME(50) */ a, b, '/*ignored*/' # note\n FROM \
                     my_table  /*! WHERE a = ' =  x' */ ;";
        assert_eq!(
            minify(mysql, &Db::Mysql)?,
            "SELECT /*+ MAX_EXECUTION_TIME(50) */ a,b,'/*ignored*/' FROM my_table /*! WHERE a = ' \
             =  x' */;"
        );
        assert_eq!(
            minify("SELECT  [a   b]  FROM [table  name]", &Db::SqlServer)?,
            "SELECT [a   b] FROM [table  name]"
        );
        assert!(minify("SELECT 'unfinished", &Db::Sqlite).is_err());
        assert!(minify("DELIMITER $$\nSELECT 1$$", &Db::Mysql).is_err());
        Ok(())
    }
}

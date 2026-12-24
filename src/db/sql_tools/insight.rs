use std::sync::LazyLock;

use lsp_types::{Diagnostic, DiagnosticSeverity, Position, Range as LspRange};
use regex::Regex;

use super::{refactor::Query, *};
use crate::{
    db::sql_splitter::statement_range,
    i18n::{tf, tr},
};

pub struct Symbol {
    pub origin: Range<usize>,
    pub definition: Range<usize>,
    pub occurrences: Vec<Range<usize>>,
    pub table: String,
    pub column: Option<String>,
    pub alias: Option<String>,
}

pub fn symbol(sql: &str, cursor: usize, kind: &Db) -> Option<Symbol> {
    if sql.len() > 64 * 1024 || !kind.is_sql() {
        return None;
    }
    let within = statement_range(sql, cursor, Some(kind))?;
    let text = &sql[within.clone()];
    let local = cursor.checked_sub(within.start)?;
    let query = Query::analyze(text.into(), kind).ok()?;
    let tokens = scan(text, kind).ok()?;
    let code = tokens.iter().filter(|t| !t.trivia()).collect::<Vec<_>>();
    let idx = code.iter().position(|t| {
        matches!(t.token, Token::Word(_)) && t.bytes.start <= local && local <= t.bytes.end
    })?;
    let origin = &code[idx].bytes;
    let Token::Word(name) = &code[idx].token else {
        return None;
    };
    let is_field = idx >= 2 && matches!(code[idx - 1].token, Token::Period);
    let qualifier = if is_field {
        &code[idx - 2].bytes
    } else {
        origin
    };
    let relation = query
        .tables
        .iter()
        .find(|t| t.definition == *qualifier || t.references.contains(qualifier))?;
    let adjust = |bytes: &Range<usize>| within.start + bytes.start..within.start + bytes.end;
    let mut occurrences = Vec::new();
    if is_field {
        for group in code.windows(3) {
            if matches!(group[1].token, Token::Period)
                && relation.references.contains(&group[0].bytes)
                && let Token::Word(field) = &group[2].token
                && if kind.rules().lexical.quoted_case
                    && (field.quote_style.is_some() || name.quote_style.is_some())
                {
                    field.value == name.value
                } else {
                    field.value.eq_ignore_ascii_case(&name.value)
                }
            {
                occurrences.push(adjust(&group[2].bytes));
            }
        }
    } else {
        occurrences.push(adjust(&relation.definition));
        occurrences.extend(relation.references.iter().map(&adjust));
        occurrences.sort_by_key(|r| r.start);
    }
    Some(Symbol {
        origin: adjust(origin),
        definition: adjust(&relation.definition),
        occurrences,
        column: is_field.then(|| name.value.clone()),
        table: relation.name.clone(),
        alias: relation.alias.clone(),
    })
}

fn position(sql: &str, byte: usize) -> Position {
    let before = &sql[..byte];
    let line = before.bytes().filter(|b| *b == b'\n').count();
    let col = before
        .rsplit('\n')
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count();
    Position::new(line as u32, col as u32)
}
pub fn lsp_range(sql: &str, range: Range<usize>) -> LspRange {
    LspRange::new(position(sql, range.start), position(sql, range.end))
}

/// Local parser warnings are advisory. Dialect-specific statements and
/// completed parameter scripts still go to the normal execution path.
pub fn warning(sql: &str, kind: &Db) -> Option<Diagnostic> {
    if sql.len() > 64 * 1024 || !kind.is_sql() {
        return None;
    }
    let tokens = scan(sql, kind);
    if let Ok(tokens) = &tokens {
        let first = tokens.iter().find(|t| !t.trivia())?;
        if !matches!(&first.token,Token::Word(w) if matches!(w.value.to_ascii_uppercase().as_str(),"SELECT"|"UPDATE"|"DELETE"|"INSERT"|"WITH"))
        {
            return None;
        }
        if tokens
            .iter()
            .any(|t| matches!(t.token, Token::Placeholder(_) | Token::Colon))
        {
            return None;
        }
        // The generic parser sometimes accepts a reserved clause as a
        // bare identifier after a binary operator, e.g. "price + FROM".
        let mut previous: Option<&Token> = None;
        for lexeme in tokens.iter().filter(|t| !t.trivia()) {
            if matches!(
                previous,
                Some(
                    Token::Plus
                        | Token::Minus
                        | Token::Div
                        | Token::Eq
                        | Token::Lt
                        | Token::Gt
                        | Token::LtEq
                        | Token::GtEq
                )
            ) && matches!(&lexeme.token,Token::Word(w) if w.quote_style.is_none()&&matches!(w.value.to_ascii_uppercase().as_str(),"FROM"|"WHERE"|"HAVING"|"LIMIT"))
            {
                return diagnostic(sql, lexeme.bytes.clone(), tr("运算符后缺少表达式"));
            }
            previous = Some(&lexeme.token);
        }
    }
    let err = Parser::new(kind.engine().parser())
        .with_recursion_limit(64)
        .try_with_sql(sql)
        .and_then(|mut p| p.parse_statements())
        .err()?
        .to_string();
    static AT: LazyLock<Result<Regex, regex::Error>> =
        LazyLock::new(|| Regex::new(r" at Line: ([0-9]+), Column: ([0-9]+)"));
    let Some(caps) = AT.as_ref().ok()?.captures(&err) else {
        if !err.contains("EOF") {
            return None;
        }
        let span = tokens
            .as_ref()
            .ok()?
            .iter()
            .rev()
            .find(|t| !t.trivia())?
            .bytes
            .clone();
        return diagnostic(sql, span, tr("语句结尾不完整"));
    };
    let row = caps
        .get(1)?
        .as_str()
        .parse::<usize>()
        .ok()?
        .checked_sub(1)?;
    let col = caps
        .get(2)?
        .as_str()
        .parse::<usize>()
        .ok()?
        .checked_sub(1)?;
    let mut lines = sql.split('\n');
    let start = lines.by_ref().take(row).map(|s| s.len() + 1).sum::<usize>();
    let line = lines.next()?;
    let byte = start
        + line
            .char_indices()
            .nth(col)
            .map(|(i, _)| i)
            .unwrap_or(line.len());
    let bytes = if let Some(t) = tokens.as_ref().ok().and_then(|items| {
        items
            .iter()
            .find(|t| !t.trivia() && t.bytes.contains(&byte))
    }) {
        t.bytes.clone()
    } else if let Some(next) = sql.get(byte..)?.chars().next() {
        byte..byte + next.len_utf8()
    } else {
        let last = sql.trim_end();
        last.char_indices().last()?.0..last.len()
    };
    let detail = err
        .split(" at Line:")
        .next()?
        .trim_start_matches("sql parser error: ");
    diagnostic(sql, bytes, detail)
}
fn diagnostic(sql: &str, bytes: Range<usize>, detail: &str) -> Option<Diagnostic> {
    Some(Diagnostic {
        range: lsp_range(sql, bytes),
        severity: Some(DiagnosticSeverity::WARNING),
        source: Some("Tabula SQL".into()),
        message: tf!(
            "本地语法检查 · {}",
            "Local syntax check · {}",
            detail.chars().take(220).collect::<String>()
        ),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utf16_ranges_and_scoped_usages() {
        let sql = "SELECT o.id FROM users AS o;\nSELECT '🍵', o.id FROM orders o WHERE o.id > 0;";
        let cursor = sql.rfind("o.id").unwrap();
        let name = symbol(sql, cursor, &Db::Postgres).unwrap();
        assert_eq!(name.occurrences.len(), 3);
        assert_eq!(name.table, "orders");
        assert_eq!(&sql[name.definition], "o");
        let col = symbol(sql, cursor + 2, &Db::Postgres).unwrap();
        assert_eq!(col.occurrences.len(), 2);
        assert_eq!(col.column.as_deref(), Some("id"));
        let range = lsp_range(sql, col.occurrences[0].clone());
        assert_eq!(range.start, Position::new(1, 15));
        assert_eq!(range.end, Position::new(1, 17));
        assert!(symbol(sql, sql.find("🍵").unwrap(), &Db::Postgres).is_none());
    }

    #[test]
    fn diagnostics_locate_invalid_sql_without_execution() {
        assert!(warning("SELECT '☕', 1 + FROM t", &Db::Postgres).is_some());
        assert!(warning("SELECT id FROM", &Db::Postgres).is_some());
        assert!(warning("SELECT 1 FROM items WHERE id = 3", &Db::Mysql).is_none());
        assert!(warning("SELECT :name FROM foo", &Db::Postgres).is_none());
        assert!(warning("SELECT '🌍'", &Db::Sqlite).is_none());
        assert!(warning("SELECT 1", &Db::Redis).is_none());
    }
}

use std::sync::LazyLock;

use regex::Regex;

use super::{parse::parse, refactor::Query, *};
use crate::{db::sql_splitter::statement_range, i18n::tr};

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

/// An advisory diagnostic in the original UTF-8 buffer. A suggested deletion
/// is offered only when the complete, edited statement parses successfully.
#[derive(Clone, Debug)]
pub(crate) struct Issue {
    pub(crate) bytes: Range<usize>,
    pub(crate) message: String,
    pub(crate) remove: Option<Range<usize>>,
}

/// Local parser warnings are advisory. Dialect-specific statements and
/// completed parameter scripts still go to the normal execution path.
pub(crate) fn warning(sql: &str, kind: &Db) -> Option<Issue> {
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
        let mut previous: Option<&Lexeme> = None;
        for lexeme in tokens.iter().filter(|t| !t.trivia()) {
            if let Some(operator) = previous
                && matches!(
                    operator.token,
                    Token::Plus
                        | Token::Minus
                        | Token::Div
                        | Token::Eq
                        | Token::Lt
                        | Token::Gt
                        | Token::LtEq
                        | Token::GtEq
                )
                && matches!(&lexeme.token,Token::Word(w) if w.quote_style.is_none()&&matches!(w.value.to_ascii_uppercase().as_str(),"FROM"|"WHERE"|"HAVING"|"LIMIT"))
            {
                let mut issue = diagnostic(operator.bytes.clone(), tr("运算符后缺少表达式"));
                let mut corrected = sql.to_owned();
                corrected.replace_range(operator.bytes.clone(), "");
                if parse(&corrected, kind.engine().parser(), 64).is_ok() {
                    issue.remove = Some(operator.bytes.clone());
                }
                return Some(issue);
            }
            previous = Some(lexeme);
        }
    }
    let err = parse(sql, kind.engine().parser(), 64).err()?.to_string();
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
        return Some(diagnostic(span, tr("语句结尾不完整")));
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
    Some(diagnostic(bytes, detail))
}

fn diagnostic(bytes: Range<usize>, detail: &str) -> Issue {
    Issue {
        bytes,
        remove: None,
        message: detail.chars().take(220).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_should_scope_usages_in_multibyte_statements() {
        let sql = "SELECT o.id FROM users AS o;\nSELECT '🍵', o.id FROM orders o WHERE o.id > 0;";
        let cursor = sql.rfind("o.id").unwrap();
        let name = symbol(sql, cursor, &Db::Postgres).unwrap();
        assert_eq!(name.occurrences.len(), 3);
        assert_eq!(name.table, "orders");
        assert_eq!(&sql[name.definition], "o");
        let col = symbol(sql, cursor + 2, &Db::Postgres).unwrap();
        assert_eq!(col.occurrences.len(), 2);
        assert_eq!(col.column.as_deref(), Some("id"));
        let first = sql.find("o.id FROM orders").unwrap() + 2;
        assert_eq!(col.occurrences[0], first..first + 2);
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

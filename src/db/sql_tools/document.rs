//! A bounded, local index of an editor buffer. All locations refer to the
//! original text, including comments, quoted identifiers and multibyte names.
use std::ops::Range;

use sqlparser::tokenizer::Token;

use super::{
    Lexeme,
    insight::{Issue, warning},
    names::{self, Names},
    scan, without_leading_comments,
};
use crate::{
    config::connection::DatabaseKind,
    db::sql_splitter::{named_parameters, statement_ranges},
};

pub(crate) const MAX_BYTES: usize = 64 * 1024;
const MAX_ENTRIES: usize = 2_048;
const MAX_STATEMENTS: usize = 512;
const MAX_ISSUES: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Statement,
    Cte,
    Subquery,
    Relation,
    Parameter,
}

#[derive(Debug)]
pub(crate) struct Item {
    pub(crate) kind: Kind,
    pub(crate) range: Range<usize>,
    pub(crate) label: String,
    pub(crate) depth: usize,
    pub(crate) line: usize,
}

#[derive(Debug, Default)]
pub(crate) struct Document {
    pub(crate) sql: String,
    pub(crate) outline: Vec<Item>,
    pub(crate) names: Names,
    pub(crate) issues: Vec<Issue>,
    pub(crate) limited: bool,
}

impl Document {
    pub(crate) fn analyze(sql: String, dialect: &DatabaseKind, namespace: &str) -> Self {
        if sql.len() > MAX_BYTES || !dialect.is_sql() {
            return Self {
                limited: true,
                ..Self::default()
            };
        }
        let mut doc = Self {
            sql,
            ..Self::default()
        };
        let statements = statement_ranges(&doc.sql, Some(dialect));
        doc.limited = statements.len() > MAX_STATEMENTS;
        let params = named_parameters(&doc.sql, dialect);
        // Bind values never enter the parser. A one-byte literal padded to
        // the original byte length keeps positions useful in :name scripts.
        let mut masked = doc.sql.clone();
        for range in &params {
            masked.replace_range(
                range.clone(),
                &format!("{:<width$}", "0", width = range.len()),
            );
        }
        let rules = dialect.engine().editor().names;
        let lines = doc
            .sql
            .match_indices('\n')
            .map(|(at, _)| at)
            .collect::<Vec<_>>();
        for range in statements.into_iter().take(MAX_STATEMENTS) {
            let (Some(text), Some(parsed)) =
                (doc.sql.get(range.clone()), masked.get(range.clone()))
            else {
                continue;
            };
            let start = range.start;
            let visible = without_leading_comments(text).trim_start();
            if visible.is_empty() {
                continue;
            }
            let origin = start.saturating_add(text.trim_end().len().saturating_sub(visible.len()));
            let tokens = scan(text, dialect).ok();
            // One unfinished statement must not disable navigation on either
            // side of it. Use the engine's statement boundaries for both
            // diagnostics and links, including dialect-specific batches.
            if let Some(rules) = rules
                && let Ok(names) = names::resolve(parsed, dialect, rules, namespace)
            {
                append_names(
                    &mut doc.names,
                    names,
                    start,
                    tokens.as_deref().unwrap_or_default(),
                );
            }
            let span = tokens
                .as_deref()
                .and_then(|v| {
                    v.iter()
                        .find(|t| !t.trivia() && t.bytes.start >= origin.saturating_sub(start))
                })
                .map(|t| shifted(&t.bytes, start))
                .unwrap_or_else(|| {
                    let word = visible.split_whitespace().next().unwrap_or_default();
                    origin..origin.saturating_add(word.len())
                });
            doc.outline.push(Item {
                kind: Kind::Statement,
                range: span,
                label: summary(visible),
                depth: 0,
                line: 0,
            });
            let from = params.partition_point(|p| p.end <= start);
            let named = params
                .get(from..)
                .unwrap_or_default()
                .iter()
                .take_while(|p| p.start < range.end);
            if let Some(issue) = statement_issue(text, parsed, dialect, start) {
                if doc.issues.len() < MAX_ISSUES {
                    doc.issues.push(issue);
                } else {
                    doc.limited = true;
                }
            }
            if let Some(tokens) = tokens {
                children(&mut doc.outline, text, start, &tokens);
            }
            for param in named {
                doc.outline.push(Item {
                    kind: Kind::Parameter,
                    range: param.clone(),
                    label: doc.sql.get(param.clone()).unwrap_or_default().to_owned(),
                    depth: 1,
                    line: 0,
                });
            }
        }
        doc.outline.sort_by_key(|entry| entry.range.start);
        doc.outline
            .dedup_by(|a, b| a.range == b.range && a.kind == b.kind);
        if doc.outline.len() > MAX_ENTRIES {
            doc.limited = true;
            doc.outline.truncate(MAX_ENTRIES);
        }
        for entry in &mut doc.outline {
            entry.line = lines
                .partition_point(|at| *at < entry.range.start)
                .saturating_add(1);
        }
        doc
    }
}

/// Never report a parser error on a stand-in literal or suggest an edit
/// that would touch a parameter. The unchanged spans retain their byte offsets.
fn statement_issue(
    text: &str,
    parsed: &str,
    dialect: &DatabaseKind,
    start: usize,
) -> Option<Issue> {
    let mut issue = warning(parsed, dialect)?;
    let original = |range: Range<usize>| {
        let source = text.get(range.clone())?;
        (parsed.get(range.clone())? == source).then(|| shifted(&range, start))
    };
    issue.bytes = original(issue.bytes)?;
    issue.remove = issue.remove.and_then(original);
    Some(issue)
}

/// Translate both byte ranges and the resolver's statement-local table indices.
fn append_names(document: &mut Names, mut local: Names, start: usize, tokens: &[Lexeme]) {
    let base = document.tables.len();
    for table in &mut local.tables {
        // Qualified references start at the schema. Underline the table itself.
        if table.schema.is_some() {
            let i = tokens.partition_point(|t| t.bytes.start < table.range.end);
            let mut rest = tokens.iter().skip(i).filter(|t| !t.trivia());
            if let (Some(dot), Some(name)) = (rest.next(), rest.next())
                && matches!(dot.token, Token::Period)
                && matches!(name.token, Token::Word(_))
            {
                table.range = name.bytes.clone();
            }
        }
        table.range = shifted(&table.range, start);
    }
    for field in &mut local.columns {
        field.range = shifted(&field.range, start);
        for index in &mut field.tables {
            *index = index.saturating_add(base);
        }
    }
    document.tables.extend(local.tables);
    document.columns.extend(local.columns);
    document.skipped = document.skipped.saturating_add(local.skipped);
}

fn shifted(bytes: &Range<usize>, base: usize) -> Range<usize> {
    base.saturating_add(bytes.start)..base.saturating_add(bytes.end)
}

fn summary(sql: &str) -> String {
    let text = sql.chars().take(120).collect::<String>();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn keyword(item: Option<&&Lexeme>, word: &str) -> bool {
    matches!(item.map(|t| &t.token), Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(word))
}

/// Return the declared CTE name, skipping an optional list of column names.
fn cte<'a>(before: &[&'a Lexeme]) -> Option<&'a Lexeme> {
    let mut tokens = before;
    if keyword(tokens.last(), "MATERIALIZED") {
        tokens = tokens.split_last()?.1;
        if keyword(tokens.last(), "NOT") {
            tokens = tokens.split_last()?.1;
        }
    }
    if !keyword(tokens.last(), "AS") {
        return None;
    }
    tokens = tokens.split_last()?.1;
    if matches!(tokens.last()?.token, Token::RParen) {
        let open = tokens
            .iter()
            .rposition(|t| matches!(t.token, Token::LParen))?;
        tokens = tokens.get(..open)?;
    }
    let (name, prior) = tokens.split_last()?;
    (matches!(name.token, Token::Word(_))
        && (keyword(prior.last(), "WITH")
            || keyword(prior.last(), "RECURSIVE")
            || matches!(prior.last()?.token, Token::Comma)))
    .then_some(*name)
}

/// Even a partially written statement has a useful outline. Only the parsed
/// names above can authorize a catalog jump, never these display labels.
fn children(out: &mut Vec<Item>, sql: &str, start: usize, tokens: &[Lexeme]) {
    let code = tokens.iter().filter(|t| !t.trivia()).collect::<Vec<_>>();
    let mut depth = 1usize;
    let mut statement = None;
    for (i, token) in code.iter().enumerate() {
        let next = code.get(i.saturating_add(1));
        let mut push = |kind, t: &Lexeme, label: String, depth| {
            out.push(Item {
                kind,
                range: shifted(&t.bytes, start),
                label,
                depth,
                line: 0,
            });
        };
        match &token.token {
            Token::LParen => {
                if let Some(child) = next
                    && (keyword(next, "SELECT") || keyword(next, "WITH") || keyword(next, "VALUES"))
                {
                    if let Some(name) = code.get(..i).and_then(cte) {
                        push(
                            Kind::Cte,
                            name,
                            sql.get(name.bytes.clone()).unwrap_or_default().into(),
                            depth,
                        );
                    } else {
                        let mut level = 0usize;
                        let end = code
                            .iter()
                            .skip(i.saturating_add(1))
                            .take_while(|t| t.bytes.start.saturating_sub(child.bytes.start) < 480)
                            .find(|t| match t.token {
                                Token::LParen => {
                                    level = level.saturating_add(1);
                                    false
                                }
                                Token::RParen if level == 0 => true,
                                Token::RParen => {
                                    level = level.saturating_sub(1);
                                    false
                                }
                                _ => false,
                            })
                            .map_or(sql.len(), |t| t.bytes.start);
                        push(
                            Kind::Subquery,
                            child,
                            summary(sql.get(child.bytes.start..end).unwrap_or_default()),
                            depth,
                        );
                    }
                }
                depth = depth.saturating_add(1);
            }
            Token::RParen => depth = depth.saturating_sub(1).max(1),
            Token::Word(word) if word.quote_style.is_none() => {
                let word = word.value.to_ascii_uppercase();
                if depth == 1 && matches!(word.as_str(), "SELECT" | "INSERT" | "UPDATE" | "DELETE")
                {
                    statement = Some(word.clone());
                }
                if (matches!(word.as_str(), "FROM" | "JOIN" | "UPDATE")
                    || (word == "INTO" && statement.as_deref() == Some("INSERT")))
                    && let Some(first) = next
                    && matches!(first.token, Token::Word(_))
                {
                    let mut last = *first;
                    if let Some([dot, name, ..]) = code.get(i.saturating_add(2)..)
                        && matches!(dot.token, Token::Period)
                        && matches!(name.token, Token::Word(_))
                    {
                        last = name;
                    }
                    let label = sql
                        .get(first.bytes.start..last.bytes.end)
                        .unwrap_or_default();
                    push(Kind::Relation, last, label.to_owned(), depth);
                }
            }
            Token::Placeholder(value) => push(Kind::Parameter, token, value.clone(), depth),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_index_ctes_subqueries_and_parameters_without_matching_literals() {
        let sql = "-- 🐾\nWITH a(id) AS (SELECT id FROM main.city)\nSELECT :p, 'FROM x', (SELECT \
                   max(id) FROM river) FROM a;\nSELECT 42";
        let doc = Document::analyze(sql.into(), &DatabaseKind::Sqlite, "main");
        let rows = doc
            .outline
            .iter()
            .map(|item| (item.kind, &sql[item.range.clone()], item.line))
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                (Kind::Statement, "WITH", 2),
                (Kind::Cte, "a", 2),
                (Kind::Relation, "city", 2),
                (Kind::Parameter, ":p", 3),
                (Kind::Subquery, "SELECT", 3),
                (Kind::Relation, "river", 3),
                (Kind::Relation, "a", 3),
                (Kind::Statement, "SELECT", 4),
            ]
        );
        assert_eq!(
            doc.names
                .tables
                .iter()
                .map(|t| &sql[t.range.clone()])
                .collect::<Vec<_>>(),
            ["city", "river"]
        );
        assert!(doc.issues.is_empty());
    }

    #[test]
    fn test_should_keep_catalog_links_on_both_sides_of_an_unfinished_statement() {
        let sql = "SELECT a.id FROM main.city a WHERE a.name = :name;\nSELECT '🍵' FROM ( \
                   ;\nSELECT r.name, c.id FROM main.river r JOIN main.city c ON r.city_id = c.id";
        let doc = Document::analyze(sql.into(), &DatabaseKind::Sqlite, "main");
        assert_eq!(doc.issues.len(), 1);
        let table_at = |needle: &str| {
            let offset = sql.find(needle)? + 2;
            let column = doc.names.columns.iter().find(|c| c.range.start == offset)?;
            let [i] = column.tables.as_slice() else {
                return None;
            };
            let table = doc.names.tables.get(*i)?;
            Some((sql.get(table.range.clone())?, table.range.start))
        };
        assert_eq!(table_at("a.id"), Some(("city", sql.find("city").unwrap())));
        assert_eq!(
            table_at("r.name"),
            Some(("river", sql.find("river").unwrap()))
        );
        assert_eq!(
            table_at("c.id"),
            Some(("city", sql.find("city c").unwrap()))
        );
    }

    #[test]
    fn test_should_fix_an_operator_without_rewriting_named_parameters() {
        let sql = "SELECT '🍵';\nWITH chosen AS (SELECT id FROM city WHERE name = :城市)\nSELECT \
                   id + FROM chosen WHERE id BETWEEN @low AND {{upper}} AND id <> $skip";
        let doc = Document::analyze(sql.into(), &DatabaseKind::Sqlite, "main");
        assert_eq!(doc.issues.len(), 1);
        let issue = &doc.issues[0];
        let remove = issue.remove.clone().unwrap();
        assert_eq!(issue.bytes, remove);
        assert_eq!(&sql[remove.clone()], "+");
        let mut edited = sql.to_owned();
        edited.replace_range(remove, "");
        assert_eq!(edited, sql.replace('+', ""));
        let fixed = Document::analyze(edited, &DatabaseKind::Sqlite, "main");
        assert!(fixed.issues.is_empty());
        let parameters = fixed
            .outline
            .iter()
            .filter(|item| item.kind == Kind::Parameter)
            .map(|item| &fixed.sql[item.range.clone()])
            .collect::<Vec<_>>();
        assert_eq!(parameters, [":城市", "@low", "{{upper}}", "$skip"]);
    }

    #[test]
    fn test_should_rebase_syntax_issues_and_only_offer_parseable_edits() {
        let sql = "SELECT '中文'; SELECT id + FROM city;\nSELECT FROM (";
        let doc = Document::analyze(sql.into(), &DatabaseKind::Sqlite, "main");
        assert_eq!(doc.issues.len(), 2);
        let first = &doc.issues[0];
        assert_eq!(first.bytes, first.remove.clone().unwrap());
        assert_eq!(&sql[first.bytes.clone()], "+");
        assert!(doc.issues[1].bytes.start > first.bytes.end);
        assert!(doc.issues[1].remove.is_none());
    }
}

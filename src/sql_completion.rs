use std::{cell::RefCell, collections::BTreeMap, ops::Range as Bytes, rc::Rc, sync::Arc};

use anyhow::Result;
use gpui_kit::{
    App, Task, Window,
    component::input::{CompletionProvider, EditorState, Rope, RopeExt as _},
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Range, TextEdit,
};
use parking_lot::Mutex;

use crate::{config::connection::DatabaseKind, db::schema::TableSchema};

mod navigation;
pub(crate) use navigation::{Navigation, Source, Target};

/// GPUI's in-process providers use rope character columns even for LSP
/// types. Use its own conversion in both directions, including non-BMP text.
pub(crate) fn editor_range(rope: &Rope, bytes: Bytes<usize>) -> Range {
    Range::new(
        rope.offset_to_position(bytes.start),
        rope.offset_to_position(bytes.end),
    )
}

pub struct SqlCompletionProvider {
    tables: Arc<Mutex<Vec<String>>>,
    schemas: RefCell<BTreeMap<String, Rc<TableSchema>>>,
    kind: RefCell<DatabaseKind>,
}

impl SqlCompletionProvider {
    pub fn new(tables: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            tables,
            schemas: RefCell::default(),
            kind: RefCell::default(),
        }
    }

    pub fn set_kind(&self, kind: DatabaseKind) {
        self.kind.replace(kind);
    }

    pub fn cache_schema(&self, table: &TableSchema) {
        // The inspector needs keys and indexes, not a copy of a potentially
        // very large CREATE statement.
        let schema = TableSchema {
            name: table.name.clone(),
            columns: table.columns.clone(),
            indexes: table.indexes.clone(),
            foreign_keys: table.foreign_keys.clone(),
            ddl: String::new(),
        };
        self.schemas
            .borrow_mut()
            .insert(table.name.clone(), Rc::new(schema));
    }
    pub fn attach(self: &Rc<Self>, state: &mut EditorState) {
        state.lsp_mut().completion_provider = Some(self.clone());
    }
    pub fn uncached(&self, sql: &str) -> Vec<String> {
        let refs = table_references(&sql_tokens(sql));
        let known = self.tables.lock();
        let cached = self.schemas.borrow();
        let mut out = vec![];
        for (_, name) in refs {
            // Without a parsed reference we cannot verify a namespace or
            // the dialect's case folding. Only request exact local names.
            if name.contains('.') {
                continue;
            }
            if let Some(table) = known.iter().find(|t| **t == name)
                && !cached.contains_key(table)
                && !out.contains(table)
            {
                out.push(table.clone());
                if out.len() == 10 {
                    break;
                }
            }
        }
        out
    }

    pub fn clear_schemas(&self) {
        self.schemas.borrow_mut().clear();
    }
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        rope: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let text = rope.to_string();
        let mut offset = offset.min(text.len());
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        let (statement_start, statement_end) = statement_bounds(&text, offset);
        let statement = &text[statement_start..statement_end];
        let statement_offset = (offset - statement_start).min(statement.len());
        if !completion_allowed(statement, statement_offset) {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        }
        let before = &statement[..statement_offset];
        let (start, prefix, qualifier) = completion_prefix(before);
        let tokens = sql_tokens(&before[..start]);
        let is_table_keyword = |token: &String| {
            matches!(
                token.to_ascii_uppercase().as_str(),
                "FROM" | "JOIN" | "UPDATE" | "INTO"
            )
        };
        let table_context = tokens.last().is_some_and(is_table_keyword)
            || (qualifier.is_some() && tokens.iter().rev().nth(1).is_some_and(is_table_keyword));
        // The cursor often appears before its FROM clause (`SELECT u. FROM users u`).
        // Resolve aliases against the whole current statement, while keeping keyword
        // and table-position detection local to the text before the cursor.
        let refs = table_references(&sql_tokens(statement));
        let ctes = extract_ctes(statement);
        let mut choices = BTreeMap::new();
        let mut detail = BTreeMap::new();
        if table_context {
            for table in self.tables.lock().iter() {
                choices.insert(table.clone(), CompletionItemKind::CLASS);
            }
            for cte_name in ctes.keys() {
                choices.insert(cte_name.clone(), CompletionItemKind::STRUCT);
                detail.insert(cte_name.clone(), "CTE".to_owned());
            }
        } else {
            let schemas = self.schemas.borrow();
            let matched_tables = if let Some(alias) = qualifier.as_ref() {
                refs.iter()
                    .filter(|(name, table)| {
                        name.eq_ignore_ascii_case(alias) || table.eq_ignore_ascii_case(alias)
                    })
                    .map(|(_, table)| table.clone())
                    .collect::<Vec<_>>()
            } else {
                refs.iter()
                    .map(|(_, table)| table.clone())
                    .collect::<Vec<_>>()
            };
            if qualifier.is_none() {
                let editor = self.kind.borrow().engine().editor();
                for keyword in KEYWORDS.iter().chain(editor.keywords) {
                    choices.insert((*keyword).to_string(), CompletionItemKind::KEYWORD);
                }
                for function in FUNCTIONS.iter().chain(editor.functions) {
                    choices.insert((*function).to_string(), CompletionItemKind::FUNCTION);
                }
            }
            for (cte_name, cols) in &ctes {
                let matched = qualifier
                    .as_ref()
                    .is_none_or(|q| q.eq_ignore_ascii_case(cte_name));
                if matched {
                    for col in cols {
                        choices.insert(col.clone(), CompletionItemKind::FIELD);
                        detail.insert(col.clone(), format!("CTE {cte_name}"));
                    }
                }
            }
            for table in matched_tables {
                let short = table.rsplit('.').next().unwrap_or(&table);
                let columns = schemas.get(&table).or_else(|| {
                    schemas
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case(short))
                        .map(|(_, columns)| columns)
                });
                if let Some(columns) = columns {
                    for column in &columns.columns {
                        choices.insert(column.name.clone(), CompletionItemKind::FIELD);
                        detail.insert(
                            column.name.clone(),
                            format!("{table} · {}", column.data_type),
                        );
                    }
                }
            }
        }
        let range = editor_range(rope, statement_start.saturating_add(start)..offset);
        let mut ranked = choices
            .into_iter()
            .filter_map(|(label, kind)| {
                let score = fuzzy_score(&label, &prefix)?;
                Some((score, label, kind))
            })
            .collect::<Vec<_>>();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let items = ranked
            .into_iter()
            .take(100)
            .map(|(_, label, kind)| CompletionItem {
                label: label.clone(),
                kind: Some(kind),
                detail: detail.remove(&label),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range,
                    new_text: label,
                })),
                ..Default::default()
            })
            .collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _offset: usize, inserted: &str, _cx: &mut App) -> bool {
        !inserted.is_empty()
            && inserted.chars().all(|character| {
                character.is_alphanumeric()
                    || character == '_'
                    || character == '.'
                    || character.is_whitespace()
            })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum CompletionSqlState {
    Normal,
    Single,
    Double,
    Backtick,
    LineComment,
    HashComment,
    BlockComment,
    Dollar,
}

fn statement_bounds(sql: &str, cursor: usize) -> (usize, usize) {
    let bytes = sql.as_bytes();
    let cursor = cursor.min(sql.len());
    let mut start = 0;
    let mut index = 0;
    let mut state = CompletionSqlState::Normal;
    let mut dollar = String::new();
    while index < bytes.len() {
        let byte = bytes[index];
        match state {
            CompletionSqlState::Normal => {
                if byte == b'\'' {
                    state = CompletionSqlState::Single;
                } else if byte == b'"' {
                    state = CompletionSqlState::Double;
                } else if byte == b'`' {
                    state = CompletionSqlState::Backtick;
                } else if byte == b'-' && bytes.get(index + 1) == Some(&b'-') {
                    state = CompletionSqlState::LineComment;
                    index += 1;
                } else if byte == b'#' && !completion_hash_starts_operator(bytes, index) {
                    state = CompletionSqlState::HashComment;
                } else if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
                    state = CompletionSqlState::BlockComment;
                    index += 1;
                } else if let Some(end) = dollar_delimiter_end(bytes, index) {
                    dollar = sql[index..=end].to_string();
                    state = CompletionSqlState::Dollar;
                    index = end;
                } else if byte == b';' {
                    if index >= cursor {
                        return (start, index);
                    }
                    start = index + 1;
                }
            }
            CompletionSqlState::Single if byte == b'\\' => index += 1,
            CompletionSqlState::Single if byte == b'\'' => {
                if bytes.get(index + 1) == Some(&b'\'') {
                    index += 1;
                } else {
                    state = CompletionSqlState::Normal;
                }
            }
            CompletionSqlState::Double if byte == b'"' => {
                if bytes.get(index + 1) == Some(&b'"') {
                    index += 1;
                } else {
                    state = CompletionSqlState::Normal;
                }
            }
            CompletionSqlState::Backtick if byte == b'`' => {
                if bytes.get(index + 1) == Some(&b'`') {
                    index += 1;
                } else {
                    state = CompletionSqlState::Normal;
                }
            }
            CompletionSqlState::LineComment | CompletionSqlState::HashComment if byte == b'\n' => {
                state = CompletionSqlState::Normal;
            }
            CompletionSqlState::BlockComment
                if byte == b'*' && bytes.get(index + 1) == Some(&b'/') =>
            {
                state = CompletionSqlState::Normal;
                index += 1;
            }
            CompletionSqlState::Dollar if bytes[index..].starts_with(dollar.as_bytes()) => {
                index += dollar.len() - 1;
                state = CompletionSqlState::Normal;
            }
            _ => {}
        }
        index += 1;
    }
    (start, sql.len())
}

fn completion_hash_starts_operator(bytes: &[u8], index: usize) -> bool {
    bytes.get(index + 1).is_some_and(|next| {
        matches!(
            *next,
            b'>' | b'-' | b'!' | b'~' | b'@' | b'#' | b'$' | b'%' | b'^' | b'&' | b'|' | b'?'
        )
    })
}

fn dollar_delimiter_end(bytes: &[u8], index: usize) -> Option<usize> {
    if bytes.get(index) != Some(&b'$') {
        return None;
    }
    let mut end = index + 1;
    if end < bytes.len() && bytes[end] != b'$' {
        if !(bytes[end].is_ascii_alphabetic() || bytes[end] == b'_') {
            return None;
        }
        end += 1;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
    }
    (bytes.get(end) == Some(&b'$')).then_some(end)
}

fn completion_allowed(sql: &str, cursor: usize) -> bool {
    let bytes = sql.as_bytes();
    let cursor = cursor.min(bytes.len());
    let mut index = 0;
    let mut state = CompletionSqlState::Normal;
    let mut dollar = String::new();
    while index < cursor {
        let byte = bytes[index];
        match state {
            CompletionSqlState::Normal => {
                if byte == b'\'' {
                    state = CompletionSqlState::Single;
                } else if byte == b'"' {
                    state = CompletionSqlState::Double;
                } else if byte == b'`' {
                    state = CompletionSqlState::Backtick;
                } else if byte == b'-' && bytes.get(index + 1) == Some(&b'-') {
                    state = CompletionSqlState::LineComment;
                    index += 1;
                } else if byte == b'#' && !completion_hash_starts_operator(bytes, index) {
                    state = CompletionSqlState::HashComment;
                } else if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
                    state = CompletionSqlState::BlockComment;
                    index += 1;
                } else if let Some(end) = dollar_delimiter_end(bytes, index) {
                    dollar = sql[index..=end].to_string();
                    state = CompletionSqlState::Dollar;
                    index = end;
                }
            }
            CompletionSqlState::Single if byte == b'\\' => index += 1,
            CompletionSqlState::Single if byte == b'\'' => {
                if bytes.get(index + 1) == Some(&b'\'') {
                    index += 1;
                } else {
                    state = CompletionSqlState::Normal;
                }
            }
            CompletionSqlState::Double if byte == b'"' => {
                if bytes.get(index + 1) == Some(&b'"') {
                    index += 1;
                } else {
                    state = CompletionSqlState::Normal;
                }
            }
            CompletionSqlState::Backtick if byte == b'`' => {
                if bytes.get(index + 1) == Some(&b'`') {
                    index += 1;
                } else {
                    state = CompletionSqlState::Normal;
                }
            }
            CompletionSqlState::LineComment | CompletionSqlState::HashComment if byte == b'\n' => {
                state = CompletionSqlState::Normal;
            }
            CompletionSqlState::BlockComment
                if byte == b'*' && bytes.get(index + 1) == Some(&b'/') =>
            {
                state = CompletionSqlState::Normal;
                index += 1;
            }
            CompletionSqlState::Dollar if bytes[index..].starts_with(dollar.as_bytes()) => {
                index += dollar.len() - 1;
                state = CompletionSqlState::Normal;
            }
            _ => {}
        }
        index += 1;
    }
    matches!(
        state,
        CompletionSqlState::Normal | CompletionSqlState::Double | CompletionSqlState::Backtick
    )
}

fn completion_prefix(before: &str) -> (usize, String, Option<String>) {
    let start = before
        .char_indices()
        .rev()
        .find(|(_, character)| !(character.is_alphanumeric() || *character == '_'))
        .map_or(0, |(index, character)| index + character.len_utf8());
    let prefix = before[start..].to_string();
    let prior = before[..start].trim_end();
    let qualifier = prior.strip_suffix('.').map(|qualified| {
        qualified
            .char_indices()
            .rev()
            .find(|(_, character)| !(character.is_alphanumeric() || *character == '_'))
            .map_or(qualified, |(index, character)| {
                &qualified[index + character.len_utf8()..]
            })
            .to_string()
    });
    (start, prefix, qualifier)
}

pub(crate) fn sql_tokens(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index].is_ascii_whitespace()
            || matches!(bytes[index], b',' | b'(' | b')' | b'.' | b';')
        {
            index += 1;
            continue;
        }
        if bytes[index] == b'-' && bytes.get(index + 1) == Some(&b'-') {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        if bytes[index] == b'#' && !completion_hash_starts_operator(bytes, index) {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if let Some(end) = dollar_delimiter_end(bytes, index) {
            let delimiter = &bytes[index..=end];
            let content_start = end + 1;
            index = bytes[content_start..]
                .windows(delimiter.len())
                .position(|window| window == delimiter)
                .map_or(bytes.len(), |match_at| {
                    content_start + match_at + delimiter.len()
                });
            continue;
        }
        if bytes[index] == b'\'' {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\'' {
                    if bytes.get(index + 1) == Some(&b'\'') {
                        index += 2;
                    } else {
                        index += 1;
                        break;
                    }
                } else {
                    index += 1;
                }
            }
            continue;
        }

        let Some((mut identifier, next_index)) = read_identifier_segment(sql, index) else {
            let begin = index;
            index += 1;
            tokens.push(sql[begin..index].to_string());
            continue;
        };
        index = next_index;
        while bytes.get(index) == Some(&b'.') {
            let Some((segment, end)) = read_identifier_segment(sql, index + 1) else {
                break;
            };
            identifier.push('.');
            identifier.push_str(&segment);
            index = end;
        }
        tokens.push(identifier);
    }
    tokens
}

fn read_identifier_segment(sql: &str, start: usize) -> Option<(String, usize)> {
    let bytes = sql.as_bytes();
    let first = *bytes.get(start)?;
    if matches!(first, b'"' | b'`' | b'[') {
        let closing = if first == b'[' { b']' } else { first };
        let mut value = String::new();
        let mut index = start + 1;
        while index < bytes.len() {
            if bytes[index] == closing {
                if bytes.get(index + 1) == Some(&closing) {
                    value.push(closing as char);
                    index += 2;
                } else {
                    return Some((value, index + 1));
                }
            } else {
                let character = sql[index..].chars().next()?;
                value.push(character);
                index += character.len_utf8();
            }
        }
        return Some((value, index));
    }
    if first.is_ascii_whitespace() || matches!(first, b',' | b'(' | b')' | b'.' | b';' | b'\'') {
        return None;
    }
    let mut index = start;
    while index < bytes.len()
        && !bytes[index].is_ascii_whitespace()
        && !matches!(
            bytes[index],
            b',' | b'(' | b')' | b'.' | b';' | b'\'' | b'"' | b'`' | b'['
        )
    {
        index += 1;
    }
    (index > start).then(|| (sql[start..index].to_string(), index))
}

fn table_references(tokens: &[String]) -> Vec<(String, String)> {
    const BOUNDARIES: &[&str] = &[
        "WHERE", "JOIN", "LEFT", "RIGHT", "INNER", "OUTER", "ON", "GROUP", "ORDER", "LIMIT",
        "HAVING", "UNION", "SET", "VALUES",
    ];
    let mut refs = Vec::new();
    for index in 0..tokens.len() {
        if !matches!(
            tokens[index].to_ascii_uppercase().as_str(),
            "FROM" | "JOIN" | "UPDATE" | "INTO"
        ) {
            continue;
        }
        let Some(table) = tokens.get(index + 1) else {
            continue;
        };
        let alias_index = if tokens
            .get(index + 2)
            .is_some_and(|token| token.eq_ignore_ascii_case("AS"))
        {
            index + 3
        } else {
            index + 2
        };
        let alias = tokens
            .get(alias_index)
            .filter(|token| {
                !BOUNDARIES
                    .iter()
                    .any(|boundary| token.eq_ignore_ascii_case(boundary))
            })
            .cloned()
            .unwrap_or_else(|| table.clone());
        refs.push((alias, table.clone()));
    }
    refs
}

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "INNER JOIN",
    "ON",
    "AS",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS",
    "IN",
    "LIKE",
    "BETWEEN",
    "ORDER BY",
    "GROUP BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "CREATE TABLE",
    "ALTER TABLE",
    "DROP TABLE",
    "DISTINCT",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "UNION",
    "ALL",
    "ASC",
    "DESC",
];
const FUNCTIONS: &[&str] = &[
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "COALESCE",
    "NULLIF",
    "LOWER",
    "UPPER",
    "LENGTH",
    "SUBSTRING",
    "TRIM",
    "ROUND",
    "ABS",
    "NOW",
    "CURRENT_DATE",
    "CURRENT_TIMESTAMP",
];

fn fuzzy_score(candidate: &str, query: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let cand_lower = candidate.to_ascii_lowercase();
    let query_lower = query.to_ascii_lowercase();
    if cand_lower == query_lower {
        return Some(1000);
    }
    if cand_lower.starts_with(&query_lower) {
        return Some(500 - (cand_lower.len() as i32 - query_lower.len() as i32));
    }
    if cand_lower.contains(&query_lower) {
        return Some(250 - (cand_lower.len() as i32 - query_lower.len() as i32));
    }
    let mut score = 0i32;
    let mut last_match = None;
    let mut q_chars = query_lower.chars().peekable();
    for (idx, ch) in cand_lower.chars().enumerate() {
        if let Some(&target) = q_chars.peek()
            && ch == target
        {
            q_chars.next();
            let boundary_bonus = if idx == 0
                || cand_lower
                    .as_bytes()
                    .get(idx - 1)
                    .is_some_and(|b| matches!(b, b'_' | b'.' | b' '))
            {
                15
            } else {
                0
            };
            let consecutive_bonus = if last_match == Some(idx.saturating_sub(1)) {
                10
            } else {
                1
            };
            score += boundary_bonus + consecutive_bonus;
            last_match = Some(idx);
        }
    }
    q_chars.peek().is_none().then_some(score)
}

pub(crate) fn extract_ctes(statement: &str) -> BTreeMap<String, Vec<String>> {
    use sqlparser::{
        ast::{SelectItem, SetExpr, Statement},
        dialect::GenericDialect,
    };

    use crate::db::sql_tools::parse::parse;
    let mut out = BTreeMap::new();
    if !statement
        .trim_start()
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("WITH"))
    {
        return out;
    }
    let Ok(stmts) = parse(statement, &GenericDialect {}, 32) else {
        return out;
    };
    let Some(Statement::Query(query)) = stmts.first() else {
        return out;
    };
    let Some(with) = &query.with else {
        return out;
    };
    for cte in &with.cte_tables {
        let name = cte.alias.name.value.clone();
        let cols = if !cte.alias.columns.is_empty() {
            cte.alias
                .columns
                .iter()
                .map(|c| c.name.value.clone())
                .collect()
        } else if let SetExpr::Select(select) = cte.query.body.as_ref() {
            select
                .projection
                .iter()
                .filter_map(|item| match item {
                    SelectItem::ExprWithAlias { alias, .. } => Some(alias.value.clone()),
                    SelectItem::UnnamedExpr(sqlparser::ast::Expr::Identifier(id)) => {
                        Some(id.value.clone())
                    }
                    SelectItem::UnnamedExpr(sqlparser::ast::Expr::CompoundIdentifier(parts)) => {
                        parts.last().map(|id| id.value.clone())
                    }
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        out.insert(name, cols);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{extract_ctes, fuzzy_score, sql_tokens, table_references};

    #[test]
    fn table_aliases_resolve_to_their_source_tables() {
        let tokens = sql_tokens(
            "SELECT u.id FROM users AS u JOIN profiles p ON p.user_id = u.id WHERE u.active = true",
        );

        assert_eq!(
            table_references(&tokens),
            vec![
                ("u".to_string(), "users".to_string()),
                ("p".to_string(), "profiles".to_string()),
            ]
        );
    }

    #[test]
    fn test_should_rank_fuzzy_matches_and_extract_cte_columns() {
        let exact = fuzzy_score("order_items", "order_items").unwrap_or_default();
        let prefix = fuzzy_score("order_items", "order").unwrap_or_default();
        let subseq = fuzzy_score("order_items", "o_i").unwrap_or_default();
        assert!(exact > prefix && prefix > subseq);
        assert!(fuzzy_score("users", "xyz").is_none());

        let ctes = extract_ctes(
            "WITH active_users AS (SELECT u.id, u.email AS mail FROM users u) SELECT * FROM \
             active_users",
        );
        assert_eq!(
            ctes.get("active_users").map(Vec::as_slice),
            Some(&["id".to_string(), "mail".to_string()][..])
        );
    }
}

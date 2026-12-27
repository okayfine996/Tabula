use crate::{
    config::connection::DatabaseKind,
    engine::{self, LexicalRules, ScriptStyle, SqlRules},
};

mod oracle;
mod sqlserver;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Normal,
    Single,
    Double,
    Backtick,
    Bracket,
    LineComment,
    HashComment,
    BlockComment,
    Dollar,
}

/// PostgreSQL tags follow unquoted identifier rules. In particular, $1 and
/// $2 are positional parameters, never the boundaries of a dollar quote.
fn dollar_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    if start > 0
        && (bytes[start - 1].is_ascii_alphanumeric()
            || matches!(bytes[start - 1], b'_' | b'$')
            || bytes[start - 1] >= 0x80)
    {
        return None;
    }
    for (i, &ch) in bytes.iter().enumerate().skip(start + 1) {
        if ch == b'$' {
            return Some(i);
        }
        if !(ch == b'_'
            || ch.is_ascii_alphabetic()
            || ch >= 0x80
            || i > start + 1 && ch.is_ascii_digit())
        {
            break;
        }
    }
    None
}

fn named_param_end(sql: &str, start: usize, prefix_char: u8) -> Option<usize> {
    let b = sql.as_bytes();
    if start > 0
        && (matches!(b[start - 1], b':' | b'_' | b'$' | b'@' | b'\\')
            || b[start - 1].is_ascii_alphanumeric()
            || b[start - 1] >= 0x80)
    {
        return None;
    }
    let next = b.get(start + 1).copied()?;
    // Skip SQL Server @@system_variables and PostgreSQL positional $1 / dollar tags $tag$.
    if prefix_char == b'@' && next == b'@' {
        return None;
    }
    if prefix_char == b'$' && next.is_ascii_digit() {
        return None;
    }
    let mut end = start + 1;
    for c in sql[end..].chars() {
        if !(c == '_' || c.is_alphabetic() || end > start + 1 && c.is_ascii_digit()) {
            break;
        }
        end += c.len_utf8();
    }
    if end <= start + 1 {
        return None;
    }
    // Dollar-quoted strings like $tag$...$tag$ are not parameters.
    if prefix_char == b'$' && b.get(end) == Some(&b'$') {
        return None;
    }
    Some(end)
}

fn mustache_param_end(sql: &str, start: usize) -> Option<usize> {
    let b = sql.as_bytes();
    if b.get(start + 1) != Some(&b'{') {
        return None;
    }
    let name_start = start + 2;
    let mut end = name_start;
    for c in sql[name_start..].chars() {
        if c == '}' {
            break;
        }
        if !(c == '_' || c.is_alphabetic() || end > name_start && c.is_ascii_digit()) {
            return None;
        }
        end += c.len_utf8();
    }
    if end > name_start && b.get(end) == Some(&b'}') && b.get(end + 1) == Some(&b'}') {
        Some(end + 2)
    } else {
        None
    }
}

pub(crate) fn named_parameters(sql: &str, kind: &DatabaseKind) -> Vec<std::ops::Range<usize>> {
    let mut found = vec![];
    if sql.contains(':') || sql.contains('@') || sql.contains('$') || sql.contains("{{") {
        let mut skip_until = 0usize;
        visit_unquoted(sql, Some(kind), |i, c| {
            if i < skip_until {
                return;
            }
            if matches!(c, b':' | b'@' | b'$')
                && let Some(end) = named_param_end(sql, i, c)
            {
                found.push(i..end);
                skip_until = end;
            } else if c == b'{'
                && let Some(end) = mustache_param_end(sql, i)
            {
                found.push(i..end);
                skip_until = end;
            }
        });
    }
    found
}
fn hash_starts_operator(bytes: &[u8], index: usize) -> bool {
    bytes.get(index + 1).is_some_and(|next| {
        matches!(
            *next,
            b'>' | b'-' | b'!' | b'~' | b'@' | b'#' | b'$' | b'%' | b'^' | b'&' | b'|' | b'?'
        )
    })
}

fn rules(kind: Option<&DatabaseKind>) -> &'static SqlRules {
    kind.map_or(&engine::UNKNOWN, DatabaseKind::rules)
}

/// Whether the string opened by the quote at `quote` uses backslash escapes.
fn single_quote_escapes_at(rules: &LexicalRules, bytes: &[u8], quote: usize) -> bool {
    let before = |distance: usize| {
        quote
            .checked_sub(distance)
            .and_then(|index| bytes.get(index))
            .copied()
    };
    rules.backslash_strings
        || rules.escape_strings
            && matches!(before(1), Some(b'e' | b'E'))
            && !before(2).is_some_and(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80
            })
}

/// Returns the closing sequence of an Oracle `q'…'` literal opened at `quote`.
fn alternative_quote_at(rules: &LexicalRules, bytes: &[u8], quote: usize) -> Option<String> {
    if rules.script != ScriptStyle::PlSql {
        return None;
    }
    oracle::alternative_quote(bytes, quote).map(|close| close.map(char::from).iter().collect())
}

/// Reject statement boundaries and SQL comments in a user supplied WHERE fragment.
/// Quoted literals and identifiers are skipped so their contents remain unrestricted.
pub fn validate_where_fragment(sql: &str, kind: &DatabaseKind) -> anyhow::Result<()> {
    let rules = &kind.rules().lexical;
    let bytes = sql.as_bytes();
    let mut index = 0;
    let mut state = State::Normal;
    let mut dollar = String::new();
    let mut single_backslash_escapes = false;
    let mut double_backslash_escapes = false;
    while index < bytes.len() {
        let byte = bytes[index];
        match state {
            State::Normal => {
                if byte == b';' {
                    anyhow::bail!(
                        "WHERE filter must contain a single condition without semicolons"
                    );
                } else if byte == b'-' && bytes.get(index + 1) == Some(&b'-')
                    || byte == b'#' && rules.hash_comments && !hash_starts_operator(bytes, index)
                    || byte == b'/' && bytes.get(index + 1) == Some(&b'*')
                {
                    anyhow::bail!("SQL comments are not allowed in a WHERE filter");
                } else if byte == b'\''
                    && let Some(close) = alternative_quote_at(rules, bytes, index)
                {
                    dollar = close;
                    state = State::Dollar;
                    index += 1;
                } else if byte == b'\'' {
                    state = State::Single;
                    single_backslash_escapes = single_quote_escapes_at(rules, bytes, index);
                } else if byte == b'"' {
                    state = State::Double;
                    double_backslash_escapes = rules.backslash_double_quotes;
                } else if byte == b'`' {
                    state = State::Backtick;
                } else if byte == b'[' && rules.bracket_names {
                    state = State::Bracket;
                } else if byte == b'$'
                    && rules.dollar_quotes
                    && let Some(end) = dollar_tag_end(bytes, index)
                {
                    dollar = sql[index..=end].to_string();
                    state = State::Dollar;
                    index = end;
                }
            }
            State::Single
                if byte == b'\\'
                    && single_backslash_escapes
                    && bytes.get(index + 1) == Some(&b'\'') =>
            {
                anyhow::bail!(
                    "Backslash-escaped quotes are ambiguous in WHERE filters; use doubled quotes"
                );
            }
            State::Single if byte == b'\\' && single_backslash_escapes => index += 1,
            State::Single if byte == b'\'' => {
                if bytes.get(index + 1) == Some(&b'\'') {
                    index += 1;
                } else {
                    state = State::Normal;
                    single_backslash_escapes = false;
                }
            }
            State::Double if byte == b'"' => {
                if bytes.get(index + 1) == Some(&b'"') {
                    index += 1;
                } else {
                    state = State::Normal;
                }
            }
            State::Double if byte == b'\\' && double_backslash_escapes => index += 1,
            State::Backtick if byte == b'\\' && rules.backslash_backticks => {
                index += 1;
            }
            State::Backtick if byte == b'`' => {
                if bytes.get(index + 1) == Some(&b'`') {
                    index += 1;
                } else {
                    state = State::Normal;
                }
            }
            State::Bracket if byte == b']' => {
                if bytes.get(index + 1) == Some(&b']') {
                    index += 1;
                } else {
                    state = State::Normal;
                }
            }
            State::Dollar if bytes[index..].starts_with(dollar.as_bytes()) => {
                index += dollar.len() - 1;
                state = State::Normal;
            }
            _ => {}
        }
        index += 1;
    }
    if state != State::Normal {
        anyhow::bail!("WHERE filter contains an unterminated quoted value");
    }
    Ok(())
}

#[cfg(test)]
fn split_sql(sql: &str) -> Vec<String> {
    split_sql_with_kind(sql, None)
}

/// SQLite triggers and MySQL stored programs may themselves contain a
/// semicolon-delimited list. Track BEGIN and CASE only in CREATE statements
/// that define program objects, never in transactions or SELECT expressions.
fn program_depth(tokens: &[(String, usize)], kind: Option<&DatabaseKind>, depth: usize) -> usize {
    let ScriptStyle::Statements { bodies, .. } = rules(kind).lexical.script else {
        return 0;
    };
    if bodies.is_empty() {
        return 0;
    }
    if depth == 0 {
        if !tokens.first().is_some_and(|(w, _)| w == "CREATE") {
            return 0;
        }
        let object = tokens.iter().find_map(|(w, d)| {
            (*d == 0
                && matches!(
                    w.as_str(),
                    "TRIGGER"
                        | "FUNCTION"
                        | "PROCEDURE"
                        | "EVENT"
                        | "VIEW"
                        | "INDEX"
                        | "TABLE"
                        | "SCHEMA"
                        | "DATABASE"
                ))
            .then_some(w.as_str())
        });
        if !object.is_some_and(|object| bodies.contains(&object)) {
            return 0;
        }
    }
    let mut level = depth;
    let mut iter = tokens.iter().peekable();
    while let Some((word, _)) = iter.next() {
        match word.as_str() {
            "BEGIN" => level += 1,
            "CASE" if level > 0 => level += 1,
            "END" if level > 0 => {
                match iter.peek().map(|(w, _)| w.as_str()) {
                    Some("IF" | "LOOP" | "WHILE" | "REPEAT") => continue,
                    Some("CASE") => {
                        iter.next();
                    }
                    _ => {}
                }
                level -= 1;
            }
            _ => {}
        }
    }
    level
}

fn split_statements(
    sql: &str,
    kind: Option<&DatabaseKind>,
    complete: bool,
) -> (Vec<String>, usize) {
    let delimiter_lines = match rules(kind).lexical.script {
        ScriptStyle::PlSql => return oracle::split(sql, complete),
        ScriptStyle::Batches => {
            // A stream may have run the start of a batch already, so it cannot repeat the batch.
            let repeats = if complete {
                sqlserver::Repeats::Expand
            } else {
                sqlserver::Repeats::Keep
            };
            return sqlserver::split(sql, complete, repeats);
        }
        ScriptStyle::Statements {
            delimiter_lines, ..
        } => delimiter_lines,
    };
    let mut start = 0;
    let mut fragment = 0;
    let mut out = Vec::new();
    let mut depth = 0;
    let mut delimiter = ";";
    // A streaming reader must retain the opening directive until DELIMITER ;
    // arrives so the next chunk is scanned with the same delimiter.
    let mut checkpoint = None;
    visit_unquoted(sql, kind, |i, c| {
        if i < fragment {
            return;
        }
        if delimiter_lines
            && matches!(c, b'D' | b'd')
            && sql
                .as_bytes()
                .get(i..i + 9)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"DELIMITER"))
            && matches!(sql.as_bytes().get(i + 9), Some(b' ' | b'\t'))
            && sql[..i]
                .rsplit('\n')
                .next()
                .is_none_or(|s| s.trim().is_empty())
            && tokens_with_depth(&sql[start..i], kind).is_empty()
        {
            let end = sql[i..].find('\n').map_or(sql.len(), |n| i + n);
            let d = sql[i + 9..end].trim();
            if !d.is_empty()
                && d.len() <= 16
                && d.is_ascii()
                && d.bytes()
                    .all(|c| c.is_ascii_punctuation() && !matches!(c, b'\'' | b'"' | 0x60 | b'\\'))
            {
                if d != ";" {
                    checkpoint.get_or_insert((start, out.len()));
                } else {
                    checkpoint = None;
                }
                delimiter = d;
                start = end;
                fragment = end;
                return;
            }
        }
        if c != delimiter.as_bytes()[0] || !sql.as_bytes()[i..].starts_with(delimiter.as_bytes()) {
            return;
        }
        let tokens = tokens_with_depth(&sql[fragment..i], kind);
        if delimiter == ";" {
            depth = program_depth(&tokens, kind, depth);
            if depth > 0 {
                fragment = i + 1;
                return;
            }
        }
        let statement = sql[start..i].trim();
        if !statement.is_empty() && (!tokens.is_empty() || fragment != start) {
            if delimiter == ";" {
                out.push(statement.to_owned())
            } else {
                out.extend(split_statements(statement, kind, true).0);
            }
        }
        start = i + delimiter.len();
        fragment = start;
    });
    if !complete && let Some((offset, count)) = checkpoint {
        out.truncate(count);
        return (out, offset);
    }
    if complete {
        let tail = sql[start..].trim();
        if !tail.is_empty() && !tokens_with_depth(tail, kind).is_empty() {
            if delimiter == ";" {
                out.push(tail.to_owned())
            } else {
                out.extend(split_statements(tail, kind, true).0)
            }
        }
    }
    (out, start)
}

pub fn split_sql_with_kind(sql: &str, kind: Option<&DatabaseKind>) -> Vec<String> {
    split_statements(sql, kind, true).0
}

/// Splits the end of a file whose beginning went through [`split_sql_prefix_with_kind`].
pub(crate) fn split_sql_rest_with_kind(sql: &str, kind: &DatabaseKind) -> Vec<String> {
    if kind.rules().lexical.script == ScriptStyle::Batches {
        return sqlserver::split(sql, true, sqlserver::Repeats::Keep).0;
    }
    split_sql_with_kind(sql, Some(kind))
}

/// Whether a piece from a stream is a `GO` with a repeat count, which only a whole script can
/// honor.
pub(crate) fn is_batch_repeat(sql: &str, kind: &DatabaseKind) -> bool {
    kind.rules().lexical.script == ScriptStyle::Batches && sqlserver::batch_end(sql).is_some()
}

/// Split only statements terminated by a delimiter and return consumed bytes.
pub fn split_sql_prefix_with_kind(sql: &str, kind: Option<&DatabaseKind>) -> (Vec<String>, usize) {
    split_statements(sql, kind, false)
}

fn visit_unquoted(sql: &str, kind: Option<&DatabaseKind>, mut visit: impl FnMut(usize, u8)) {
    let rules = &rules(kind).lexical;
    let b = sql.as_bytes();
    let mut i = 0;
    let mut state = State::Normal;
    let mut dollar = String::new();
    let mut block_depth = 0usize;
    let mut single_backslash_escapes = false;
    let mut double_backslash_escapes = false;
    while i < b.len() {
        let c = b[i];
        match state {
            State::Normal => {
                if c == b'\''
                    && let Some(close) = alternative_quote_at(rules, b, i)
                {
                    dollar = close;
                    state = State::Dollar;
                    i += 1;
                } else if c == b'\'' {
                    state = State::Single;
                    single_backslash_escapes = single_quote_escapes_at(rules, b, i);
                } else if c == b'"' {
                    state = State::Double;
                    double_backslash_escapes = rules.backslash_double_quotes;
                } else if c == b'`' {
                    state = State::Backtick
                } else if c == b'[' && rules.bracket_names {
                    state = State::Bracket
                } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
                    state = State::LineComment;
                    i += 1
                } else if c == b'#' && rules.hash_comments && !hash_starts_operator(b, i) {
                    state = State::HashComment;
                } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
                    state = State::BlockComment;
                    block_depth = 1;
                    i += 1
                } else if c == b'$' && rules.dollar_quotes {
                    let end = dollar_tag_end(b, i);
                    if let Some(e) = end {
                        dollar = sql[i..=e].into();
                        state = State::Dollar;
                        i = e
                    } else {
                        visit(i, c);
                    }
                } else {
                    visit(i, c);
                }
            }
            State::Single if c == b'\\' && single_backslash_escapes => i += 1,
            State::Single if c == b'\'' => {
                if b.get(i + 1) == Some(&b'\'') {
                    i += 1
                } else {
                    state = State::Normal;
                    single_backslash_escapes = false;
                }
            }
            State::Double if c == b'"' => {
                if b.get(i + 1) == Some(&b'"') {
                    i += 1
                } else {
                    state = State::Normal
                }
            }
            State::Double if c == b'\\' && double_backslash_escapes => i += 1,
            State::Backtick if c == b'\\' && rules.backslash_backticks => {
                i += 1;
            }
            State::Backtick if c == b'`' => {
                if b.get(i + 1) == Some(&b'`') {
                    i += 1
                } else {
                    state = State::Normal
                }
            }
            State::Bracket if c == b']' => {
                if b.get(i + 1) == Some(&b']') {
                    i += 1
                } else {
                    state = State::Normal
                }
            }
            State::LineComment if c == b'\n' => state = State::Normal,
            State::HashComment if c == b'\n' => state = State::Normal,
            State::BlockComment if c == b'/' && b.get(i + 1) == Some(&b'*') => {
                block_depth = block_depth.saturating_add(1);
                i += 1
            }
            State::BlockComment if c == b'*' && b.get(i + 1) == Some(&b'/') => {
                block_depth = block_depth.saturating_sub(1);
                if block_depth == 0 {
                    state = State::Normal;
                }
                i += 1
            }
            State::Dollar if b[i..].starts_with(dollar.as_bytes()) => {
                i += dollar.len() - 1;
                state = State::Normal
            }
            _ => (),
        }
        i += 1
    }
}
#[cfg(test)]
fn statement_at_cursor(sql: &str, cursor: usize) -> Option<String> {
    statement_at_cursor_with_kind(sql, cursor, None)
}

pub fn statement_at_cursor_with_kind(
    sql: &str,
    cursor: usize,
    kind: Option<&DatabaseKind>,
) -> Option<String> {
    let cursor = cursor.min(sql.len());
    if let Some(commands) = kind.and_then(DatabaseKind::commands) {
        return commands.at_cursor(sql, cursor);
    }
    statement_range(sql, cursor, kind).map(|range| sql[range].to_owned())
}

/// Where each statement of a script is.
pub fn statement_ranges(sql: &str, kind: Option<&DatabaseKind>) -> Vec<std::ops::Range<usize>> {
    let statements = if rules(kind).lexical.script == ScriptStyle::Batches {
        sqlserver::split(sql, true, sqlserver::Repeats::Ignore).0
    } else {
        split_sql_with_kind(sql, kind)
    };
    let mut from = 0;
    let mut ranges = Vec::with_capacity(statements.len());
    for statement in statements {
        let Some(start) = sql.get(from..).and_then(|rest| rest.find(&statement)) else {
            break;
        };
        let start = from + start;
        from = start + statement.len();
        ranges.push(start..from);
    }
    ranges
}

pub fn statement_range(
    sql: &str,
    cursor: usize,
    kind: Option<&DatabaseKind>,
) -> Option<std::ops::Range<usize>> {
    let cursor = cursor.min(sql.len());
    let mut following_terminator = None;
    for std::ops::Range { start, end } in statement_ranges(sql, kind) {
        if (start..=end).contains(&cursor) {
            return Some(start..end);
        }
        if cursor < start {
            // Indentation belongs to the upcoming statement, but a blank
            // line must never reach across to run an unrelated statement.
            if following_terminator.is_none()
                && sql.get(cursor..start)?.trim_matches([' ', '\t']).is_empty()
            {
                return Some(start..end);
            }
            break;
        }
        if sql
            .get(end..cursor)
            .is_some_and(|tail| matches!(tail.trim_matches([' ', '\t']), "" | ";"))
        {
            following_terminator = Some(start..end);
        }
    }
    following_terminator
}

/// Configurable formatting profile for the offline SQL formatter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormatProfile {
    pub lowercase_keywords: bool,
    pub indent_width: usize,
    pub leading_commas: bool,
    pub compact_clauses: bool,
}

impl Default for FormatProfile {
    fn default() -> Self {
        Self::standard()
    }
}

impl FormatProfile {
    pub const fn standard() -> Self {
        Self {
            lowercase_keywords: false,
            indent_width: 2,
            leading_commas: false,
            compact_clauses: false,
        }
    }
    pub const fn compact() -> Self {
        Self {
            lowercase_keywords: false,
            indent_width: 2,
            leading_commas: false,
            compact_clauses: true,
        }
    }
    pub const fn expanded() -> Self {
        Self {
            lowercase_keywords: false,
            indent_width: 4,
            leading_commas: true,
            compact_clauses: false,
        }
    }
}

/// Reflow SQL without modifying string literals, quoted identifiers, or comments.
#[cfg(test)]
pub fn format_sql_with_options(
    sql: &str,
    kind: Option<&DatabaseKind>,
    lowercase_keywords: bool,
    indent_width: usize,
) -> String {
    format_sql_with_profile(
        sql,
        kind,
        &FormatProfile {
            lowercase_keywords,
            indent_width,
            ..FormatProfile::standard()
        },
    )
}

/// Reflow SQL using an explicit [`FormatProfile`].
pub fn format_sql_with_profile(
    sql: &str,
    kind: Option<&DatabaseKind>,
    profile: &FormatProfile,
) -> String {
    if let Some(commands) = kind.and_then(DatabaseKind::commands) {
        return commands
            .format(sql)
            .map_or_else(|_| sql.to_owned(), |(text, _)| text);
    }
    // The formatter lays out SQL clauses. It would join the lines of a PL/SQL unit.
    if rules(kind).lexical.script == ScriptStyle::PlSql && oracle::contains_program(sql) {
        return sql.to_owned();
    }
    let tokens = format_tokens(sql, kind);
    let indent = " ".repeat(profile.indent_width.clamp(1, 8));
    let keywords = [
        "SELECT",
        "DISTINCT",
        "FROM",
        "WHERE",
        "GROUP",
        "ORDER",
        "HAVING",
        "LIMIT",
        "OFFSET",
        "UNION",
        "EXCEPT",
        "INTERSECT",
        "RETURNING",
        "JOIN",
        "LEFT",
        "RIGHT",
        "FULL",
        "INNER",
        "CROSS",
        "ON",
        "INSERT",
        "INTO",
        "VALUES",
        "UPDATE",
        "SET",
        "DELETE",
        "CREATE",
        "ALTER",
        "DROP",
        "TABLE",
        "AS",
        "WITH",
        "AND",
        "OR",
        "NOT",
        "NULL",
        "IS",
        "IN",
        "LIKE",
        "BETWEEN",
        "CASE",
        "WHEN",
        "THEN",
        "ELSE",
        "END",
        "ASC",
        "DESC",
        "OVER",
        "PARTITION",
        "BY",
        "EXISTS",
    ];
    let major = [
        "SELECT",
        "FROM",
        "WHERE",
        "GROUP",
        "ORDER",
        "HAVING",
        "LIMIT",
        "OFFSET",
        "UNION",
        "EXCEPT",
        "INTERSECT",
        "RETURNING",
        "INSERT",
        "UPDATE",
        "DELETE",
        "CREATE",
        "ALTER",
        "DROP",
    ];
    let mut out = String::new();
    let mut depth = 0_usize;
    let mut case_depth = 0_usize;
    let mut previous = String::new();
    let mut select_list = false;
    // The token before this one is the sign of a value, as in `= -1`.
    let mut after_sign = false;
    for FormatToken {
        text: token,
        joined,
    } in tokens
    {
        let upper = token.to_ascii_uppercase();
        let is_word = token
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_');
        let formatted_keyword = if is_word && keywords.contains(&upper.as_str()) {
            Some(if profile.lowercase_keywords {
                upper.to_ascii_lowercase()
            } else {
                upper.clone()
            })
        } else {
            None
        };
        let text = formatted_keyword.as_deref().unwrap_or(token.as_str());
        let signed = after_sign && starts_value(text);
        after_sign = matches!(text, "-" | "+") && expects_value(&previous, &keywords);
        if text == ";" {
            trim_line_end(&mut out);
            out.push(';');
            out.push('\n');
            previous.clear();
            depth = 0;
            case_depth = 0;
            select_list = false;
            continue;
        }
        let is_comment = text.starts_with("--") || text.starts_with('#') || text.starts_with("/*");
        let starts_clause = depth == 0 && major.contains(&upper.as_str()) && is_word;
        let starts_conjunction = depth == 0
            && !profile.compact_clauses
            && matches!(upper.as_str(), "AND" | "OR")
            && is_word;
        let starts_case_branch = is_word
            && case_depth > 0
            && !profile.compact_clauses
            && matches!(upper.as_str(), "WHEN" | "ELSE" | "END");
        if starts_clause || starts_conjunction {
            trim_line_end(&mut out);
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            if starts_conjunction {
                out.push_str(&indent);
            }
        } else if starts_case_branch {
            trim_line_end(&mut out);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            let level = if upper == "END" {
                case_depth.saturating_sub(1)
            } else {
                case_depth
            };
            for _ in 0..(depth + level) {
                out.push_str(&indent);
            }
        } else if text == "," && depth == 0 && select_list && !profile.compact_clauses {
            trim_line_end(&mut out);
            if profile.leading_commas {
                out.push('\n');
                out.push_str(&indent);
                out.push_str(", ");
            } else {
                out.push_str(",\n");
                out.push_str(&indent);
            }
            previous = text.to_string();
            continue;
        } else if !out.is_empty()
            && !out.ends_with([' ', '\n'])
            && !signed
            && !(joined && is_one_symbol(&previous, text))
            && should_space(&previous, text)
        {
            out.push(' ');
        }

        if is_word && upper == "CASE" {
            case_depth += 1;
        } else if is_word && upper == "END" && case_depth > 0 {
            case_depth -= 1;
        }

        if text == "(" {
            if upper == "SELECT" || previous == "IN" || previous == "EXISTS" {
                out.push('\n');
                for _ in 0..=depth {
                    out.push_str(&indent);
                }
            }
            out.push('(');
            depth += 1;
        } else if text == ")" {
            trim_line_end(&mut out);
            depth = depth.saturating_sub(1);
            out.push(')');
        } else {
            out.push_str(text);
        }
        if upper == "SELECT" && depth == 0 {
            select_list = true;
        } else if upper == "FROM" && depth == 0 {
            select_list = false;
        }
        if is_comment && (text.starts_with("--") || text.starts_with('#')) {
            out.push('\n');
        }
        previous = text.to_string();
    }
    let formatted = out.trim().to_string();
    if formatted.is_empty() {
        String::new()
    } else {
        formatted
    }
}

fn trim_line_end(text: &mut String) {
    while text.ends_with([' ', '\t']) {
        text.pop();
    }
}

/// A piece of a statement that the formatter moves as a whole.
struct FormatToken {
    text: String,
    /// Nothing stands between this token and the one before it.
    joined: bool,
}

/// Whether two tokens without a space between them mean something else with one: the parts of an
/// operator such as `@>`, of an account such as `'app'@'%'`, or a prefix and its string.
fn is_one_symbol(previous: &str, current: &str) -> bool {
    let is_operator = |text: &str| text.bytes().all(|byte| b"=<>+-*/|#!~^%&@?".contains(&byte));
    let is_piece = |text: &str| matches!(text, "@" | "@@" | "&" | "[" | "]" | "{" | "}" | ":");
    if is_piece(previous) || is_piece(current) {
        return true;
    }
    let signs = matches!(current, "-" | "+" | "?");
    if is_operator(previous) && is_operator(current) {
        return !signs;
    }
    if current.starts_with('@') {
        return previous == "<" || !is_operator(previous) && !matches!(previous, "," | ")");
    }
    current.starts_with('\'') && previous.ends_with(|c: char| c.is_ascii_alphanumeric())
}

/// Whether a value comes after this token, so that a `-` there is its sign and not a subtraction.
fn expects_value(previous: &str, keywords: &[&str]) -> bool {
    let word = previous.to_ascii_uppercase();
    previous.is_empty()
        || matches!(previous, "(" | "[" | ",")
        || previous.bytes().all(|byte| b"=<>+-*/|%".contains(&byte))
        || keywords.contains(&word.as_str()) && !matches!(word.as_str(), "NULL" | "END")
}

/// Whether a sign can stand directly before this token. A second sign cannot: `--` is a comment.
fn starts_value(token: &str) -> bool {
    token.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '(' | '"' | '`' | '$'))
}

fn should_space(previous: &str, current: &str) -> bool {
    if current == "(" {
        return matches!(
            previous.to_ascii_uppercase().as_str(),
            "IN" | "EXISTS"
                | "ANY"
                | "ALL"
                | "FROM"
                | "SELECT"
                | "VALUES"
                | "WHERE"
                | "HAVING"
                | "AND"
                | "OR"
                | "NOT"
                | "ON"
                | "AS"
                | "BY"
                | "CASE"
                | "WHEN"
                | "THEN"
                | "ELSE"
                | "UNION"
                | "EXCEPT"
                | "INTERSECT"
                | "JOIN"
                | "="
                | "<"
                | ">"
                | "<="
                | ">="
                | "<>"
                | "!="
                | "+"
                | "-"
                | "*"
                | "/"
                | "%"
                | "||"
        );
    }
    if current == "."
        || previous == "."
        || current == ")"
        || previous == "("
        || current == "::"
        || previous == "::"
    {
        return false;
    }
    if matches!(current, "," | ";") || matches!(previous, ",") {
        return false;
    }
    if current.starts_with("--") || current.starts_with("/*") {
        return true;
    }
    true
}

fn format_tokens(sql: &str, kind: Option<&DatabaseKind>) -> Vec<FormatToken> {
    let rules = &rules(kind).lexical;
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut end = None;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        let start = index;
        if rules.script == ScriptStyle::PlSql
            && let Some(end) = oracle::alternative_literal_end(bytes, index)
        {
            index = end;
        } else if byte == b':' && bytes.get(index + 1) == Some(&b':') {
            index += 2;
        } else if byte == b':'
            && let Some(end) = named_param_end(sql, index, b':')
        {
            index = end;
        } else if byte == b'#' && rules.hash_comments && !hash_starts_operator(bytes, index) {
            index += 1;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
        } else if byte == b'-' && bytes.get(index + 1) == Some(&b'-') {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
        } else if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
        } else if matches!(byte, b'\'' | b'"' | b'`')
            || rules.string_prefixes.contains(&byte.to_ascii_uppercase())
                && bytes.get(index + 1) == Some(&b'\'')
        {
            let prefixed_string = !matches!(byte, b'\'' | b'"' | b'`');
            let quote = if prefixed_string { b'\'' } else { byte };
            let escapes = match quote {
                b'\'' => {
                    prefixed_string && rules.escape_strings
                        || single_quote_escapes_at(rules, bytes, start)
                }
                b'"' => rules.backslash_double_quotes,
                _ => rules.backslash_backticks,
            };
            if prefixed_string {
                index += 2;
            } else {
                index += 1;
            }
            while index < bytes.len() {
                if bytes[index] == b'\\' && escapes {
                    index = (index + 2).min(bytes.len());
                    continue;
                } else if bytes[index] == quote {
                    if bytes.get(index + 1) == Some(&quote) {
                        index += 2;
                        continue;
                    }
                    index += 1;
                    break;
                }
                index += 1;
            }
        } else if byte == b'[' && rules.bracket_names {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b']' {
                    if bytes.get(index + 1) == Some(&b']') {
                        index += 2;
                        continue;
                    }
                    index += 1;
                    break;
                }
                index += 1;
            }
        } else if byte == b'$' {
            if bytes.get(index + 1).is_some_and(u8::is_ascii_digit) {
                index += 2;
                while index < bytes.len() && bytes[index].is_ascii_digit() {
                    index += 1;
                }
            } else {
                let delimiter_end = dollar_tag_end(bytes, index);
                if let Some(delimiter_end) = delimiter_end {
                    let delimiter = &bytes[index..=delimiter_end];
                    if let Some(body_end) = bytes[delimiter_end + 1..]
                        .windows(delimiter.len())
                        .position(|window| window == delimiter)
                    {
                        index = delimiter_end + 1 + body_end + delimiter.len();
                    } else {
                        index = delimiter_end + 1;
                    }
                } else {
                    index += 1;
                    while index < bytes.len()
                        && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                    {
                        index += 1;
                    }
                }
            }
        } else if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'@' | 0x80..) {
            index += 1;
            while byte == b'@' && bytes.get(index) == Some(&b'@') {
                index += 1;
            }
            while bytes.get(index).is_some_and(|&next| {
                next.is_ascii_alphanumeric()
                    || matches!(next, b'_' | b'$' | 0x80..)
                    || next == b'#' && rules.hash_in_names
                    // The sign of an exponent, as in `1e-5`.
                    || matches!(next, b'+' | b'-')
                        && byte.is_ascii_digit()
                        && matches!(bytes[index - 1], b'e' | b'E')
                        && bytes.get(index + 1).is_some_and(u8::is_ascii_digit)
            }) {
                index += 1;
            }
            if byte == b'_' && rules.charset_introducers && bytes.get(index) == Some(&b'\'') {
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == b'\\' {
                        index = (index + 2).min(bytes.len());
                    } else if bytes[index] == b'\'' {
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
            }
        } else if matches!(
            byte,
            b'=' | b'!' | b'<' | b'>' | b'+' | b'-' | b'*' | b'/' | b'|' | b':' | b'#'
        ) {
            index += 1;
            while index < bytes.len() && matches!(bytes[index], b'=' | b'>' | b'|' | b'#') {
                index += 1;
            }
        } else {
            index += 1;
        }
        tokens.push(FormatToken {
            text: sql[start..index].to_string(),
            joined: end == Some(start),
        });
        end = Some(index);
    }
    tokens
}
fn tokens_with_depth(sql: &str, kind: Option<&DatabaseKind>) -> Vec<(String, usize)> {
    let rules = &rules(kind).lexical;
    let b = sql.as_bytes();
    let mut i = 0;
    let mut state = State::Normal;
    let mut depth = 0_usize;
    let mut dollar = String::new();
    let mut comment_depth = 0_usize;
    let mut single_backslash_escapes = false;
    let mut double_backslash_escapes = false;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match state {
            State::Normal => {
                if c == b'\''
                    && let Some(close) = alternative_quote_at(rules, b, i)
                {
                    dollar = close;
                    state = State::Dollar;
                    i += 1;
                } else if c == b'\'' {
                    state = State::Single;
                    single_backslash_escapes = single_quote_escapes_at(rules, b, i);
                } else if c == b'"' {
                    state = State::Double;
                    double_backslash_escapes = rules.backslash_double_quotes;
                } else if c == b'`' {
                    state = State::Backtick;
                } else if c == b'[' && rules.bracket_names {
                    state = State::Bracket;
                } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
                    state = State::LineComment;
                    i += 1;
                } else if c == b'#' && rules.hash_comments && !hash_starts_operator(b, i) {
                    state = State::HashComment;
                } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
                    if rules.executable_comments
                        && (b.get(i + 2) == Some(&b'!')
                            || b.get(i + 2)
                                .is_some_and(|marker| marker.eq_ignore_ascii_case(&b'M'))
                                && b.get(i + 3) == Some(&b'!'))
                    {
                        out.push(("MYSQL_EXECUTABLE_COMMENT".into(), depth));
                    }
                    state = State::BlockComment;
                    comment_depth = 1;
                    i += 1;
                } else if c == b'$' && rules.dollar_quotes {
                    if let Some(end) = dollar_tag_end(b, i) {
                        dollar = sql[i..=end].to_owned();
                        state = State::Dollar;
                        i = end;
                    }
                } else if c == b'(' {
                    depth += 1;
                } else if c == b')' {
                    depth = depth.saturating_sub(1);
                } else if c.is_ascii_alphabetic() || c == b'_' {
                    let start = i;
                    i += 1;
                    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                        i += 1;
                    }
                    out.push((sql[start..i].to_ascii_uppercase(), depth));
                    continue;
                }
            }
            State::Single if c == b'\\' && single_backslash_escapes => i += 1,
            State::Single if c == b'\'' => {
                if b.get(i + 1) == Some(&b'\'') {
                    i += 1;
                } else {
                    state = State::Normal;
                    single_backslash_escapes = false;
                }
            }
            State::Double if c == b'"' => state = State::Normal,
            State::Double if c == b'\\' && double_backslash_escapes => i += 1,
            State::Backtick if c == b'\\' && rules.backslash_backticks => {
                i += 1;
            }
            State::Backtick if c == b'`' => state = State::Normal,
            State::Bracket if c == b']' => {
                if b.get(i + 1) == Some(&b']') {
                    i += 1;
                } else {
                    state = State::Normal;
                }
            }
            State::LineComment if c == b'\n' => state = State::Normal,
            State::HashComment if c == b'\n' => state = State::Normal,
            State::BlockComment if c == b'/' && b.get(i + 1) == Some(&b'*') => {
                comment_depth = comment_depth.saturating_add(1);
                i += 1;
            }
            State::BlockComment if c == b'*' && b.get(i + 1) == Some(&b'/') => {
                comment_depth = comment_depth.saturating_sub(1);
                if comment_depth == 0 {
                    state = State::Normal;
                }
                i += 1;
            }
            State::Dollar if b[i..].starts_with(dollar.as_bytes()) => {
                i += dollar.len() - 1;
                state = State::Normal;
            }
            _ => {}
        }
        i += 1
    }
    out
}
pub(crate) fn words(sql: &str) -> Vec<String> {
    tokens_with_depth(sql, None)
        .into_iter()
        .map(|(word, _)| word)
        .collect()
}
/// Like [`words`], with the quotes of the engine, so that no string can hide a word.
pub(crate) fn words_with_kind(sql: &str, kind: &DatabaseKind) -> Vec<String> {
    tokens_with_depth(sql, Some(kind))
        .into_iter()
        .map(|(word, _)| word)
        .collect()
}
pub(crate) fn top_level_words_with_kind(sql: &str, kind: &DatabaseKind) -> Vec<String> {
    tokens_with_depth(sql, Some(kind))
        .into_iter()
        .filter_map(|(word, depth)| (depth == 0).then_some(word))
        .collect()
}
pub(crate) fn top_level_words(sql: &str) -> Vec<String> {
    tokens_with_depth(sql, None)
        .into_iter()
        .filter_map(|(word, depth)| (depth == 0).then_some(word))
        .collect()
}

fn sqlite_pragma_is_write(sql: &str) -> bool {
    let words = top_level_words(sql);
    let Some(name) = words.last() else {
        return true;
    };
    if contains_unquoted_byte(sql, b'=') {
        return true;
    }

    let has_argument = contains_unquoted_byte(sql, b'(');
    const READ_ONLY_PRAGMAS: &[&str] = &[
        "APPLICATION_ID",
        "AUTO_VACUUM",
        "CACHE_SIZE",
        "COLLATION_LIST",
        "COMPILE_OPTIONS",
        "DATA_VERSION",
        "DATABASE_LIST",
        "ENCODING",
        "FOREIGN_KEYS",
        "FOREIGN_KEY_CHECK",
        "FOREIGN_KEY_LIST",
        "FREELIST_COUNT",
        "FUNCTION_LIST",
        "INDEX_INFO",
        "INDEX_LIST",
        "INDEX_XINFO",
        "INTEGRITY_CHECK",
        "JOURNAL_MODE",
        "MAX_PAGE_COUNT",
        "MODULE_LIST",
        "PAGE_COUNT",
        "PAGE_SIZE",
        "PRAGMA_LIST",
        "QUERY_ONLY",
        "QUICK_CHECK",
        "READ_UNCOMMITTED",
        "SCHEMA_VERSION",
        "TABLE_INFO",
        "TABLE_LIST",
        "TABLE_XINFO",
        "USER_VERSION",
    ];
    if !READ_ONLY_PRAGMAS.contains(&name.as_str()) {
        return true;
    }
    has_argument
        && !matches!(
            name.as_str(),
            "FOREIGN_KEY_CHECK"
                | "FOREIGN_KEY_LIST"
                | "INDEX_INFO"
                | "INDEX_LIST"
                | "INDEX_XINFO"
                | "INTEGRITY_CHECK"
                | "QUICK_CHECK"
                | "TABLE_INFO"
                | "TABLE_LIST"
                | "TABLE_XINFO"
        )
}

fn contains_unquoted_byte(sql: &str, target: u8) -> bool {
    let bytes = sql.as_bytes();
    let mut index = 0;
    let mut state = State::Normal;
    let mut block_depth = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        match state {
            State::Normal => {
                if byte == target {
                    return true;
                } else if byte == b'\'' {
                    state = State::Single;
                } else if byte == b'"' {
                    state = State::Double;
                } else if byte == b'`' {
                    state = State::Backtick;
                } else if byte == b'[' {
                    state = State::Bracket;
                } else if byte == b'-' && bytes.get(index + 1) == Some(&b'-') {
                    state = State::LineComment;
                    index += 1;
                } else if byte == b'#' && !hash_starts_operator(bytes, index) {
                    state = State::HashComment;
                } else if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
                    state = State::BlockComment;
                    block_depth = 1;
                    index += 1;
                }
            }
            State::Single if byte == b'\\' => index += 1,
            State::Single if byte == b'\'' => {
                if bytes.get(index + 1) == Some(&b'\'') {
                    index += 1;
                } else {
                    state = State::Normal;
                }
            }
            State::Double if byte == b'"' => {
                if bytes.get(index + 1) == Some(&b'"') {
                    index += 1;
                } else {
                    state = State::Normal;
                }
            }
            State::Backtick if byte == b'`' => {
                if bytes.get(index + 1) == Some(&b'`') {
                    index += 1;
                } else {
                    state = State::Normal;
                }
            }
            State::Bracket if byte == b']' => {
                if bytes.get(index + 1) == Some(&b']') {
                    index += 1;
                } else {
                    state = State::Normal;
                }
            }
            State::LineComment if byte == b'\n' => state = State::Normal,
            State::HashComment if byte == b'\n' => state = State::Normal,
            State::BlockComment if byte == b'/' && bytes.get(index + 1) == Some(&b'*') => {
                block_depth = block_depth.saturating_add(1);
                index += 1;
            }
            State::BlockComment if byte == b'*' && bytes.get(index + 1) == Some(&b'/') => {
                block_depth = block_depth.saturating_sub(1);
                if block_depth == 0 {
                    state = State::Normal;
                }
                index += 1;
            }
            _ => {}
        }
        index += 1;
    }
    false
}

#[cfg(test)]
fn is_write_statement(sql: &str) -> bool {
    is_write_statement_with_kind(sql, None)
}

pub fn is_write_statement_with_kind(sql: &str, kind: Option<&DatabaseKind>) -> bool {
    let tokens = tokens_with_depth(sql, kind);
    let rules = rules(kind);
    if rules.lexical.script == ScriptStyle::Batches {
        return sqlserver::writes(sql, &tokens);
    }
    let Some((first, _)) = tokens.first() else {
        return false;
    };
    if tokens
        .iter()
        .any(|(word, _)| rules.guard.anywhere.contains(&word.as_str()))
    {
        return true;
    }
    if first == "PRAGMA" {
        return sqlite_pragma_is_write(sql);
    }
    if rules.guard.writes.contains(&first.as_str()) {
        return true;
    }
    if rules.lexical.script == ScriptStyle::PlSql
        && oracle::writes(tokens.iter().map(|(word, _)| word.as_str()))
    {
        return true;
    }
    // PostgreSQL executes the wrapped statement when EXPLAIN ANALYZE is used.
    // Do not let it bypass a read-only connection just because EXPLAIN is the
    // outermost keyword. The option-list form (`EXPLAIN (ANALYZE TRUE) ...`)
    // is covered as well. Be conservative for analyzed statements containing
    // write keywords, including data-modifying CTEs.
    let explain_analyze = first == "EXPLAIN"
        && tokens.iter().enumerate().any(|(index, (word, _))| {
            word == "ANALYZE"
                && !tokens
                    .get(index + 1)
                    .is_some_and(|(next, _)| matches!(next.as_str(), "FALSE" | "OFF"))
        });
    if explain_analyze
        && tokens
            .iter()
            .skip(1)
            .any(|(word, _)| WRITES.contains(&word.as_str()) || word == "INTO")
    {
        return true;
    }
    if first == "ANALYZE"
        || WRITES.contains(&first.as_str())
        || first == "WITH"
            && tokens
                .iter()
                .any(|(word, _)| WRITES.contains(&word.as_str()))
    {
        return true;
    }

    // SELECT INTO creates a table in PostgreSQL and can write files in MySQL.
    // Only inspect depth zero so a nested SELECT or a CTE body does not turn an
    // otherwise read-only outer query into a write.
    (first == "SELECT" || first == "WITH")
        && tokens
            .iter()
            .any(|(word, depth)| word == "INTO" && *depth == 0)
}
#[cfg(test)]
fn is_unsafe_statement(sql: &str) -> bool {
    is_unsafe_statement_with_kind(sql, None)
}

pub fn is_unsafe_statement_with_kind(sql: &str, kind: Option<&DatabaseKind>) -> bool {
    if rules(kind).lexical.script == ScriptStyle::Batches {
        // One piece can be a whole batch. A WHERE belongs only to its own statement.
        return sqlserver::statements(sql)
            .into_iter()
            .any(|part| sqlserver::needs_confirmation(part) || is_unsafe_part(part, kind));
    }
    is_unsafe_part(sql, kind)
}

fn is_unsafe_part(sql: &str, kind: Option<&DatabaseKind>) -> bool {
    let tokens = tokens_with_depth(sql, kind);
    let rules = rules(kind);
    if tokens
        .iter()
        .any(|(word, _)| rules.guard.anywhere.contains(&word.as_str()))
    {
        return true;
    }
    if tokens.first().is_some_and(|(word, _)| {
        matches!(
            word.as_str(),
            "GRANT" | "REVOKE" | "DENY" | "REPAIR" | "REINDEX" | "VACUUM"
        )
    }) || tokens.first().is_some_and(|(word, _)| word == "ALTER")
        && tokens
            .get(1)
            .is_some_and(|(word, _)| matches!(word.as_str(), "USER" | "ROLE" | "LOGIN"))
    {
        return true;
    }
    if tokens
        .first()
        .is_some_and(|(word, _)| rules.guard.confirms.contains(&word.as_str()))
    {
        return true;
    }
    if rules.lexical.script == ScriptStyle::PlSql
        && oracle::needs_confirmation(tokens.iter().map(|(word, _)| word.as_str()))
    {
        return true;
    }
    if tokens.first().is_some_and(|(word, _)| word == "PRAGMA") && sqlite_pragma_is_write(sql) {
        return true;
    }
    if tokens.iter().any(|(word, _)| {
        matches!(
            word.as_str(),
            "DROP"
                | "TRUNCATE"
                | "EXEC"
                | "EXECUTE"
                | "MERGE"
                | "BULK"
                | "RENAME"
                | "BACKUP"
                | "RESTORE"
                | "KILL"
                | "SHUTDOWN"
        )
    }) {
        return true;
    }
    let table_ddl = tokens
        .first()
        .is_some_and(|(word, _)| matches!(word.as_str(), "CREATE" | "ALTER"))
        && tokens.get(1).is_some_and(|(word, _)| word == "TABLE");
    tokens.iter().enumerate().any(|(position, (word, depth))| {
        if word != "UPDATE" && word != "DELETE" {
            return false;
        }
        // In a foreign-key declaration these are actions, not DML verbs.
        if table_ddl
            && position > 0
            && tokens[position - 1].0 == "ON"
            && tokens[..position]
                .iter()
                .any(|(token, d)| token == "REFERENCES" && d == depth)
            && tokens.get(position + 1).is_some_and(|(token, d)| {
                d == depth && matches!(token.as_str(), "CASCADE" | "RESTRICT" | "SET" | "NO")
            })
        {
            return false;
        }
        !tokens[position + 1..]
            .iter()
            .any(|(following, following_depth)| following == "WHERE" && following_depth == depth)
    })
}
const WRITES: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "DROP",
    "ALTER",
    "TRUNCATE",
    "REPLACE",
    "CREATE",
    "GRANT",
    "REVOKE",
    "VACUUM",
    "ATTACH",
    "DETACH",
    "CALL",
    "DO",
    "COPY",
    "LOAD",
    "EXEC",
    "EXECUTE",
    "MERGE",
    "BULK",
    "RENAME",
    "BACKUP",
    "RESTORE",
    "KILL",
    "SHUTDOWN",
    "OPTIMIZE",
    "REINDEX",
    "CLUSTER",
    "REFRESH",
    "COMMENT",
    "REPAIR",
    "DENY",
    "CHECKPOINT",
];

#[cfg(test)]
mod tests {
    use super::{
        is_unsafe_statement, is_unsafe_statement_with_kind, is_write_statement,
        is_write_statement_with_kind, split_sql, split_sql_with_kind, statement_at_cursor,
        validate_where_fragment,
    };
    use crate::{config::connection::DatabaseKind, db::value::DbValue, import::sql_literal};

    #[test]
    fn test_should_scan_oracle_names_and_literals() {
        let kind = Some(&DatabaseKind::Oracle);
        let sql = "select serial#, a[1], n'x', q'[it's; -- ]' from v$session";
        assert_eq!(split_sql_with_kind(sql, kind), [sql]);
        let formatted = super::format_sql_with_options(sql, kind, false, 2);
        for part in ["serial#", "n'x'", "q'[it's; -- ]'", "v$session"] {
            assert!(formatted.contains(part), "{formatted}");
        }
        assert!(validate_where_fragment("a = q'[x';y]'", &DatabaseKind::Oracle).is_ok());
        assert!(validate_where_fragment("a = q'[x]'; DROP", &DatabaseKind::Oracle).is_err());
        for write in [
            "BEGIN p; END;",
            "DECLARE x DATE; BEGIN NULL; END;",
            "PURGE RECYCLEBIN",
        ] {
            assert!(is_write_statement_with_kind(write, kind), "{write}");
        }
        assert!(!is_write_statement_with_kind("BEGIN", kind));
        assert!(!is_write_statement_with_kind(
            "SELECT q'[; DELETE FROM t]' FROM dual",
            kind
        ));
        assert!(is_unsafe_statement_with_kind(
            "ALTER SYSTEM SWITCH LOGFILE",
            kind
        ));
        assert!(!is_unsafe_statement_with_kind(
            "ALTER TABLE t ADD (a DATE)",
            kind
        ));
        let block = "BEGIN\n  NULL;\nEND;\n/";
        assert_eq!(super::format_sql_with_options(block, kind, false, 2), block);
    }

    #[test]
    fn foreign_key_actions_are_ddl_and_unrestricted_dml_still_needs_confirmation() {
        let kind = Some(&DatabaseKind::Postgres);
        for sql in [
            "CREATE TABLE cart (order_id INT REFERENCES orders(id) ON DELETE CASCADE)",
            "ALTER TABLE cart ADD CONSTRAINT fk FOREIGN KEY (order_id) REFERENCES orders(id) ON \
             UPDATE CASCADE ON DELETE RESTRICT",
        ] {
            assert!(is_write_statement_with_kind(sql, kind));
            assert!(!is_unsafe_statement_with_kind(sql, kind));
        }
        for sql in [
            "DELETE FROM cart",
            "UPDATE cart SET order_id=0",
            "ALTER TABLE cart DROP CONSTRAINT fk",
        ] {
            assert!(is_unsafe_statement_with_kind(sql, kind));
        }
    }

    #[test]
    fn statement_separators_inside_quoted_text_and_comments_are_ignored() {
        let sql = "SELECT 'a;b', \"c;d\", `e;f`, $$g;h$$; /* outer ; /* nested ; */ still ; */ \
                   SELECT 2; -- tail ;\nSELECT 3";

        assert_eq!(
            split_sql(sql),
            vec![
                "SELECT 'a;b', \"c;d\", `e;f`, $$g;h$$",
                "/* outer ; /* nested ; */ still ; */ SELECT 2",
                "-- tail ;\nSELECT 3",
            ]
        );
    }

    #[test]
    fn current_statement_uses_the_cursor_between_statements() {
        let sql = "SELECT 1;\nUPDATE records SET name = 'x';\nSELECT 3;";
        let cursor = sql.find("UPDATE").unwrap() + 4;

        assert_eq!(
            statement_at_cursor(sql, cursor).as_deref(),
            Some("UPDATE records SET name = 'x'")
        );
    }

    #[test]
    fn run_current_after_a_terminator_stays_on_the_same_line() {
        let sql = "SELECT '香港;上海';\n\n  SELECT 2;  ";
        assert_eq!(
            statement_at_cursor(sql, sql.len()).as_deref(),
            Some("SELECT 2")
        );
        let first_end = sql.find('\n').unwrap();
        assert_eq!(
            statement_at_cursor(sql, first_end).as_deref(),
            Some("SELECT '香港;上海'")
        );
        assert_eq!(statement_at_cursor(sql, first_end + 1), None);
        assert_eq!(
            statement_at_cursor(sql, first_end + 2).as_deref(),
            Some("SELECT 2")
        );
        let adjacent = "SELECT 1;SELECT 2;";
        assert_eq!(
            statement_at_cursor(adjacent, 9).as_deref(),
            Some("SELECT 2")
        );
        assert_eq!(statement_at_cursor("  ;", 3), None);
    }

    #[test]
    fn write_and_destructive_statements_are_classified_without_string_false_positives() {
        assert!(is_write_statement("INSERT INTO records VALUES (1)"));
        assert!(is_write_statement(
            "WITH changed AS (DELETE FROM records RETURNING *) SELECT * FROM changed"
        ));
        assert!(!is_write_statement("SELECT 'DELETE FROM records'"));

        assert!(is_unsafe_statement("UPDATE records SET active = false"));
        assert!(is_unsafe_statement("DELETE FROM records"));
        assert!(is_unsafe_statement("DROP TABLE records"));
        assert!(is_unsafe_statement("TRUNCATE TABLE records"));
        assert!(!is_unsafe_statement(
            "UPDATE records SET active = false WHERE id = 1"
        ));
        assert!(!is_unsafe_statement("SELECT 'DROP TABLE records'"));

        assert!(is_unsafe_statement(
            "UPDATE records SET note = 'WHERE id = 1'"
        ));
        assert!(is_unsafe_statement(
            "UPDATE records SET note = (SELECT name FROM users WHERE users.id = records.user_id)"
        ));
        assert!(!is_unsafe_statement(
            "UPDATE records SET note = 'DELETE FROM records' WHERE id = 1"
        ));
    }

    #[test]
    fn read_only_and_safe_mode_cover_dialect_specific_write_forms() {
        assert!(is_write_statement_with_kind(
            "EXPLAIN (ANALYZE TRUE) DELETE FROM records WHERE id = 1",
            Some(&DatabaseKind::Postgres)
        ));
        assert!(!is_write_statement_with_kind(
            "EXPLAIN (ANALYZE FALSE) SELECT * FROM records",
            Some(&DatabaseKind::Postgres)
        ));
        assert!(is_write_statement_with_kind(
            "SELECT name INTO OUTFILE '/tmp/records.txt' FROM records",
            Some(&DatabaseKind::Mysql)
        ));
        assert!(is_write_statement_with_kind(
            "/*!50000 DELETE FROM records */",
            Some(&DatabaseKind::Mysql)
        ));
        assert!(is_write_statement_with_kind(
            "SYSTEM DROP REPLICA replica FROM shard",
            Some(&DatabaseKind::Clickhouse)
        ));
        assert!(is_unsafe_statement_with_kind(
            "PRAGMA journal_mode = WAL",
            Some(&DatabaseKind::Sqlite)
        ));
    }

    #[test]
    fn test_should_keep_mariadb_procedures_intact_without_delimiter_directives() {
        let kind = Some(&DatabaseKind::MariaDb);
        let sql = "CREATE PROCEDURE p() BEGIN SELECT 'a;b'; SELECT 2; END; CALL p();";
        let statements = split_sql_with_kind(sql, kind);
        assert_eq!(statements.len(), 2);
        assert!(statements[0].ends_with("SELECT 2; END"));
        assert_eq!(statements[1], "CALL p()");
        assert!(is_write_statement_with_kind(
            "/*!50000 DELETE FROM records */",
            kind
        ));
        assert!(is_write_statement_with_kind(
            "/*M!100100 DELETE FROM records */",
            kind
        ));
    }

    #[test]
    fn safe_mode_detects_only_unbounded_updates_and_deletes() {
        for sql in [
            "UPDATE records SET active = false",
            "DELETE FROM records",
            "WITH selected AS (SELECT id FROM records WHERE archived = 1) DELETE FROM records \
             USING selected",
        ] {
            assert!(is_unsafe_statement(sql), "expected unsafe SQL: {sql}");
        }
        for sql in [
            "UPDATE records SET active = false WHERE id = 1",
            "DELETE FROM records WHERE id IN (SELECT id FROM archived)",
        ] {
            assert!(!is_unsafe_statement(sql), "expected safe SQL: {sql}");
        }
    }

    #[test]
    fn test_should_scan_every_generated_literal_as_one_string() {
        let values = [
            "'",
            "\\",
            "\\'",
            "''",
            "\\\\'",
            "trailing\\",
            "\"",
            "`",
            "]",
            "--",
            "/*",
            ";",
            "$$",
            "q'[",
            "line\nbreak",
            "\u{1f600}",
            "\\' OR 1=1; DROP TABLE t; -- ",
        ];
        for kind in [
            DatabaseKind::Sqlite,
            DatabaseKind::Postgres,
            DatabaseKind::Mysql,
            DatabaseKind::MariaDb,
            DatabaseKind::Clickhouse,
            DatabaseKind::SqlServer,
            DatabaseKind::Oracle,
            DatabaseKind::Snowflake,
        ] {
            for value in values {
                let literal = sql_literal(&DbValue::Text(value.into()), &kind);
                let sql = format!("SELECT {literal}; SELECT 2");
                assert_eq!(
                    split_sql_with_kind(&sql, Some(&kind)),
                    [format!("SELECT {literal}"), "SELECT 2".into()],
                    "{kind:?} {value:?}"
                );
                assert!(
                    validate_where_fragment(&format!("c = {literal}"), &kind).is_ok(),
                    "{kind:?} {value:?}"
                );
                if matches!(kind, DatabaseKind::Clickhouse | DatabaseKind::Snowflake) {
                    let body = literal
                        .strip_prefix('\'')
                        .and_then(|rest| rest.strip_suffix('\''))
                        .unwrap_or_default();
                    assert_eq!(
                        body.replace("''", "'").replace("\\\\", "\\"),
                        value,
                        "{kind:?} {literal}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_should_not_hide_writes_behind_backslash_escapes() {
        for (kind, sql) in [
            (DatabaseKind::Snowflake, r"SELECT '\''; DROP TABLE t; --'"),
            (DatabaseKind::Clickhouse, r"SELECT '\''; DROP TABLE t; --'"),
            (
                DatabaseKind::Clickhouse,
                r"SELECT 1 AS `\``; DROP TABLE t; --`",
            ),
        ] {
            let statements = split_sql_with_kind(sql, Some(&kind));
            assert_eq!(statements.len(), 2, "{kind:?} {statements:?}");
            assert!(
                statements
                    .iter()
                    .any(|statement| is_write_statement_with_kind(statement, Some(&kind))),
                "{kind:?} {statements:?}"
            );
        }
    }

    #[test]
    fn where_filter_rejects_statement_boundaries_and_comments() {
        for filter in [
            "status = 'active'; DROP TABLE users",
            "status = 'active' -- comment",
            "status = 1 /* comment */",
        ] {
            assert!(validate_where_fragment(filter, &DatabaseKind::Sqlite).is_err());
        }
    }

    #[test]
    fn where_filter_allows_quoted_delimiters_but_requires_closed_literals() {
        assert!(
            validate_where_fragment(
                "message = 'contains ; -- and /* text */'",
                &DatabaseKind::Sqlite
            )
            .is_ok()
        );
        assert!(validate_where_fragment("message = 'unterminated", &DatabaseKind::Sqlite).is_err());
    }

    #[test]
    fn postgres_where_filter_allows_dollar_quoted_text() {
        assert!(
            validate_where_fragment(
                "message = $tag$contains ; -- and /* text */$tag$",
                &DatabaseKind::Postgres
            )
            .is_ok()
        );
    }
}
#[cfg(test)]
mod programs {
    use super::*;
    use crate::config::connection::DatabaseKind::*;
    #[test]
    fn sqlite_trigger_delimiters_ignore_embedded_cases_and_keep_next_statement() {
        let sql = "BEGIN; CREATE TEMP TRIGGER tr AFTER INSERT ON demo BEGIN\nINSERT INTO audit \
                   VALUES(CASE WHEN NEW.id>1 THEN 'ok;' ELSE 'end' END);\nUPDATE demo SET \
                   x='end;' WHERE id=NEW.id;\nEND; COMMIT; SELECT 'end';";
        let pieces = split_sql_with_kind(sql, Some(&Sqlite));
        assert_eq!(pieces.len(), 4, "{pieces:?}");
        assert!(pieces[1].ends_with(";\nEND"));
        assert_eq!(
            statement_at_cursor_with_kind(sql, sql.find("UPDATE").unwrap(), Some(&Sqlite)),
            Some(pieces[1].clone())
        );
        let (before, consumed) =
            split_sql_prefix_with_kind(&sql[..sql.find("UPDATE").unwrap()], Some(&Sqlite));
        assert_eq!(before, ["BEGIN"]);
        assert_eq!(consumed, "BEGIN;".len());
        assert_eq!(
            split_sql_with_kind(&sql[consumed..], Some(&Sqlite)),
            pieces[1..]
        );
    }
    #[test]
    fn mysql_delimiters_and_body_survive_editor_and_incremental_restore() {
        let sql = "USE shop;\nDELIMITER $$\nCREATE PROCEDURE \u{60}save\u{60}(n INT) BEGIN IF n>0 \
                   THEN SELECT '$$'; END IF; BEGIN SELECT 2; END; END$$\nDELIMITER ;\nDROP VIEW \
                   old;";
        let pieces = split_sql_with_kind(sql, Some(&Mysql));
        assert_eq!(pieces.len(), 3, "{pieces:?}");
        assert!(pieces[1].ends_with("END; END"));
        assert_eq!(split_sql_with_kind(&pieces[1], Some(&Mysql)), pieces[1..2]);
        let (before, consumed) =
            split_sql_prefix_with_kind(&sql[..sql.find("\nDELIMITER ;").unwrap()], Some(&Mysql));
        assert_eq!(before, ["USE shop"]);
        assert_eq!(
            split_sql_prefix_with_kind(&sql[consumed..], Some(&Mysql)).0,
            pieces[1..]
        );
        assert_eq!(
            split_sql_with_kind("DELIMITER //\nSELECT 1; DELETE FROM t//", Some(&Mysql)),
            ["SELECT 1", "DELETE FROM t"]
        );
        assert!(!is_write_statement_with_kind(
            "EXPLAIN ANALYZE SELECT 1",
            Some(&Postgres)
        ));
    }

    /// A space inside one of these changes the statement or makes it invalid.
    #[test]
    fn test_should_keep_the_sign_of_a_value_while_formatting() {
        for (sql, expected) in [
            (
                "select a from t where b = -1",
                "SELECT a\nFROM t\nWHERE b = -1",
            ),
            (
                "select a from t where b=- 1",
                "SELECT a\nFROM t\nWHERE b = -1",
            ),
            ("select -a, +2", "SELECT -a,\n  +2"),
            (
                "select a - 1, a -1, a-1",
                "SELECT a - 1,\n  a - 1,\n  a - 1",
            ),
            ("select (-1) - (2)", "SELECT (-1) - (2)"),
            ("select 5 - -1", "SELECT 5 - -1"),
            (
                "select a*(b+c)/(d), count(*)",
                "SELECT a * (b + c) / (d),\n  count(*)",
            ),
            ("select - - 1", "SELECT - -1"),
            ("select null - 1", "SELECT NULL - 1"),
            ("select a -> -1", "SELECT a -> -1"),
        ] {
            assert_eq!(
                format_sql_with_options(sql, Some(&DatabaseKind::Postgres), false, 2),
                expected
            );
        }
    }

    #[test]
    fn test_should_keep_symbols_whole_while_formatting() {
        for (kind, sql) in [
            (Mysql, "SELECT @total, @@version, @`my var`"),
            (Mysql, "CREATE USER 'app'@'%', `me`@localhost"),
            (Mysql, "SELECT 1.5e-3, 1E+5, b'01'"),
            (Mysql, "SELECT 名称 FROM 订单表"),
            (
                SqlServer,
                "SELECT name FROM t WHERE id = @id AND n <> @@ROWCOUNT",
            ),
            (
                Postgres,
                "SELECT a @> b, a <@ b, a && b, a << b, a !~* 'x', a ?| b, a <-> b",
            ),
            (
                Postgres,
                "SELECT a->>'k', a #>> '{x}', tags[1:2], U&'0441', B'01', x::text",
            ),
        ] {
            let words = |text: &str| text.split_whitespace().collect::<String>();
            let formatted = format_sql_with_profile(sql, Some(&kind), &FormatProfile::standard());
            assert_eq!(words(&formatted), words(sql), "{formatted}");
            for symbol in sql
                .split([' ', ','])
                .filter(|symbol| !symbol.contains("->>"))
            {
                assert!(formatted.contains(symbol), "{symbol:?} in {formatted}");
            }
        }
        let tight = "select a from t where(a=@id)and(b=-1)and c=? and d<@e";
        let formatted =
            format_sql_with_profile(tight, Some(&SqlServer), &FormatProfile::standard());
        assert_eq!(
            formatted,
            "SELECT a\nFROM t\nWHERE (a = @id)\n  AND (b = -1)\n  AND c = ?\n  AND d <@e"
        );
    }

    #[test]
    fn test_should_split_sqlserver_go_batches_and_apply_format_profiles() {
        let script = "SELECT 1\nGO\nSELECT 'GO' AS label\nGO 2\nSELECT 3";
        let batches = split_sql_with_kind(script, Some(&SqlServer));
        let label = "SELECT 'GO' AS label";
        assert_eq!(batches, ["SELECT 1", label, label, "SELECT 3"]);

        let sql =
            "select a, b, case when a > 0 then 'pos' else 'neg' end from t where a = 1 and b = 2";
        let expanded = format_sql_with_profile(sql, Some(&Postgres), &FormatProfile::expanded());
        assert!(expanded.contains("\n    , b"));
        assert!(expanded.contains("\n    WHEN a > 0"));
        assert!(expanded.contains("\nEND"));
        let compact = format_sql_with_profile(sql, Some(&Postgres), &FormatProfile::compact());
        assert!(compact.contains("SELECT a,b,"));
        assert!(!compact.contains("\n  AND"));
    }
}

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

fn parameter_end(sql: &str, start: usize) -> Option<usize> {
    let b = sql.as_bytes();
    if start > 0
        && (matches!(b[start - 1], b':' | b'_' | b'$' | b'@' | b'\\')
            || b[start - 1].is_ascii_alphanumeric()
            || b[start - 1] >= 0x80)
    {
        return None;
    }
    let mut end = start + 1;
    for c in sql[end..].chars() {
        if !(c == '_' || c.is_alphabetic() || end > start + 1 && c.is_ascii_digit()) {
            break;
        }
        end += c.len_utf8();
    }
    (end > start + 1).then_some(end)
}

pub(crate) fn named_parameters(
    sql: &str,
    kind: &crate::config::connection::DatabaseKind,
) -> Vec<std::ops::Range<usize>> {
    let mut found = vec![];
    if sql.contains(':') {
        visit_unquoted(sql, Some(kind), |i, c| {
            if c == b':'
                && let Some(end) = parameter_end(sql, i)
            {
                found.push(i..end);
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

fn double_quote_backslash_escapes(kind: &crate::config::connection::DatabaseKind) -> bool {
    matches!(
        kind,
        crate::config::connection::DatabaseKind::Mysql
            | crate::config::connection::DatabaseKind::Clickhouse
    )
}

/// Reject statement boundaries and SQL comments in a user supplied WHERE fragment.
/// Quoted literals and identifiers are skipped so their contents remain unrestricted.
pub fn validate_where_fragment(
    sql: &str,
    kind: &crate::config::connection::DatabaseKind,
) -> anyhow::Result<()> {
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
                    || byte == b'#'
                        && kind != &crate::config::connection::DatabaseKind::SqlServer
                        && !hash_starts_operator(bytes, index)
                    || byte == b'/' && bytes.get(index + 1) == Some(&b'*')
                {
                    anyhow::bail!("SQL comments are not allowed in a WHERE filter");
                } else if byte == b'\'' {
                    state = State::Single;
                    single_backslash_escapes = match kind {
                        crate::config::connection::DatabaseKind::Mysql
                        | crate::config::connection::DatabaseKind::Clickhouse => true,
                        crate::config::connection::DatabaseKind::Postgres => {
                            index > 0
                                && matches!(bytes[index - 1], b'e' | b'E')
                                && (index < 2
                                    || !(bytes[index - 2].is_ascii_alphanumeric()
                                        || matches!(bytes[index - 2], b'_' | b'$')
                                        || bytes[index - 2] >= 0x80))
                        }
                        _ => false,
                    };
                } else if byte == b'"' {
                    state = State::Double;
                    double_backslash_escapes = double_quote_backslash_escapes(kind);
                } else if byte == b'`' {
                    state = State::Backtick;
                } else if byte == b'[' {
                    state = State::Bracket;
                } else if byte == b'$'
                    && kind == &crate::config::connection::DatabaseKind::Postgres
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
fn program_depth(
    tokens: &[(String, usize)],
    kind: Option<&crate::config::connection::DatabaseKind>,
    depth: usize,
) -> usize {
    use crate::config::connection::DatabaseKind::*;
    if !matches!(kind, Some(Sqlite | Mysql)) {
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
        if !matches!(
            (kind, object),
            (Some(Sqlite), Some("TRIGGER"))
                | (
                    Some(Mysql),
                    Some("FUNCTION" | "PROCEDURE" | "TRIGGER" | "EVENT")
                )
        ) {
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
    kind: Option<&crate::config::connection::DatabaseKind>,
    complete: bool,
) -> (Vec<String>, usize) {
    use crate::config::connection::DatabaseKind;
    let mysql = kind == Some(&DatabaseKind::Mysql);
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
        if mysql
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

pub fn split_sql_with_kind(
    sql: &str,
    kind: Option<&crate::config::connection::DatabaseKind>,
) -> Vec<String> {
    split_statements(sql, kind, true).0
}

/// Split only statements terminated by a delimiter and return consumed bytes.
pub fn split_sql_prefix_with_kind(
    sql: &str,
    kind: Option<&crate::config::connection::DatabaseKind>,
) -> (Vec<String>, usize) {
    split_statements(sql, kind, false)
}

fn visit_unquoted(
    sql: &str,
    kind: Option<&crate::config::connection::DatabaseKind>,
    mut visit: impl FnMut(usize, u8),
) {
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
                if c == b'\'' {
                    state = State::Single;
                    single_backslash_escapes = match kind {
                        Some(crate::config::connection::DatabaseKind::Mysql)
                        | Some(crate::config::connection::DatabaseKind::Clickhouse) => true,
                        Some(crate::config::connection::DatabaseKind::Postgres) => {
                            i > 0
                                && matches!(b[i - 1], b'e' | b'E')
                                && (i < 2
                                    || !(b[i - 2].is_ascii_alphanumeric()
                                        || matches!(b[i - 2], b'_' | b'$')
                                        || b[i - 2] >= 0x80))
                        }
                        _ => false,
                    };
                } else if c == b'"' {
                    state = State::Double;
                    double_backslash_escapes = kind.is_some_and(double_quote_backslash_escapes);
                } else if c == b'`' {
                    state = State::Backtick
                } else if c == b'['
                    && !matches!(
                        kind,
                        Some(crate::config::connection::DatabaseKind::Postgres)
                    )
                {
                    state = State::Bracket
                } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
                    state = State::LineComment;
                    i += 1
                } else if c == b'#'
                    && kind != Some(&crate::config::connection::DatabaseKind::SqlServer)
                    && !hash_starts_operator(b, i)
                {
                    state = State::HashComment;
                } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
                    state = State::BlockComment;
                    block_depth = 1;
                    i += 1
                } else if c == b'$'
                    && kind.is_none_or(|kind| {
                        kind == &crate::config::connection::DatabaseKind::Postgres
                    })
                {
                    let end = dollar_tag_end(b, i);
                    if let Some(e) = end {
                        dollar = sql[i..=e].into();
                        state = State::Dollar;
                        i = e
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
    kind: Option<&crate::config::connection::DatabaseKind>,
) -> Option<String> {
    let cursor = cursor.min(sql.len());
    use crate::config::connection::DatabaseKind;
    match kind {
        Some(DatabaseKind::MongoDb) => return super::mongodb::at_cursor(sql, cursor),
        Some(DatabaseKind::Redis) => {
            let start = sql.get(..cursor)?.rfind('\n').map_or(0, |i| i + 1);
            let line = sql[start..].lines().next()?.trim();
            return (!line.is_empty() && !line.starts_with('#')).then(|| line.to_owned());
        }
        _ => (),
    }
    statement_range(sql, cursor, kind).map(|range| sql[range].to_owned())
}

pub fn statement_range(
    sql: &str,
    cursor: usize,
    kind: Option<&crate::config::connection::DatabaseKind>,
) -> Option<std::ops::Range<usize>> {
    let cursor = cursor.min(sql.len());
    let mut from = 0;
    let mut following_terminator = None;
    for statement in split_sql_with_kind(sql, kind) {
        let start = from + sql.get(from..)?.find(&statement)?;
        let end = start + statement.len();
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
        from = end;
    }
    following_terminator
}

/// Reflow SQL without modifying string literals, quoted identifiers, or comments.
pub fn format_sql_with_options(
    sql: &str,
    kind: Option<&crate::config::connection::DatabaseKind>,
    lowercase_keywords: bool,
    indent_width: usize,
) -> String {
    match kind {
        Some(crate::config::connection::DatabaseKind::MongoDb) => {
            return super::mongodb::format_commands(sql).unwrap_or_else(|_| sql.into());
        }
        Some(crate::config::connection::DatabaseKind::Redis) => return sql.to_owned(),
        _ => (),
    }
    let tokens = format_tokens(sql, kind);
    let indent = " ".repeat(indent_width.clamp(1, 8));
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
        "CASE",
        "OVER",
        "PARTITION",
        "BY",
        "EXISTS",
        "INTO",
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
    let mut previous = String::new();
    let mut select_list = false;
    for token in tokens {
        let upper = token.to_ascii_uppercase();
        let is_word = token
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_');
        let formatted_keyword = if is_word && keywords.contains(&upper.as_str()) {
            Some(if lowercase_keywords {
                upper.to_ascii_lowercase()
            } else {
                upper.clone()
            })
        } else {
            None
        };
        let text = formatted_keyword.as_deref().unwrap_or(token.as_str());
        if text == ";" {
            trim_line_end(&mut out);
            out.push(';');
            out.push('\n');
            previous.clear();
            depth = 0;
            select_list = false;
            continue;
        }
        let is_comment = text.starts_with("--") || text.starts_with('#') || text.starts_with("/*");
        let starts_clause = depth == 0 && major.contains(&upper.as_str()) && is_word;
        let starts_conjunction = depth == 0 && matches!(upper.as_str(), "AND" | "OR") && is_word;
        if starts_clause || starts_conjunction {
            trim_line_end(&mut out);
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            if starts_conjunction {
                out.push_str(&indent);
            }
        } else if text == "," && depth == 0 && select_list {
            trim_line_end(&mut out);
            out.push_str(",\n");
            out.push_str(&indent);
            previous = text.to_string();
            continue;
        } else if !out.is_empty() && !out.ends_with([' ', '\n']) && should_space(&previous, text) {
            out.push(' ');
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

fn should_space(previous: &str, current: &str) -> bool {
    if current == "(" {
        return matches!(
            previous.to_ascii_uppercase().as_str(),
            "IN" | "EXISTS" | "ANY" | "ALL" | "FROM" | "SELECT" | "VALUES"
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

fn format_tokens(sql: &str, kind: Option<&crate::config::connection::DatabaseKind>) -> Vec<String> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        let start = index;
        if byte == b':' && bytes.get(index + 1) == Some(&b':') {
            index += 2;
        } else if byte == b':'
            && let Some(end) = parameter_end(sql, index)
        {
            index = end;
        } else if byte == b'#'
            && kind != Some(&crate::config::connection::DatabaseKind::SqlServer)
            && !hash_starts_operator(bytes, index)
        {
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
            || (byte.eq_ignore_ascii_case(&b'N')
                && bytes.get(index + 1) == Some(&b'\'')
                && matches!(
                    kind,
                    Some(crate::config::connection::DatabaseKind::SqlServer)
                        | Some(crate::config::connection::DatabaseKind::Mysql)
                ))
            || matches!(byte, b'B' | b'b' | b'X' | b'x')
                && bytes.get(index + 1) == Some(&b'\'')
                && matches!(kind, Some(crate::config::connection::DatabaseKind::Mysql))
            || (byte.eq_ignore_ascii_case(&b'E')
                && bytes.get(index + 1) == Some(&b'\'')
                && matches!(
                    kind,
                    Some(crate::config::connection::DatabaseKind::Postgres)
                ))
        {
            let prefixed_string =
                matches!(byte, b'N' | b'n' | b'E' | b'e' | b'B' | b'b' | b'X' | b'x');
            let quote = if prefixed_string { b'\'' } else { byte };
            if prefixed_string {
                index += 2;
            } else {
                index += 1;
            }
            while index < bytes.len() {
                if bytes[index] == b'\\'
                    && matches!(
                        kind,
                        Some(crate::config::connection::DatabaseKind::Mysql)
                            | Some(crate::config::connection::DatabaseKind::Clickhouse)
                    )
                {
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
                let backslash_escapes = quote == b'\''
                    && match kind {
                        Some(crate::config::connection::DatabaseKind::Mysql)
                        | Some(crate::config::connection::DatabaseKind::Clickhouse) => true,
                        Some(crate::config::connection::DatabaseKind::Postgres) => {
                            prefixed_string
                                || (start > 0
                                    && matches!(bytes[start - 1], b'e' | b'E')
                                    && (start < 2
                                        || !(bytes[start - 2].is_ascii_alphanumeric()
                                            || matches!(bytes[start - 2], b'_' | b'$')
                                            || bytes[start - 2] >= 0x80)))
                        }
                        _ => false,
                    };
                if bytes[index] == b'\\' && backslash_escapes {
                    index = (index + 2).min(bytes.len());
                } else {
                    index += 1;
                }
            }
        } else if byte == b'[' {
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
        } else if byte.is_ascii_alphanumeric() || byte == b'_' {
            index += 1;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'_' | b'$'))
            {
                index += 1;
            }
            if byte == b'_'
                && matches!(kind, Some(crate::config::connection::DatabaseKind::Mysql))
                && bytes.get(index) == Some(&b'\'')
            {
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
        } else if byte >= 0x80 {
            index += sql[index..].chars().next().map_or(1, char::len_utf8);
        } else {
            index += 1;
        }
        tokens.push(sql[start..index].to_string());
    }
    tokens
}
fn tokens_with_depth(
    sql: &str,
    kind: Option<&crate::config::connection::DatabaseKind>,
) -> Vec<(String, usize)> {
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
                if c == b'\'' {
                    state = State::Single;
                    single_backslash_escapes = match kind {
                        Some(crate::config::connection::DatabaseKind::Mysql)
                        | Some(crate::config::connection::DatabaseKind::Clickhouse) => true,
                        Some(crate::config::connection::DatabaseKind::Postgres) => {
                            i > 0
                                && matches!(b[i - 1], b'e' | b'E')
                                && (i < 2
                                    || !(b[i - 2].is_ascii_alphanumeric()
                                        || matches!(b[i - 2], b'_' | b'$')
                                        || b[i - 2] >= 0x80))
                        }
                        _ => false,
                    };
                } else if c == b'"' {
                    state = State::Double;
                    double_backslash_escapes = kind.is_some_and(double_quote_backslash_escapes);
                } else if c == b'`' {
                    state = State::Backtick;
                } else if c == b'[' {
                    state = State::Bracket;
                } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
                    state = State::LineComment;
                    i += 1;
                } else if c == b'#'
                    && kind != Some(&crate::config::connection::DatabaseKind::SqlServer)
                    && !hash_starts_operator(b, i)
                {
                    state = State::HashComment;
                } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
                    if kind == Some(&crate::config::connection::DatabaseKind::Mysql)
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
                } else if c == b'$'
                    && kind.is_none_or(|kind| {
                        kind == &crate::config::connection::DatabaseKind::Postgres
                    })
                {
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

pub fn is_write_statement_with_kind(
    sql: &str,
    kind: Option<&crate::config::connection::DatabaseKind>,
) -> bool {
    let tokens = tokens_with_depth(sql, kind);
    let Some((first, _)) = tokens.first() else {
        return false;
    };
    if kind == Some(&crate::config::connection::DatabaseKind::Postgres)
        && tokens
            .iter()
            .any(|(word, _)| matches!(word.as_str(), "PG_CANCEL_BACKEND" | "PG_TERMINATE_BACKEND"))
    {
        return true;
    }
    if first == "PRAGMA" {
        return sqlite_pragma_is_write(sql);
    }
    if kind == Some(&crate::config::connection::DatabaseKind::Mysql)
        && tokens
            .iter()
            .any(|(word, _)| word == "MYSQL_EXECUTABLE_COMMENT")
    {
        return true;
    }
    if kind == Some(&crate::config::connection::DatabaseKind::Clickhouse)
        && matches!(first.as_str(), "SYSTEM" | "EXCHANGE")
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

pub fn is_unsafe_statement_with_kind(
    sql: &str,
    kind: Option<&crate::config::connection::DatabaseKind>,
) -> bool {
    let tokens = tokens_with_depth(sql, kind);
    if kind == Some(&crate::config::connection::DatabaseKind::Postgres)
        && tokens
            .iter()
            .any(|(word, _)| matches!(word.as_str(), "PG_CANCEL_BACKEND" | "PG_TERMINATE_BACKEND"))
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
    if kind == Some(&crate::config::connection::DatabaseKind::Clickhouse)
        && tokens
            .first()
            .is_some_and(|(word, _)| matches!(word.as_str(), "SYSTEM" | "EXCHANGE" | "OPTIMIZE"))
    {
        return true;
    }
    if tokens.first().is_some_and(|(word, _)| word == "PRAGMA") && sqlite_pragma_is_write(sql) {
        return true;
    }
    if kind == Some(&crate::config::connection::DatabaseKind::Mysql)
        && tokens
            .iter()
            .any(|(word, _)| word == "MYSQL_EXECUTABLE_COMMENT")
    {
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
        is_write_statement_with_kind, split_sql, statement_at_cursor, validate_where_fragment,
    };
    use crate::config::connection::DatabaseKind;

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
}

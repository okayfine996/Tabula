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
                    && let Some(end) = bytes[index + 1..]
                        .iter()
                        .position(|candidate| *candidate == b'$')
                        .map(|offset| index + 1 + offset)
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

pub fn split_sql_with_kind(
    sql: &str,
    kind: Option<&crate::config::connection::DatabaseKind>,
) -> Vec<String> {
    let (mut out, consumed) = split_sql_prefix_with_kind(sql, kind);
    let trailing = sql[consumed..].trim();
    if !trailing.is_empty() && !tokens_with_depth(trailing, kind).is_empty() {
        out.push(trailing.to_string());
    }
    out
}

/// Split only statements terminated by a delimiter and return the consumed byte count.
pub fn split_sql_prefix_with_kind(
    sql: &str,
    kind: Option<&crate::config::connection::DatabaseKind>,
) -> (Vec<String>, usize) {
    let b = sql.as_bytes();
    let (mut i, mut start) = (0, 0);
    let mut out = Vec::new();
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
                } else if c == b'[' {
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
                    let end = b[i + 1..]
                        .iter()
                        .position(|x| *x == b'$')
                        .map(|n| i + 1 + n);
                    if let Some(e) = end {
                        dollar = sql[i..=e].into();
                        state = State::Dollar;
                        i = e
                    }
                } else if c == b';' {
                    let s = sql[start..i].trim();
                    if !s.is_empty() && !tokens_with_depth(s, kind).is_empty() {
                        out.push(s.into())
                    }
                    start = i + 1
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
    (out, start)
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
    let mut from = 0;
    for statement in split_sql_with_kind(sql, kind) {
        let start = from + sql.get(from..)?.find(&statement)?;
        let end = start + statement.len();
        if (start..=end).contains(&cursor) {
            return Some(statement);
        }
        from = end;
    }
    None
}

/// Reflow SQL without modifying string literals, quoted identifiers, or comments.
pub fn format_sql_with_options(
    sql: &str,
    kind: Option<&crate::config::connection::DatabaseKind>,
    lowercase_keywords: bool,
    indent_width: usize,
) -> String {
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
    if current == "." || previous == "." || current == ")" || previous == "(" {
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
        if byte == b'#'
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
                let delimiter_end = bytes[index + 1..]
                    .iter()
                    .position(|byte| *byte == b'$')
                    .map(|offset| index + 1 + offset);
                if let Some(delimiter_end) = delimiter_end {
                    let delimiter = &bytes[index..=delimiter_end];
                    if let Some(body_end) = sql[delimiter_end + 1..]
                        .as_bytes()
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
                    if let Some(end) = b[i + 1..]
                        .iter()
                        .position(|byte| *byte == b'$')
                        .map(|offset| i + 1 + offset)
                    {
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
mod tests {
    use super::{
        is_unsafe_statement, is_unsafe_statement_with_kind, is_write_statement,
        is_write_statement_with_kind, split_sql, statement_at_cursor, validate_where_fragment,
    };
    use crate::config::connection::DatabaseKind;

    #[test]
    fn statement_separators_inside_quoted_text_and_comments_are_ignored() {
        let sql = "SELECT 'a;b', \"c;d\", `e;f`, $$g;h$$; /* outer ; /* nested ; */ still ; */ SELECT 2; -- tail ;\nSELECT 3";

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
            "WITH selected AS (SELECT id FROM records WHERE archived = 1) DELETE FROM records USING selected",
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
const WRITES: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "DROP", "ALTER", "TRUNCATE", "REPLACE", "CREATE", "GRANT",
    "REVOKE", "VACUUM", "ATTACH", "DETACH", "CALL", "DO", "COPY", "LOAD", "EXEC", "EXECUTE",
    "MERGE", "BULK", "RENAME", "BACKUP", "RESTORE", "KILL", "SHUTDOWN", "OPTIMIZE",
];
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
    if WRITES.contains(&first.as_str())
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
    tokens.iter().enumerate().any(|(position, (word, depth))| {
        if word != "UPDATE" && word != "DELETE" {
            return false;
        }
        !tokens[position + 1..]
            .iter()
            .any(|(following, following_depth)| following == "WHERE" && following_depth == depth)
    })
}

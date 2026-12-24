//! T-SQL scripts. `GO` ends a batch. Inside a batch, a semicolon separates statements unless they
//! depend on each other, because variables and control flow end with the batch.
use std::ops::Range;

use super::{tokens_with_depth, visit_unquoted};
use crate::config::connection::DatabaseKind;

const KIND: Option<&DatabaseKind> = Some(&DatabaseKind::SqlServer);
/// Larger repetitions are left to the server, which reports `GO` as an error.
const MAX_REPEATS: usize = 10_000;
const MAX_REPEATED_BYTES: usize = 64 << 20;

/// What to do with the count in `GO 5`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Repeats {
    /// Return the statements of the batch again.
    Expand,
    /// Return the `GO` line itself as a piece.
    Keep,
    Ignore,
}

/// Reads a line that ends a batch and returns how often the batch runs.
pub(super) fn batch_end(line: &str) -> Option<usize> {
    let line = line.split_once("--").map_or(line, |(line, _)| line);
    let mut words = line.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("GO") {
        return None;
    }
    let count = match words.next() {
        None => 1,
        Some(count) => count.parse().ok()?,
    };
    (words.next().is_none() && (1..=MAX_REPEATS).contains(&count)).then_some(count)
}

/// Whether the statement needs the rest of its batch.
fn holds_batch(tokens: &[(String, usize)]) -> bool {
    let word = |index: usize| tokens.get(index).map(|(word, _)| word.as_str());
    let definition = match (word(0), word(1), word(2)) {
        (Some("CREATE"), Some("OR"), Some("ALTER")) => word(3),
        (Some("CREATE" | "ALTER"), object, _) => object,
        _ => None,
    };
    matches!(
        definition,
        Some("PROC" | "PROCEDURE" | "FUNCTION" | "TRIGGER")
    ) || matches!(word(0), Some("IF" | "WHILE"))
        || tokens.iter().enumerate().any(|(index, (token, _))| {
            token == "DECLARE"
                || token == "BEGIN"
                    && !matches!(
                        word(index + 1),
                        Some("TRAN" | "TRANSACTION" | "DISTRIBUTED" | "DIALOG" | "CONVERSATION")
                    )
        })
}

/// Splits a script and returns the pieces with the number of bytes that they cover.
pub(super) fn split(sql: &str, complete: bool, repeats: Repeats) -> (Vec<String>, usize) {
    let mut out = Vec::new();
    let mut batch = 0;
    let mut start = 0;
    let mut held = false;
    let push = |out: &mut Vec<String>, range: Range<usize>| {
        let piece = sql[range].trim();
        // A quoted name alone calls a procedure.
        if !tokens_with_depth(piece, KIND).is_empty() || starts_with_quoted_name(piece) {
            out.push(piece.to_owned());
        }
    };
    visit_unquoted(sql, KIND, |i, c| {
        if i < start {
            return;
        }
        let line_start = sql[..i].rfind('\n').map_or(0, |newline| newline + 1);
        if matches!(c, b'G' | b'g') && sql[line_start..i].trim().is_empty() {
            let line_end = sql[i..].find('\n').map_or(sql.len(), |newline| i + newline);
            let Some(count) = batch_end(&sql[i..line_end]) else {
                return;
            };
            push(&mut out, start..i);
            let size = out[batch..].iter().map(String::len).sum::<usize>();
            match repeats {
                Repeats::Expand
                    if count > 1 && size.saturating_mul(count) <= MAX_REPEATED_BYTES =>
                {
                    let pieces = out[batch..].to_vec();
                    for _ in 1..count {
                        out.extend_from_slice(&pieces);
                    }
                }
                Repeats::Expand | Repeats::Keep if count > 1 => {
                    out.push(sql[i..line_end].trim().to_owned());
                }
                _ => {}
            }
            batch = out.len();
            start = line_end;
            held = false;
        } else if c == b';' && !held {
            held = holds_batch(&tokens_with_depth(&sql[start..i], KIND));
            if !held {
                push(&mut out, start..i);
                start = i + 1;
            }
        }
    });
    if complete {
        push(&mut out, start..sql.len());
        start = sql.len();
    }
    (out, start)
}

/// The statement without leading white space, comments and semicolons.
fn code(sql: &str) -> &str {
    let mut rest = sql;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ';');
        if rest.starts_with("--") {
            rest = rest.split_once('\n').map_or("", |(_, rest)| rest);
        } else if rest.starts_with("/*") {
            let mut depth = 0_usize;
            let mut end = rest.len();
            let bytes = rest.as_bytes();
            let mut i = 0;
            while i + 1 < bytes.len() {
                match &bytes[i..i + 2] {
                    b"/*" => depth += 1,
                    b"*/" => depth -= 1,
                    _ => {
                        i += 1;
                        continue;
                    }
                }
                i += 2;
                if depth == 0 {
                    end = i;
                    break;
                }
            }
            rest = &rest[end..];
        } else {
            return rest;
        }
    }
}

fn starts_with_quoted_name(sql: &str) -> bool {
    code(sql).starts_with(['[', '"'])
}

/// Statements that do not change data by themselves. Any other first word can name a procedure,
/// which runs without `EXEC` at the start of a batch.
const NEUTRAL: &[&str] = &[
    "SELECT",
    "WITH",
    "DECLARE",
    "SET",
    "USE",
    "IF",
    "WHILE",
    "BEGIN",
    "END",
    "ELSE",
    "PRINT",
    "RAISERROR",
    "THROW",
    "RETURN",
    "WAITFOR",
    "GOTO",
    "BREAK",
    "CONTINUE",
    "OPEN",
    "CLOSE",
    "FETCH",
    "DEALLOCATE",
    "COMMIT",
    "ROLLBACK",
    "SAVE",
];

/// Reserved words that change data, objects or the server, wherever they appear. A batch can hold
/// several statements without separators.
const WRITES: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "INTO",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "GRANT",
    "REVOKE",
    "DENY",
    "EXEC",
    "EXECUTE",
    "BACKUP",
    "RESTORE",
    "KILL",
    "SHUTDOWN",
    "RECONFIGURE",
    "CHECKPOINT",
    "DBCC",
    "WRITETEXT",
    "UPDATETEXT",
];

/// `MERGE JOIN` and `MERGE UNION` are query hints.
fn is_hint(tokens: &[(String, usize)], index: usize) -> bool {
    tokens.get(index).is_some_and(|(word, _)| word == "MERGE")
        && tokens
            .get(index + 1)
            .is_some_and(|(next, _)| matches!(next.as_str(), "JOIN" | "UNION"))
}

fn calls_procedure(sql: &str, tokens: &[(String, usize)]) -> bool {
    let code = code(sql);
    code.starts_with(['[', '"'])
        || !code.is_empty()
            && !code.starts_with('(')
            && tokens
                .first()
                .is_none_or(|(first, _)| !NEUTRAL.contains(&first.as_str()))
}

pub(super) fn writes(sql: &str, tokens: &[(String, usize)]) -> bool {
    calls_procedure(sql, tokens)
        || tokens
            .iter()
            .enumerate()
            .any(|(index, (word, _))| WRITES.contains(&word.as_str()) && !is_hint(tokens, index))
}

/// The parts of a piece that semicolons separate.
pub(super) fn statements(sql: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    visit_unquoted(sql, KIND, |i, c| {
        if c == b';' {
            parts.push(&sql[start..i]);
            start = i + 1;
        }
    });
    parts.push(&sql[start..]);
    parts
}

/// Procedure calls without `EXEC`, and account changes that follow another statement.
pub(super) fn needs_confirmation(sql: &str) -> bool {
    let tokens = tokens_with_depth(sql, KIND);
    let known = tokens
        .first()
        .is_some_and(|(first, _)| WRITES.contains(&first.as_str()));
    !known && calls_procedure(sql, &tokens)
        || tokens.iter().any(|(word, _)| {
            matches!(
                word.as_str(),
                "GRANT" | "REVOKE" | "DENY" | "RECONFIGURE" | "DBCC"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{Repeats, split};
    use crate::{
        config::connection::DatabaseKind::SqlServer,
        db::sql_splitter::{
            is_unsafe_statement_with_kind, is_write_statement_with_kind, split_sql_with_kind,
            statement_range,
        },
    };

    #[test]
    fn test_should_keep_dependent_statements_in_one_batch() {
        let procedure = "CREATE OR ALTER PROCEDURE dbo.p AS BEGIN SELECT 1; SELECT 2; END;";
        let script = format!(
            "SELECT 0; {procedure}\nGO\nDECLARE @x int = 1; SELECT @x;\ngo -- next\nBEGIN TRAN; \
             UPDATE t SET a = 1; COMMIT;\nIF 1 = 1 SELECT 1; ELSE SELECT 2;"
        );
        assert_eq!(
            split_sql_with_kind(&script, Some(&SqlServer)),
            [
                "SELECT 0",
                procedure,
                "DECLARE @x int = 1; SELECT @x;",
                "BEGIN TRAN",
                "UPDATE t SET a = 1",
                "COMMIT",
                "IF 1 = 1 SELECT 1; ELSE SELECT 2;",
            ]
        );
    }

    #[test]
    fn test_should_repeat_the_whole_batch() {
        let script = "SELECT 1; SELECT 2\nGO 2\nSELECT 3";
        assert_eq!(
            split_sql_with_kind(script, Some(&SqlServer)),
            ["SELECT 1", "SELECT 2", "SELECT 1", "SELECT 2", "SELECT 3"]
        );
        assert_eq!(
            split(script, true, Repeats::Keep).0,
            ["SELECT 1", "SELECT 2", "GO 2", "SELECT 3"]
        );
        let range = statement_range(script, script.len(), Some(&SqlServer));
        assert_eq!(range.map(|range| &script[range]), Some("SELECT 3"));
        // The server rejects a count that would not fit in memory.
        assert_eq!(
            split_sql_with_kind("SELECT 1\nGO 99999999", Some(&SqlServer)).len(),
            1
        );
    }

    #[test]
    fn test_should_wait_for_the_end_of_a_batch_in_a_stream() {
        let (pieces, consumed) = split("SELECT 1; DECLARE @x int; SET", false, Repeats::Keep);
        assert_eq!((pieces.as_slice(), consumed), (&["SELECT 1".into()][..], 9));
    }

    #[test]
    fn test_should_find_writes_anywhere_in_a_batch() {
        for (sql, expected) in [
            ("SELECT 1", false),
            ("SELECT * FROM a INNER MERGE JOIN b ON a.id = b.id", false),
            ("SELECT 1 INSERT INTO t VALUES (1)", true),
            ("DECLARE @x int; DELETE FROM t WHERE id = @x", true),
            ("SELECT * INTO copy FROM t", true),
            ("sp_rename 'a', 'b'", true),
            ("/* a */ [dbo].[change_all]", true),
            ("-- only a comment", false),
        ] {
            assert_eq!(
                is_write_statement_with_kind(sql, Some(&SqlServer)),
                expected,
                "{sql}"
            );
        }
    }

    #[test]
    fn test_should_confirm_each_statement_of_a_batch() {
        for (sql, expected) in [
            (
                "DECLARE @x int; DELETE FROM t; SELECT 1 FROM t WHERE id = 1",
                true,
            ),
            ("DECLARE @x int; DELETE FROM t WHERE id = 1", false),
            ("SELECT 1 GRANT CONTROL TO someone", true),
            ("sp_configure 'x', 1", true),
            ("INSERT INTO t VALUES (1)", false),
        ] {
            assert_eq!(
                is_unsafe_statement_with_kind(sql, Some(&SqlServer)),
                expected,
                "{sql}"
            );
        }
    }
}

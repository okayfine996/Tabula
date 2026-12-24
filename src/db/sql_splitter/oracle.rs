//! Oracle scripts mix SQL, which ends at `;`, with PL/SQL units, whose own
//! statements contain `;`. SQL*Plus ends a unit only at a line holding `/`. A
//! unit is also complete when its outermost block closes, so scripts written
//! without the slash still run.
//!
//! References: Oracle Database PL/SQL Language Reference, *Block* and *CREATE
//! PROCEDURE*; SQL*Plus User's Guide, *Running PL/SQL Blocks*.

/// One lexical element that can matter to a statement boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Semicolon,
    /// A line that contains only `/`.
    Slash,
    Open,
    Close,
    Other,
}

/// Returns the closing sequence of a `q'…'` literal whose quote is at `quote`.
pub(super) fn alternative_quote(bytes: &[u8], quote: usize) -> Option<[u8; 2]> {
    let before = |distance: usize| {
        quote
            .checked_sub(distance)
            .and_then(|index| bytes.get(index))
            .copied()
    };
    if !matches!(before(1), Some(b'q' | b'Q')) {
        return None;
    }
    let prefix = if matches!(before(2), Some(b'n' | b'N')) {
        3
    } else {
        2
    };
    if before(prefix).is_some_and(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'#') || byte >= 0x80
    }) {
        return None;
    }
    let close = match *bytes.get(quote + 1)? {
        b'[' => b']',
        b'(' => b')',
        b'{' => b'}',
        b'<' => b'>',
        byte if byte.is_ascii_whitespace() || byte >= 0x80 => return None,
        byte => byte,
    };
    Some([close, b'\''])
}

/// Returns the end of a `q'…'` or `nq'…'` literal that starts at `start`.
pub(super) fn alternative_literal_end(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = match bytes.get(start..)? {
        [b'q' | b'Q', b'\'', ..] => start + 1,
        [b'n' | b'N', b'q' | b'Q', b'\'', ..] => start + 2,
        _ => return None,
    };
    alternative_quote(bytes, quote)?;
    Some(string_end(bytes, quote))
}

/// Oracle statements that change something and that the shared keyword list does not cover.
///
/// A PL/SQL block can call any procedure, so every block counts as a write. `BEGIN` alone starts an
/// editor transaction and changes nothing.
pub(super) fn writes<'a>(mut words: impl Iterator<Item = &'a str>) -> bool {
    match words.next() {
        Some("BEGIN") => words.next().is_some(),
        Some(
            "DECLARE" | "PURGE" | "FLASHBACK" | "AUDIT" | "NOAUDIT" | "ASSOCIATE" | "DISASSOCIATE"
            | "ADMINISTER",
        ) => true,
        _ => false,
    }
}

/// Oracle statements that safe mode confirms in addition to the shared list.
pub(super) fn needs_confirmation<'a>(mut words: impl Iterator<Item = &'a str>) -> bool {
    match words.next() {
        Some("PURGE" | "FLASHBACK" | "NOAUDIT" | "ADMINISTER") => true,
        Some("ALTER") => matches!(
            words.next(),
            Some("SYSTEM" | "DATABASE" | "PLUGGABLE" | "TABLESPACE")
        ),
        _ => false,
    }
}

/// Splits the text into tokens with their start and end offsets. Comments and
/// white space are dropped; an unterminated literal reaches the end of the text.
fn tokens(sql: &str, complete: bool) -> Vec<(Token, usize, usize)> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let start = index;
        index += 1;
        let token = match byte {
            _ if byte.is_ascii_whitespace() => continue,
            b'-' if bytes.get(index) == Some(&b'-') => {
                index = find(bytes, index, b"\n").unwrap_or(bytes.len());
                continue;
            }
            b'/' if bytes.get(index) == Some(&b'*') => {
                index = find(bytes, index + 1, b"*/").map_or(bytes.len(), |end| end + 2);
                continue;
            }
            b'/' if slash_line(sql, start, complete) => Token::Slash,
            b'\'' => {
                index = string_end(bytes, start);
                Token::Other
            }
            b'"' => {
                index = find(bytes, index, b"\"").map_or(bytes.len(), |end| end + 1);
                Token::Other
            }
            b';' => Token::Semicolon,
            b'(' => Token::Open,
            b')' => Token::Close,
            _ if byte.is_ascii_alphabetic() || byte >= 0x80 => {
                while bytes.get(index).is_some_and(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'#') || *b >= 0x80
                }) {
                    index += 1;
                }
                Token::Word(sql[start..index].to_ascii_uppercase())
            }
            _ => Token::Other,
        };
        out.push((token, start, index));
    }
    out
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

fn string_end(bytes: &[u8], quote: usize) -> usize {
    if let Some(close) = alternative_quote(bytes, quote) {
        return find(bytes, quote + 2, &close).map_or(bytes.len(), |end| end + 2);
    }
    let mut index = quote + 1;
    while let Some(end) = find(bytes, index, b"'") {
        if bytes.get(end + 1) != Some(&b'\'') {
            return end + 1;
        }
        index = end + 2;
    }
    bytes.len()
}

fn slash_line(sql: &str, at: usize, complete: bool) -> bool {
    let before = sql[..at].rsplit('\n').next().unwrap_or_default();
    let (after, ended) = match sql[at + 1..].split_once('\n') {
        Some((line, _)) => (line, true),
        None => (&sql[at + 1..], false),
    };
    before.trim().is_empty() && after.trim().is_empty() && (ended || complete)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Declarations of a block or subprogram, up to its `BEGIN`.
    Declarations,
    /// A package, type body or compound trigger. It may close without `BEGIN`.
    Members,
    Body,
    Case,
}

/// Follows the nesting of one PL/SQL unit.
#[derive(Debug, Default)]
struct Unit {
    scopes: Vec<Scope>,
    /// A subprogram header was read and its `IS` or `AS` has not.
    header: bool,
    parens: usize,
    previous: String,
    opened: bool,
    /// `END` was just read, so the next word may qualify it.
    end: bool,
}

impl Unit {
    fn word(&mut self, word: &str, next: Option<&str>) {
        if std::mem::take(&mut self.end) {
            match word {
                "IF" | "LOOP" => {
                    self.previous = word.into();
                    return;
                }
                _ => {
                    self.scopes.pop();
                    if word == "CASE" || self.scopes.is_empty() {
                        self.previous = word.into();
                        return;
                    }
                }
            }
        }
        let top = self.scopes.last().copied();
        match word {
            "DECLARE" => self.push(Scope::Declarations),
            "BEGIN" => {
                if let Some(scope @ (Scope::Declarations | Scope::Members)) = self.scopes.last_mut()
                {
                    *scope = Scope::Body;
                } else {
                    self.push(Scope::Body);
                }
                self.header = false;
            }
            "CASE" if top.is_some() => self.push(Scope::Case),
            "END" if top.is_some() => self.end = true,
            "FUNCTION" | "PROCEDURE"
                if self.parens == 0
                    && matches!(top, None | Some(Scope::Declarations | Scope::Members)) =>
            {
                self.header = true;
            }
            "BEFORE" | "AFTER" | "INSTEAD" if top == Some(Scope::Members) => self.header = true,
            "IS" | "AS" if self.header && self.parens == 0 => {
                self.header = false;
                // A call specification names external code and has no body.
                if !matches!(next, Some("LANGUAGE" | "EXTERNAL" | "MLE")) {
                    self.push(Scope::Declarations);
                }
            }
            _ => {}
        }
        self.previous = word.into();
    }

    fn push(&mut self, scope: Scope) {
        self.scopes.push(scope);
        self.opened = true;
    }

    /// Reads a semicolon and reports whether it ends the unit.
    fn semicolon(&mut self) -> bool {
        if std::mem::take(&mut self.end) {
            self.scopes.pop();
        }
        self.header = false;
        self.scopes.is_empty()
    }
}

/// How the statement that starts with these words is delimited.
enum Form {
    Sql,
    Program(Unit),
}

fn form(words: &[&str]) -> Form {
    let program = |unit| Form::Program(unit);
    match words {
        // A bare BEGIN starts an editor transaction. See `engine::oracle::driver`.
        ["BEGIN"] => Form::Sql,
        ["BEGIN" | "DECLARE", ..] => program(Unit::default()),
        ["WITH", "FUNCTION" | "PROCEDURE", ..] => program(Unit::default()),
        ["CREATE", rest @ ..] => {
            let mut rest = rest;
            while let [
                "OR" | "REPLACE" | "EDITIONABLE" | "NONEDITIONABLE" | "IF" | "NOT" | "EXISTS",
                tail @ ..,
            ] = rest
            {
                rest = tail;
            }
            match rest {
                ["FUNCTION" | "PROCEDURE" | "TRIGGER" | "PACKAGE", ..] | ["TYPE", "BODY", ..] => {
                    program(Unit::default())
                }
                _ => Form::Sql,
            }
        }
        _ => Form::Sql,
    }
}

/// Splits a script and reports how many bytes the returned statements used.
///
/// With `complete` unset, only statements whose terminator was read are returned.
pub(super) fn split(sql: &str, complete: bool) -> (Vec<String>, usize) {
    let tokens = tokens(sql, complete);
    let mut out = Vec::new();
    let mut consumed = 0;
    let mut first = 0;
    while first < tokens.len() {
        let (last, terminated) = statement_end(&tokens, first);
        if !terminated && !complete {
            break;
        }
        let Some((ending, begin, end)) = tokens.get(last).cloned() else {
            break;
        };
        let words = leading_words(&tokens, first);
        let program = words.first() != Some(&"WITH") && matches!(form(&words), Form::Program(_));
        let stop = match ending {
            // The final semicolon is part of a PL/SQL unit but not of SQL.
            Token::Semicolon if program => end,
            Token::Semicolon | Token::Slash => begin,
            _ => sql.len(),
        };
        let text = sql[consumed..stop].trim();
        if last > first || !matches!(ending, Token::Semicolon | Token::Slash) {
            out.push(text.to_owned());
        }
        consumed = if terminated { end } else { sql.len() };
        first = last + 1;
    }
    (out, consumed)
}

/// Skips `<<label>>` in front of a block.
fn skip_labels(tokens: &[(Token, usize, usize)], first: usize) -> usize {
    let mut index = first;
    while let Some(
        [
            (Token::Other, ..),
            (Token::Other, ..),
            (Token::Word(_), ..),
            (Token::Other, ..),
            (Token::Other, ..),
        ],
    ) = tokens.get(index..index + 5)
    {
        index += 5;
    }
    index
}

/// Whether the script holds a PL/SQL unit.
pub(super) fn contains_program(sql: &str) -> bool {
    let tokens = tokens(sql, true);
    let mut first = 0;
    while first < tokens.len() {
        if matches!(form(&leading_words(&tokens, first)), Form::Program(_)) {
            return true;
        }
        first = statement_end(&tokens, first).0 + 1;
    }
    false
}

fn leading_words(tokens: &[(Token, usize, usize)], first: usize) -> Vec<&str> {
    let words = tokens
        .iter()
        .skip(skip_labels(tokens, first))
        .map_while(|(token, ..)| match token {
            Token::Word(word) => Some(word.as_str()),
            _ => None,
        })
        .take(9)
        .collect::<Vec<_>>();
    // `BEGIN;` and a lone `BEGIN` are the same command. `BEGIN :x := 1` is not.
    if words == ["BEGIN"]
        && !matches!(
            tokens.get(skip_labels(tokens, first) + 1),
            None | Some((Token::Semicolon | Token::Slash, ..))
        )
    {
        return vec!["BEGIN", ""];
    }
    words
}

/// Whether a subquery that declares its own functions starts here.
fn declares(tokens: &[(Token, usize, usize)], at: usize) -> bool {
    let word = |index: usize| match tokens.get(index) {
        Some((Token::Word(word), ..)) => Some(word.as_str()),
        _ => None,
    };
    word(at) == Some("WITH") && matches!(word(at + 1), Some("FUNCTION" | "PROCEDURE"))
}

/// Finds the last token of the statement and whether it is a terminator.
fn statement_end(tokens: &[(Token, usize, usize)], first: usize) -> (usize, bool) {
    let words = leading_words(tokens, first);
    let mut unit = match form(&words) {
        Form::Sql => None,
        Form::Program(unit) => Some(unit),
    };
    let with = words.first() == Some(&"WITH");
    let mut container = matches!(words.first(), Some(&"CREATE"))
        && (words.contains(&"PACKAGE") || words.windows(2).any(|pair| pair == ["TYPE", "BODY"]));
    // Open parentheses since a nested `(WITH FUNCTION …`, whose declarations contain semicolons.
    let mut nested = 0_usize;
    for (index, (token, ..)) in tokens.iter().enumerate().skip(first) {
        match (token, unit.as_mut()) {
            (Token::Slash, _) => return (index, true),
            (Token::Open, None) if nested > 0 || declares(tokens, index + 1) => nested += 1,
            (Token::Close, None) => nested = nested.saturating_sub(1),
            (Token::Semicolon, None) if nested > 0 => {}
            (Token::Semicolon, None) => return (index, true),
            (Token::Semicolon, Some(unit)) => {
                // Subprograms in a WITH clause precede the query itself.
                if unit.semicolon() && !with {
                    return (index, true);
                }
                if with
                    && unit.scopes.is_empty()
                    && !matches!(
                        tokens.get(index + 1),
                        Some((Token::Word(word), ..)) if matches!(word.as_str(), "FUNCTION" | "PROCEDURE")
                    )
                {
                    return tokens
                        .iter()
                        .enumerate()
                        .skip(index + 1)
                        .find(|(_, (token, ..))| matches!(token, Token::Semicolon | Token::Slash))
                        .map_or((tokens.len() - 1, false), |(index, _)| (index, true));
                }
            }
            (Token::Word(word), Some(unit)) => {
                let next = tokens.get(index + 1).and_then(|(token, ..)| match token {
                    Token::Word(word) => Some(word.as_str()),
                    _ => None,
                });
                if container && unit.parens == 0 && matches!(word.as_str(), "IS" | "AS") {
                    container = false;
                    unit.push(Scope::Members);
                } else if word == "TRIGGER" && unit.previous == "COMPOUND" {
                    unit.push(Scope::Members);
                    unit.previous = word.clone();
                } else {
                    unit.word(word, next);
                }
            }
            (Token::Open, Some(unit)) => unit.parens += 1,
            (Token::Close, Some(unit)) => unit.parens = unit.parens.saturating_sub(1),
            _ => {}
        }
    }
    (tokens.len().saturating_sub(1), false)
}

#[cfg(test)]
mod tests {
    use super::split;

    fn all(sql: &str) -> Vec<String> {
        split(sql, true).0
    }

    #[test]
    fn test_should_split_plain_sql_without_terminators() {
        assert_eq!(
            all("SELECT 1 FROM dual;\n-- note\nSELECT serial# FROM v$session;;\n/\nCOMMIT"),
            [
                "SELECT 1 FROM dual",
                "-- note\nSELECT serial# FROM v$session",
                "COMMIT"
            ]
        );
        assert_eq!(all("BEGIN; UPDATE t SET a = 1; COMMIT;").len(), 3);
        assert_eq!(all("  -- nothing\n"), Vec::<String>::new());
    }

    const UNITS: &[&str] = &[
        "BEGIN NULL; IF a THEN b; END IF; FOR i IN 1..2 LOOP c; END LOOP; END;",
        "DECLARE x NUMBER; PROCEDURE p IS y NUMBER; BEGIN NULL; END p; BEGIN p; END;",
        "DECLARE PROCEDURE p(a NUMBER); FUNCTION f RETURN DATE IS BEGIN RETURN SYSDATE; END; \
         PROCEDURE p(a NUMBER) IS BEGIN NULL; END; BEGIN p(1); END;",
        "BEGIN CASE a WHEN 1 THEN b; ELSE c; END CASE; x := CASE WHEN a THEN 1 ELSE 2 END; END;",
        "DECLARE CURSOR c IS SELECT CASE WHEN a = 1 THEN 1 END v FROM t; BEGIN NULL; END;",
        "CREATE OR REPLACE PROCEDURE p(a IN NUMBER DEFAULT 1) AS v t%ROWTYPE; BEGIN NULL; \
         EXCEPTION WHEN OTHERS THEN BEGIN NULL; END; END p;",
        "CREATE FUNCTION f RETURN VARCHAR2 AS LANGUAGE JAVA NAME 'a.b() return x';",
        "CREATE PACKAGE p AS c CONSTANT NUMBER := 1; PROCEDURE a; FUNCTION b RETURN DATE; END p;",
        "CREATE OR REPLACE EDITIONABLE PACKAGE BODY p IS g NUMBER; PROCEDURE a IS BEGIN NULL; \
         END; FUNCTION b RETURN DATE IS BEGIN RETURN SYSDATE; END b; BEGIN g := 1; END p;",
        "CREATE TYPE BODY t AS MEMBER FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END; END;",
        "CREATE TRIGGER t BEFORE INSERT OR UPDATE ON x FOR EACH ROW WHEN (new.a > 1) DECLARE v \
         DATE; BEGIN :new.b := v; END;",
        "CREATE TRIGGER t FOR UPDATE ON x COMPOUND TRIGGER g NUMBER; BEFORE STATEMENT IS BEGIN g \
         := 0; END BEFORE STATEMENT; AFTER EACH ROW IS BEGIN g := g + 1; END AFTER EACH ROW; END \
         t;",
        "BEGIN x := q'[it's; END; /]'; y := 'a''; END;'; /* END; */ END;",
        "<<main>> BEGIN NULL; END main;",
    ];

    #[test]
    fn test_should_keep_a_program_unit_whole() {
        for unit in UNITS {
            for separator in ["\n/\n", "\n"] {
                assert_eq!(
                    all(&format!("{unit}{separator}SELECT 2 FROM dual;")),
                    [*unit, "SELECT 2 FROM dual"]
                );
            }
        }
    }

    #[test]
    fn test_should_keep_functions_declared_in_a_subquery() {
        let insert = "INSERT /*+ WITH_PLSQL */ INTO t VALUES (1, (WITH FUNCTION f(h CLOB) RETURN \
                      BLOB IS b BLOB; BEGIN RETURN b; END; SELECT f('(;') FROM DUAL))";
        for (script, count) in [
            (format!("{insert}\n/\nSELECT 1 FROM dual;"), 2),
            (
                format!("{insert};\nSELECT (1) FROM dual; SELECT 2 FROM dual"),
                3,
            ),
        ] {
            let (statements, _) = split(&script, true);
            assert_eq!(statements.len(), count, "{statements:?}");
            assert_eq!(statements[0], insert);
        }
    }

    #[test]
    fn test_should_keep_object_types_and_with_functions_whole() {
        assert_eq!(
            all(
                "CREATE TYPE a AS OBJECT (x NUMBER, MEMBER FUNCTION f RETURN NUMBER);\n/\nSELECT \
                 1 FROM dual"
            ),
            [
                "CREATE TYPE a AS OBJECT (x NUMBER, MEMBER FUNCTION f RETURN NUMBER)",
                "SELECT 1 FROM dual"
            ]
        );
        let query = "WITH FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END; SELECT f FROM dual";
        assert_eq!(all(&format!("{query};\nCOMMIT;")), [query, "COMMIT"]);
    }

    #[test]
    fn test_should_wait_for_a_terminator_when_streaming() {
        let sql = "SELECT 1 FROM dual;\nBEGIN NULL;";
        let (statements, consumed) = split(sql, false);
        assert_eq!(statements, ["SELECT 1 FROM dual"]);
        assert_eq!(&sql[consumed..], "\nBEGIN NULL;");
        // The rest of the line may still arrive.
        assert_eq!(split("SELECT 4\n/", false), (Vec::new(), 0));
        assert_eq!(split("SELECT 4\n/\n", false).0, ["SELECT 4"]);
    }
}

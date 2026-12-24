//! How SQL is written for an engine.
use crate::db::PageQueryRequest;

/// The text rules of an engine. Shared code reads them to split scripts, to quote values and to
/// find statements that write.
///
/// A wrong value can run part of a value as SQL or let a write through a read-only connection.
/// Every engine lists every field, so that a new one cannot inherit an answer by accident.
#[derive(Debug)]
pub struct SqlRules {
    pub lexical: LexicalRules,
    pub guard: GuardRules,
    pub text: TextRules,
}

/// How the server reads a script.
#[derive(Debug)]
pub struct LexicalRules {
    /// A backslash escapes inside `'…'`. The scanner and the literal writer both use this answer:
    /// if they disagreed, a value could end its own string.
    pub backslash_strings: bool,
    /// A backslash escapes inside `"…"`.
    pub backslash_double_quotes: bool,
    /// A backslash escapes inside a backtick name.
    pub backslash_backticks: bool,
    /// `E'…'` reads backslash escapes.
    pub escape_strings: bool,
    /// `#` starts a comment.
    pub hash_comments: bool,
    /// `#` is part of a name, such as `SERIAL#`.
    pub hash_in_names: bool,
    /// `[` opens a quoted name.
    pub bracket_names: bool,
    /// `$tag$…$tag$` is a string.
    pub dollar_quotes: bool,
    /// The server runs the text inside `/*! … */`.
    pub executable_comments: bool,
    /// Letters that belong to a following string, such as `N'…'`. Upper case.
    pub string_prefixes: &'static [u8],
    /// `_utf8'…'` names the character set of a string.
    pub charset_introducers: bool,
    /// Whether an unquoted name is folded to lower case while a quoted one keeps its case.
    pub quoted_case: bool,
    pub script: ScriptStyle,
}

/// What ends a statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptStyle {
    /// A semicolon, except inside the body of the listed kinds of objects.
    Statements {
        bodies: &'static [&'static str],
        /// `DELIMITER` lines of the command-line client change the separator.
        delimiter_lines: bool,
    },
    /// PL/SQL units end with a line that contains only `/`.
    PlSql,
    /// `GO` ends a batch, and variables live as long as the batch.
    Batches,
}

/// Statements that the shared rules would miss. The lists only extend those rules.
#[derive(Debug)]
pub struct GuardRules {
    /// Words that make a statement a write and ask for confirmation, wherever they occur.
    pub anywhere: &'static [&'static str],
    /// First words of a write.
    pub writes: &'static [&'static str],
    /// First words that ask for confirmation.
    pub confirms: &'static [&'static str],
    /// A failed statement aborts the open transaction.
    pub errors_abort: bool,
    /// A schema change commits the open transaction.
    pub ddl_commits: bool,
}

/// How Tabula writes SQL for the engine.
#[derive(Debug)]
pub struct TextRules {
    pub quotes: NameQuotes,
    /// Strings need `N'…'` to keep characters outside the code page of the database.
    pub national_strings: bool,
    pub table_name: TableName,
    /// A statement can name the namespace of a table: `namespace.table`.
    pub qualified: bool,
    /// A page query names the schema of the request.
    pub page_schema: bool,
    pub paging: Paging,
    pub count: &'static str,
    pub name_limit: NameLimit,
    /// The type that turns any value into text in a `CAST`.
    pub cast_text: &'static str,
    /// `[` opens a set of characters in a `LIKE` pattern.
    pub like_sets: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameQuotes {
    Double,
    /// A backslash inside the quotes is an escape too.
    DoubleWithBackslash,
    Backtick,
    Bracket,
}

/// How the catalog lists a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableName {
    /// Without a namespace.
    Bare,
    /// Without a namespace, but a statement has to add this one. A temporary object could hide
    /// the table otherwise.
    Within(&'static str),
    /// As `schema.table`. This schema is meant when it is missing.
    WithSchema(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paging {
    LimitOffset,
    OffsetFetch {
        /// The clause is only valid after an `ORDER BY`.
        needs_order: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameLimit {
    Bytes(usize),
    Characters(usize),
    Utf16(usize),
}

impl NameLimit {
    pub fn allows(self, name: &str) -> bool {
        match self {
            Self::Bytes(limit) => name.len() <= limit,
            Self::Characters(limit) => name.chars().count() <= limit,
            Self::Utf16(limit) => name.encode_utf16().count() <= limit,
        }
    }
}

/// Rules for text without a known engine, and for engines with their own command language.
pub static UNKNOWN: SqlRules = SqlRules {
    lexical: LexicalRules {
        backslash_strings: false,
        backslash_double_quotes: false,
        backslash_backticks: false,
        escape_strings: false,
        hash_comments: true,
        hash_in_names: false,
        bracket_names: true,
        dollar_quotes: true,
        executable_comments: false,
        string_prefixes: &[],
        charset_introducers: false,
        quoted_case: false,
        script: ScriptStyle::Statements {
            bodies: &[],
            delimiter_lines: false,
        },
    },
    guard: GuardRules {
        anywhere: &[],
        writes: &[],
        confirms: &[],
        errors_abort: false,
        ddl_commits: false,
    },
    text: TextRules {
        quotes: NameQuotes::Double,
        national_strings: false,
        table_name: TableName::Bare,
        qualified: false,
        page_schema: false,
        paging: Paging::LimitOffset,
        count: "COUNT",
        name_limit: NameLimit::Utf16(128),
        cast_text: "TEXT",
        like_sets: false,
    },
};

/// A shortcut of the SQL console. `namespace` is empty for the current one.
#[derive(Clone, Copy, Debug)]
pub enum MetaCommand<'a> {
    Tables { namespace: &'a str },
    Views { namespace: &'a str },
    Schemas,
    Databases,
    Describe { namespace: &'a str, table: &'a str },
}

impl SqlRules {
    pub fn quote(&self, name: &str) -> String {
        match self.text.quotes {
            NameQuotes::Double => format!("\"{}\"", name.replace('"', "\"\"")),
            NameQuotes::DoubleWithBackslash => {
                format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\"\""))
            }
            NameQuotes::Backtick => format!("`{}`", name.replace('`', "``")),
            NameQuotes::Bracket => format!("[{}]", name.replace(']', "]]")),
        }
    }

    /// Writes text as a plain string that the engine reads back unchanged.
    pub fn string(&self, value: &str) -> String {
        let quoted = value.replace('\'', "''");
        if self.lexical.backslash_strings {
            format!("'{}'", quoted.replace('\\', "\\\\"))
        } else if self.lexical.escape_strings && value.contains('\\') {
            format!("E'{}'", quoted.replace('\\', "\\\\"))
        } else if self.text.national_strings {
            format!("N'{quoted}'")
        } else {
            format!("'{quoted}'")
        }
    }

    /// The name under which the catalog lists `table`.
    pub fn listed_name(&self, table: &str) -> String {
        match self.text.table_name {
            TableName::WithSchema(schema) if !table.contains('.') => format!("{schema}.{table}"),
            TableName::WithSchema(_) | TableName::Bare | TableName::Within(_) => table.to_owned(),
        }
    }

    /// The name in a statement of a table that the catalog lists as `table`.
    pub fn table(&self, table: &str) -> String {
        match self.text.table_name {
            TableName::Bare => self.quote(table),
            TableName::Within(schema) => format!("{schema}.{}", self.quote(table)),
            TableName::WithSchema(_) => table
                .splitn(2, '.')
                .map(|part| self.quote(part))
                .collect::<Vec<_>>()
                .join("."),
        }
    }

    pub fn page(&self, request: &PageQueryRequest) -> String {
        let schema = request.schema.as_deref().filter(|name| !name.is_empty());
        let table = match schema {
            Some(schema) if self.text.page_schema => {
                format!("{}.{}", self.quote(schema), self.quote(&request.table))
            }
            _ => self.table(&request.table),
        };
        let filter = request
            .where_clause
            .as_ref()
            .map(|clause| format!(" WHERE {clause}"))
            .unwrap_or_default();
        let keys = request
            .order_by
            .iter()
            .map(|(column, descending)| {
                let direction = if *descending { "DESC" } else { "ASC" };
                format!("{} {direction}", self.quote(column))
            })
            .collect::<Vec<_>>();
        let order = if keys.is_empty() {
            String::new()
        } else {
            format!(" ORDER BY {}", keys.join(", "))
        };
        let (limit, offset) = (request.limit, request.offset);
        let range = match self.text.paging {
            Paging::LimitOffset => format!("LIMIT {limit} OFFSET {offset}"),
            Paging::OffsetFetch { needs_order } => {
                let order = if needs_order && keys.is_empty() {
                    "ORDER BY (SELECT NULL) "
                } else {
                    ""
                };
                format!("{order}OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")
            }
        };
        format!("SELECT * FROM {table}{filter}{order} {range}")
    }

    /// What limits the rows of a query: the text after `SELECT` and the text at the end.
    pub fn row_range(&self, limit: Option<u64>, offset: Option<u64>) -> (String, String) {
        let (mut head, mut tail) = (String::new(), String::new());
        match self.text.paging {
            Paging::LimitOffset => {
                if let Some(limit) = limit {
                    tail.push_str(&format!("\nLIMIT {limit}"));
                }
                if let Some(offset) = offset {
                    tail.push_str(&format!("\nOFFSET {offset}"));
                }
            }
            Paging::OffsetFetch { needs_order } => match (limit, offset) {
                (Some(limit), None) if needs_order => head = format!(" TOP ({limit})"),
                (Some(limit), None) => tail = format!("\nFETCH FIRST {limit} ROWS ONLY"),
                (Some(limit), Some(offset)) => {
                    tail = format!("\nOFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY");
                }
                (None, Some(offset)) => tail = format!("\nOFFSET {offset} ROWS"),
                (None, None) => (),
            },
        }
        (head, tail)
    }

    pub fn count(&self, table: &str, filter: Option<&str>) -> String {
        let filter = filter
            .filter(|clause| !clause.trim().is_empty())
            .map(|clause| format!(" WHERE {clause}"))
            .unwrap_or_default();
        format!(
            "SELECT {}(*) FROM {}{filter}",
            self.text.count,
            self.table(table)
        )
    }
}

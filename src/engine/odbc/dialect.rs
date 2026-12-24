//! Standard SQL, for a data source whose dialect is not known.
use crate::engine::{
    GuardRules, LexicalRules, NameLimit, NameQuotes, Paging, ScriptStyle, SqlRules, TableName,
    TextRules,
};

pub(super) static RULES: SqlRules = SqlRules {
    lexical: LexicalRules {
        backslash_strings: false,
        backslash_double_quotes: false,
        backslash_backticks: false,
        escape_strings: false,
        hash_comments: true,
        hash_in_names: false,
        bracket_names: true,
        dollar_quotes: false,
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

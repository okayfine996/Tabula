//! Snowflake reads backslash escapes in strings, but not in names.
use crate::engine::{
    GuardRules, LexicalRules, MetaCommand, NameLimit, NameQuotes, Paging, ScriptStyle, SqlRules,
    TableName, TextRules,
};

pub(super) static RULES: SqlRules = SqlRules {
    lexical: LexicalRules {
        backslash_strings: true,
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
        qualified: true,
        page_schema: true,
        paging: Paging::LimitOffset,
        count: "COUNT",
        name_limit: NameLimit::Utf16(128),
        cast_text: "VARCHAR",
        like_sets: false,
    },
};

pub(super) fn console(command: MetaCommand<'_>) -> Option<String> {
    Some(match command {
        MetaCommand::Tables { .. } => "SHOW TABLES;".into(),
        MetaCommand::Views { .. } => "SHOW VIEWS;".into(),
        MetaCommand::Schemas => "SHOW SCHEMAS;".into(),
        MetaCommand::Databases => "SHOW DATABASES;".into(),
        MetaCommand::Describe { .. } => return None,
    })
}

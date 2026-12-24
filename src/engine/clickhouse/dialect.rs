//! ClickHouse reads backslash escapes inside every kind of quote.
use crate::engine::{
    GuardRules, LexicalRules, MetaCommand, NameLimit, NameQuotes, Paging, ScriptStyle, SqlRules,
    TableName, TextRules,
};

pub(super) static RULES: SqlRules = SqlRules {
    lexical: LexicalRules {
        backslash_strings: true,
        backslash_double_quotes: true,
        backslash_backticks: true,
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
        writes: &["SYSTEM", "EXCHANGE"],
        confirms: &["SYSTEM", "EXCHANGE", "OPTIMIZE"],
        errors_abort: false,
        ddl_commits: false,
    },
    text: TextRules {
        quotes: NameQuotes::DoubleWithBackslash,
        national_strings: false,
        table_name: TableName::Bare,
        qualified: false,
        page_schema: false,
        paging: Paging::LimitOffset,
        count: "COUNT",
        name_limit: NameLimit::Utf16(128),
        cast_text: "String",
        like_sets: false,
    },
};

pub(super) fn console(command: MetaCommand<'_>) -> Option<String> {
    Some(match command {
        MetaCommand::Tables { .. } => "SHOW TABLES;".into(),
        MetaCommand::Views { .. } | MetaCommand::Schemas => return None,
        MetaCommand::Databases => "SHOW DATABASES;".into(),
        MetaCommand::Describe { table, .. } => format!("DESCRIBE TABLE {};", RULES.quote(table)),
    })
}

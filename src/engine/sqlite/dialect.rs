//! SQLite reads every quoting style of other engines.
use crate::engine::{
    GuardRules, LexicalRules, MetaCommand, NameLimit, NameQuotes, Paging, ScriptStyle, SqlRules,
    TableName, TextRules,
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
            bodies: &["TRIGGER"],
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
        table_name: TableName::Within("main"),
        qualified: false,
        page_schema: false,
        paging: Paging::LimitOffset,
        count: "COUNT",
        name_limit: NameLimit::Utf16(128),
        cast_text: "TEXT",
        like_sets: false,
    },
};

pub(super) fn console(command: MetaCommand<'_>) -> Option<String> {
    Some(match command {
        MetaCommand::Tables { .. } => "SELECT name AS table_name FROM sqlite_master WHERE type = \
                                       'table' AND name NOT LIKE 'sqlite_%' ORDER BY name;"
            .into(),
        MetaCommand::Views { .. } => {
            "SELECT name AS view_name FROM sqlite_master WHERE type = 'view' ORDER BY name;".into()
        }
        MetaCommand::Schemas => return None,
        MetaCommand::Databases => "PRAGMA database_list;".into(),
        MetaCommand::Describe { table, .. } => {
            format!("PRAGMA table_info({});", RULES.quote(table))
        }
    })
}

//! Oracle SQL and PL/SQL. `#` is part of names, `[` is a subscript, and `q'[…]'` is a string.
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
        hash_comments: false,
        hash_in_names: true,
        bracket_names: false,
        dollar_quotes: false,
        executable_comments: false,
        string_prefixes: b"N",
        charset_introducers: false,
        quoted_case: false,
        script: ScriptStyle::PlSql,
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
        paging: Paging::OffsetFetch { needs_order: false },
        count: "COUNT",
        name_limit: NameLimit::Utf16(128),
        cast_text: "VARCHAR2(4000)",
        like_sets: false,
    },
};

pub(super) fn console(command: MetaCommand<'_>) -> Option<String> {
    Some(match command {
        MetaCommand::Tables { .. } => {
            "SELECT table_name FROM user_tables ORDER BY table_name".into()
        }
        MetaCommand::Views { .. } => "SELECT view_name FROM user_views ORDER BY view_name".into(),
        MetaCommand::Schemas => "SELECT username AS schema_name FROM all_users ORDER BY 1".into(),
        MetaCommand::Databases => return None,
        MetaCommand::Describe { table, .. } => format!(
            "SELECT column_name, data_type, nullable, data_default FROM user_tab_columns WHERE \
             table_name = UPPER({}) ORDER BY column_id",
            RULES.string(table)
        ),
    })
}

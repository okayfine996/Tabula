//! The rules assume the default `sql_mode`.
use crate::engine::{
    GuardRules, LexicalRules, MetaCommand, NameLimit, NameQuotes, Paging, ScriptStyle, SqlRules,
    TableName, TextRules,
};

pub(super) static RULES: SqlRules = SqlRules {
    lexical: LexicalRules {
        backslash_strings: true,
        backslash_double_quotes: true,
        backslash_backticks: false,
        escape_strings: false,
        hash_comments: true,
        hash_in_names: false,
        bracket_names: true,
        dollar_quotes: false,
        executable_comments: true,
        string_prefixes: b"NBX",
        charset_introducers: true,
        quoted_case: false,
        script: ScriptStyle::Statements {
            bodies: &["FUNCTION", "PROCEDURE", "TRIGGER", "EVENT"],
            delimiter_lines: true,
        },
    },
    guard: GuardRules {
        anywhere: &["MYSQL_EXECUTABLE_COMMENT"],
        writes: &[],
        confirms: &[],
        errors_abort: false,
        ddl_commits: true,
    },
    text: TextRules {
        quotes: NameQuotes::Backtick,
        national_strings: false,
        table_name: TableName::Bare,
        qualified: true,
        page_schema: false,
        paging: Paging::LimitOffset,
        count: "COUNT",
        name_limit: NameLimit::Characters(64),
        cast_text: "CHAR",
        like_sets: false,
    },
};

pub(super) fn console(command: MetaCommand<'_>) -> Option<String> {
    let schema = |name: &str| {
        if name.is_empty() {
            "database()".to_owned()
        } else {
            RULES.string(name)
        }
    };
    Some(match command {
        MetaCommand::Tables { namespace } => format!(
            "SELECT table_name FROM information_schema.tables WHERE table_schema = {} AND \
             table_type IN ('BASE TABLE', 'SYSTEM VERSIONED') ORDER BY table_name;",
            schema(namespace)
        ),
        MetaCommand::Views { namespace } => format!(
            "SELECT table_name AS view_name FROM information_schema.views WHERE table_schema = {} \
             ORDER BY table_name;",
            schema(namespace)
        ),
        MetaCommand::Schemas => return None,
        MetaCommand::Databases => "SHOW DATABASES;".into(),
        MetaCommand::Describe { namespace, table } => format!(
            "SELECT column_name, column_type, is_nullable, column_default, extra FROM \
             information_schema.columns WHERE table_schema = {} AND table_name = {} ORDER BY \
             ordinal_position;",
            schema(namespace),
            RULES.string(table)
        ),
    })
}

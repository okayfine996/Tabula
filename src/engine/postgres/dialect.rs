//! PostgreSQL quotes with `E'…'` and `$tag$`, and `[` is a subscript.
use crate::engine::{
    GuardRules, LexicalRules, MetaCommand, NameLimit, NameQuotes, Paging, ScriptStyle, SqlRules,
    TableName, TextRules,
};

pub(super) static RULES: SqlRules = SqlRules {
    lexical: LexicalRules {
        backslash_strings: false,
        backslash_double_quotes: false,
        backslash_backticks: false,
        escape_strings: true,
        hash_comments: true,
        hash_in_names: false,
        bracket_names: false,
        dollar_quotes: true,
        executable_comments: false,
        string_prefixes: b"E",
        charset_introducers: false,
        quoted_case: true,
        script: ScriptStyle::Statements {
            bodies: &[],
            delimiter_lines: false,
        },
    },
    guard: GuardRules {
        anywhere: &["PG_CANCEL_BACKEND", "PG_TERMINATE_BACKEND"],
        writes: &[],
        confirms: &[],
        errors_abort: true,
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
        name_limit: NameLimit::Bytes(63),
        cast_text: "TEXT",
        like_sets: false,
    },
};

pub(super) fn console(command: MetaCommand<'_>) -> Option<String> {
    let schema = |name: &str| {
        if name.is_empty() {
            "current_schema()".to_owned()
        } else {
            RULES.string(name)
        }
    };
    Some(match command {
        MetaCommand::Tables { namespace } => format!(
            "SELECT tablename AS table_name FROM pg_catalog.pg_tables WHERE schemaname = {} ORDER \
             BY tablename;",
            schema(namespace)
        ),
        MetaCommand::Views { namespace } => format!(
            "SELECT viewname AS view_name FROM pg_catalog.pg_views WHERE schemaname = {} ORDER BY \
             viewname;",
            schema(namespace)
        ),
        MetaCommand::Schemas => "SELECT nspname AS schema_name FROM pg_catalog.pg_namespace WHERE \
                                 nspname NOT LIKE 'pg_%' AND nspname <> 'information_schema' \
                                 ORDER BY nspname;"
            .into(),
        MetaCommand::Databases => {
            "SELECT datname AS database_name FROM pg_catalog.pg_database ORDER BY datname;".into()
        }
        MetaCommand::Describe { namespace, table } => format!(
            "SELECT column_name, data_type, is_nullable, column_default FROM \
             information_schema.columns WHERE table_schema = {} AND table_name = {} ORDER BY \
             ordinal_position;",
            schema(namespace),
            RULES.string(table)
        ),
    })
}

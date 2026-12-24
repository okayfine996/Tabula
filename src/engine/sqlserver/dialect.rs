//! T-SQL. `#` begins the name of a temporary table.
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
        hash_in_names: false,
        bracket_names: true,
        dollar_quotes: false,
        executable_comments: false,
        string_prefixes: b"N",
        charset_introducers: false,
        quoted_case: false,
        script: ScriptStyle::Batches,
    },
    guard: GuardRules {
        anywhere: &[],
        writes: &[],
        confirms: &[],
        errors_abort: false,
        ddl_commits: false,
    },
    text: TextRules {
        quotes: NameQuotes::Bracket,
        national_strings: true,
        table_name: TableName::WithSchema("dbo"),
        qualified: false,
        page_schema: false,
        paging: Paging::OffsetFetch { needs_order: true },
        count: "COUNT_BIG",
        name_limit: NameLimit::Utf16(128),
        cast_text: "NVARCHAR(MAX)",
        like_sets: true,
    },
};

pub(super) fn console(command: MetaCommand<'_>) -> Option<String> {
    Some(match command {
        MetaCommand::Tables { .. } => "SELECT s.name AS schema_name, t.name AS table_name FROM \
                                       sys.tables t JOIN sys.schemas s ON s.schema_id = \
                                       t.schema_id ORDER BY s.name, t.name;"
            .into(),
        MetaCommand::Views { .. } => "SELECT s.name AS schema_name, v.name AS view_name FROM \
                                      sys.views v JOIN sys.schemas s ON s.schema_id = v.schema_id \
                                      ORDER BY s.name, v.name;"
            .into(),
        MetaCommand::Schemas => "SELECT name AS schema_name FROM sys.schemas ORDER BY name;".into(),
        MetaCommand::Databases => {
            "SELECT name AS database_name FROM sys.databases ORDER BY name;".into()
        }
        MetaCommand::Describe { table, .. } => format!(
            "SELECT column_name, data_type, is_nullable, column_default FROM \
             information_schema.columns WHERE table_name = {} ORDER BY ordinal_position;",
            RULES.string(table)
        ),
    })
}

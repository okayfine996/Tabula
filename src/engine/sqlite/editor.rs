//! Words for the query editor.
use crate::engine::{EditorRules, NameRules, SNIPPETS};

pub(super) static RULES: EditorRules = EditorRules {
    language: "sql-sqlite",
    quoted_names: true,
    highlights: &["COLLATE", "CONFLICT", "NOTHING", "WITHOUT"],
    keywords: &[
        "PRAGMA",
        "GLOB",
        "WITHOUT ROWID",
        "AUTOINCREMENT",
        "RETURNING",
        "ON CONFLICT",
        "DO NOTHING",
        "DO UPDATE",
    ],
    functions: &["IFNULL", "GROUP_CONCAT", "JSON_EXTRACT", "JULIANDAY"],
    snippets: SNIPPETS,
    names: Some(&NAMES),
};

static NAMES: NameRules = NameRules {
    hidden_columns: &["rowid", "oid", "_rowid_"],
    system_tables: &["sqlite_", "pragma_"],
    words: &[],
    word_arguments: &[],
    whole_rows: false,
    implicit_names: false,
    quoted_text: true,
    table_case: false,
    unlisted: Some(unlisted),
};

/// Temporary and attached tables, and modules that can be read like a table.
fn unlisted(_: &str) -> String {
    "SELECT name FROM pragma_table_list UNION SELECT name FROM pragma_module_list".into()
}

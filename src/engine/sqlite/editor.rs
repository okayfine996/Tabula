//! Words for the query editor.
use crate::engine::{EditorRules, SNIPPETS};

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
};

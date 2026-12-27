//! Words for the query editor.
use crate::engine::{EditorRules, SNIPPETS};

pub(super) static RULES: EditorRules = EditorRules {
    language: "sql",
    quoted_names: true,
    highlights: &[],
    keywords: &[
        "QUALIFY",
        "VARIANT",
        "FLATTEN",
        "MERGE INTO",
        "COPY INTO",
        "STAGE",
        "WAREHOUSE",
        "TIME TRAVEL",
        "ZERO COPY CLONE",
        "TRY_CAST",
        "IFF",
    ],
    functions: &[
        "IFF",
        "IFNULL",
        "ZEROIFNULL",
        "PARSE_JSON",
        "OBJECT_CONSTRUCT",
        "ARRAY_AGG",
        "DATE_TRUNC",
        "DATEDIFF",
        "GET_DDL",
        "FLATTEN",
    ],
    snippets: SNIPPETS,
    names: None,
};

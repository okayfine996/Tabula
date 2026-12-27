//! Words for the query editor.
use crate::engine::{EditorRules, SNIPPETS};

pub(super) static RULES: EditorRules = EditorRules {
    language: "sql",
    quoted_names: true,
    highlights: &[],
    keywords: &[
        "TOP",
        "NOLOCK",
        "MERGE INTO",
        "CROSS APPLY",
        "OUTER APPLY",
        "NVARCHAR",
        "DATETIME2",
        "IDENTITY",
        "OFFSET",
        "FETCH NEXT",
        "OUTPUT",
        "GO",
    ],
    functions: &[
        "ISNULL",
        "GETDATE",
        "SYSDATETIME",
        "DATEADD",
        "DATEDIFF",
        "FORMAT",
        "STRING_AGG",
        "LEN",
        "CHARINDEX",
        "TRY_CONVERT",
        "IIF",
    ],
    snippets: SNIPPETS,
    names: None,
};

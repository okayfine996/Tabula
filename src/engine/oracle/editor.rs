//! Words for the query editor.
use crate::engine::{EditorRules, SNIPPETS};

pub(super) static RULES: EditorRules = EditorRules {
    language: "sql",
    quoted_names: true,
    highlights: &[],
    keywords: &[
        "CONNECT BY",
        "START WITH",
        "FETCH FIRST",
        "MERGE INTO",
        "ROWNUM",
        "ROWID",
        "DUAL",
        "NVARCHAR2",
        "VARCHAR2",
        "CLOB",
        "BLOB",
        "SYSDATE",
        "SYSTIMESTAMP",
        "SEQUENCE",
        "MINUS",
    ],
    functions: &[
        "NVL",
        "NVL2",
        "DECODE",
        "TO_CHAR",
        "TO_DATE",
        "TO_TIMESTAMP",
        "LISTAGG",
        "REGEXP_LIKE",
        "SYS_CONTEXT",
    ],
    snippets: SNIPPETS,
    names: None,
};

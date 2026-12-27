//! Words for the query editor.
use crate::engine::{EditorRules, SNIPPETS};

pub(super) static RULES: EditorRules = EditorRules {
    language: "sql-clickhouse",
    quoted_names: true,
    highlights: &["FINAL"],
    keywords: &[
        "FINAL",
        "SAMPLE",
        "PREWHERE",
        "ARRAY JOIN",
        "GLOBAL IN",
        "SETTINGS",
        "FORMAT",
        "MergeTree",
        "ReplacingMergeTree",
        "MATERIALIZED",
        "TTL",
    ],
    functions: &[
        "toDate",
        "toDateTime",
        "toString",
        "toInt64",
        "countIf",
        "sumIf",
        "uniqExact",
        "quantile",
        "arrayJoin",
        "JSONExtractString",
        "multiIf",
    ],
    snippets: SNIPPETS,
    names: None,
};

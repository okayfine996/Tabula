//! Words that the query editor knows about an engine.

/// Editor support. It only advises, so a missing word does no harm.
#[derive(Debug)]
pub struct EditorRules {
    /// The language of the highlighter. An engine with [`EditorRules::highlights`] has its own.
    pub language: &'static str,
    /// Whether double quotes hold a name, as in standard SQL, and not a text.
    pub quoted_names: bool,
    /// Words that the shared SQL grammar does not highlight as keywords.
    pub highlights: &'static [&'static str],
    /// Completed in addition to the words of standard SQL.
    pub keywords: &'static [&'static str],
    /// Completed in addition to the functions of standard SQL.
    pub functions: &'static [&'static str],
    /// Templates with their titles.
    pub snippets: &'static [(&'static str, &'static str)],
}

/// Templates in standard SQL.
pub const SNIPPETS: &[(&str, &str)] = &[
    (
        "CTE 查询模板",
        "WITH cte AS (\n  SELECT *\n  FROM table_name\n  WHERE id > 0\n)\nSELECT * FROM cte LIMIT \
         100;",
    ),
    (
        "窗口排名 ROW_NUMBER",
        "SELECT *, ROW_NUMBER() OVER (PARTITION BY group_col ORDER BY created_at DESC) AS \
         rn\nFROM table_name;",
    ),
    (
        "分组统计 GROUP BY",
        "SELECT group_col, COUNT(*) AS cnt\nFROM table_name\nGROUP BY group_col\nORDER BY cnt \
         DESC;",
    ),
];

/// Standard SQL.
pub static PLAIN: EditorRules = EditorRules {
    language: "sql",
    quoted_names: true,
    highlights: &[],
    keywords: &[],
    functions: &[],
    snippets: SNIPPETS,
};

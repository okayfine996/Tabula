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
    /// How names in a query are compared with the database. `None` until this is tested with a
    /// real server, and then no name is reported as missing.
    pub names: Option<&'static NameRules>,
}

/// Names that a query can use although the table or the list of tables does not show them.
/// Without them, a correct name would be reported as missing.
#[derive(Debug)]
pub struct NameRules {
    /// Columns that every table has.
    pub hidden_columns: &'static [&'static str],
    /// Tables of the system that need no schema. A name that only starts like one of them is
    /// left unverified.
    pub system_tables: &'static [&'static str],
    /// Functions without parentheses, which look like columns.
    pub words: &'static [&'static str],
    /// Functions with an argument that is a word and not a column, and its position.
    pub word_arguments: &'static [(&'static str, usize)],
    /// The name of a table stands for its whole row, such as in `to_json(users)`.
    pub whole_rows: bool,
    /// The result of an expression such as `count(*)` has a short name that `ORDER BY` can use.
    pub implicit_names: bool,
    /// A name in double quotes that is no column is read as text.
    pub quoted_text: bool,
    /// Tables can differ only in the case of their name.
    pub table_case: bool,
    /// Lists the relations of this schema that the lists of tables and views leave out, or
    /// `None` if there are none.
    pub unlisted: Option<fn(namespace: &str) -> String>,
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
    names: None,
};

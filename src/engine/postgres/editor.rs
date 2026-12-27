//! Words for the query editor.
use crate::{
    config::connection::DatabaseKind,
    db::string_literal,
    engine::{EditorRules, NameRules},
};

pub(super) static RULES: EditorRules = EditorRules {
    language: "sql-postgres",
    quoted_names: true,
    highlights: &[
        "ILIKE",
        "JSONB",
        "LATERAL",
        "RETURNING",
        "SERIAL",
        "BIGSERIAL",
        "SIMILAR",
        "TABLESAMPLE",
        "UNNEST",
        "VACUUM",
    ],
    keywords: &[
        "ILIKE",
        "RETURNING",
        "SERIAL",
        "BIGSERIAL",
        "JSONB",
        "LATERAL",
        "FILTER",
        "ON CONFLICT",
        "DO NOTHING",
        "DO UPDATE",
        "GENERATED ALWAYS AS IDENTITY",
    ],
    functions: &[
        "STRING_AGG",
        "ARRAY_AGG",
        "JSONB_BUILD_OBJECT",
        "DATE_TRUNC",
        "GENERATE_SERIES",
    ],
    snippets: &[
        (
            "CTE 查询模板",
            "WITH cte AS (\n  SELECT *\n  FROM table_name\n  WHERE id > 0\n)\nSELECT * FROM cte \
             LIMIT 100;",
        ),
        (
            "窗口排名 ROW_NUMBER",
            "SELECT *, ROW_NUMBER() OVER (PARTITION BY group_col ORDER BY created_at DESC) AS \
             rn\nFROM table_name;",
        ),
        (
            "冲突更新 UPSERT",
            "INSERT INTO table_name (id, name)\nVALUES (1, 'value')\nON CONFLICT (id) DO UPDATE \
             SET name = EXCLUDED.name;",
        ),
    ],
    names: Some(&NAMES),
};

static NAMES: NameRules = NameRules {
    hidden_columns: &["ctid", "xmin", "xmax", "cmin", "cmax", "tableoid"],
    system_tables: &["pg_"],
    words: &[
        "current_catalog",
        "current_role",
        "current_schema",
        "current_user",
        "session_user",
        "system_user",
        "user",
    ],
    word_arguments: &[("normalize", 1)],
    whole_rows: true,
    implicit_names: true,
    quoted_text: false,
    table_case: false,
    unlisted: Some(unlisted),
};

/// Materialized views, foreign tables and sequences, and what the search path adds.
fn unlisted(namespace: &str) -> String {
    let schema = string_literal(&DatabaseKind::Postgres, namespace);
    format!(
        "SELECT c.relname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = \
         c.relnamespace WHERE c.relkind IN ('r','p','v','m','f','S') AND (n.nspname = {schema} OR \
         pg_catalog.pg_table_is_visible(c.oid))"
    )
}

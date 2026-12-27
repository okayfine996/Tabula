//! Words for the query editor.
use crate::engine::EditorRules;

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
};

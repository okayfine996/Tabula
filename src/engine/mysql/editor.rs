//! Words for the query editor.
use crate::engine::EditorRules;

pub(super) static RULES: EditorRules = EditorRules {
    language: "sql-mysql",
    quoted_names: false,
    highlights: &[
        "AUTO_INCREMENT",
        "CHARSET",
        "ENGINE",
        "LOCK",
        "REPLACE",
        "ROLLUP",
        "SHOW",
        "STRAIGHT_JOIN",
        "UNSIGNED",
        "ZEROFILL",
    ],
    keywords: &[
        "REPLACE INTO",
        "SHOW TABLES",
        "SHOW DATABASES",
        "DESCRIBE",
        "AUTO_INCREMENT",
        "STRAIGHT_JOIN",
        "ON DUPLICATE KEY UPDATE",
        "UNSIGNED",
        "RETURNING",
        "SEQUENCE",
    ],
    functions: &[
        "IFNULL",
        "DATE_FORMAT",
        "GROUP_CONCAT",
        "CONCAT",
        "DATEDIFF",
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
            "INSERT INTO table_name (id, name)\nVALUES (1, 'value')\nON DUPLICATE KEY UPDATE name \
             = VALUES(name);",
        ),
    ],
};

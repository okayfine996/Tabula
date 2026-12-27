//! Words for the query editor.
use crate::{
    config::connection::DatabaseKind,
    db::string_literal,
    engine::{EditorRules, NameRules},
};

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
    names: Some(&NAMES),
};

/// MariaDB and MySQL. `ROW_START` and `ROW_END` belong to the versioned tables of MariaDB.
static NAMES: NameRules = NameRules {
    hidden_columns: &["_rowid", "row_start", "row_end"],
    // MariaDB has a table for every range, such as `seq_1_to_10`.
    system_tables: &["dual", "seq_"],
    words: &[
        "current_role",
        "current_user",
        "localtime",
        "localtimestamp",
        "utc_date",
        "utc_time",
        "utc_timestamp",
    ],
    word_arguments: &[("timestampdiff", 0), ("timestampadd", 0), ("get_format", 0)],
    whole_rows: false,
    implicit_names: false,
    quoted_text: false,
    table_case: true,
    unlisted: Some(unlisted),
};

/// Sequences of MariaDB and the views of the system.
fn unlisted(namespace: &str) -> String {
    let schema = string_literal(&DatabaseKind::Mysql, namespace);
    format!("SELECT table_name FROM information_schema.tables WHERE table_schema = {schema}")
}

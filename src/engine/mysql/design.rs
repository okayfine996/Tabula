//! Tables of MySQL and MariaDB.
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;

use super::dialect::RULES as SQL;
use crate::{
    db::{
        ddl::{
            ColumnChange,
            FieldAction::{Comment, Rename, SetDefault, Type},
            TableOptions, drop_column_sql,
        },
        schema::{TableColumn, TableSchema},
        schema_diff,
    },
    engine::{
        ColumnDifference, ColumnTarget, DesignRules, DropIndex, ForeignKeyActions, ForeignKeyRules,
        Identity, TableDesign, TableOption, Wanted,
    },
    i18n::tr,
};

pub(super) struct Design;

static RULES: DesignRules = DesignRules {
    changes: &[Rename, Type, SetDefault, Comment],
    identity: Some(Identity::AfterConstraints("AUTO_INCREMENT")),
    default_first: false,
    inline_comments: true,
    new_table_options: &[
        TableOption::Comment,
        TableOption::Engine("InnoDB"),
        TableOption::Charset("utf8mb4"),
        TableOption::Collation("utf8mb4_unicode_ci"),
    ],
    table_options: &[
        TableOption::Comment,
        TableOption::Engine("InnoDB"),
        TableOption::Charset("utf8mb4"),
        TableOption::Collation("utf8mb4_unicode_ci"),
    ],
    time_defaults: &[],
    add_column: "ADD COLUMN",
    drop_foreign_key: "DROP FOREIGN KEY",
    drop_check: "DROP CHECK",
    drop_index: DropIndex::OnTable,
    index_schema: None,
    has_keys: true,
    adds_keys: true,
    foreign_key_actions: ForeignKeyActions::All,
    foreign_key_rules: ForeignKeyRules {
        writes_restrict: true,
        restrict_differs: false,
        sets_default: false,
    },
    alters_columns: true,
    reuses_ddl: false,
    index_methods: &[("btree", ""), ("hash", " USING HASH")],
    missing_defaults: &[],
    key_type: "BIGINT",
    indexes_foreign_keys: true,
    clear_table: "TRUNCATE TABLE",
    text_type: "TEXT",
    types: &[
        "INT",
        "BIGINT",
        "TEXT",
        "VARCHAR(255)",
        "DATE",
        "DATETIME",
        "TIMESTAMP",
        "DECIMAL(10,2)",
        "BOOLEAN",
        "JSON",
        "BLOB",
    ],
};

impl TableDesign for Design {
    fn rules(&self) -> &'static DesignRules {
        &RULES
    }

    fn change(&self, target: &ColumnTarget<'_>, change: &ColumnChange) -> Result<String> {
        let table = target.table;
        let field = SQL.quote(&target.column.name);
        let (schema, column) = (target.schema, target.column);
        let clause = match change {
            ColumnChange::Rename { new_name, .. } => {
                let original = definition(schema, column)?;
                format!("CHANGE COLUMN {field} {} {original}", SQL.quote(new_name))
            }
            ColumnChange::Type { data_type, .. } => {
                let (_, suffix) = split_type(definition(schema, column)?, &column.data_type)?;
                format!("MODIFY COLUMN {field} {data_type}{suffix}")
            }
            ColumnChange::Nullable { nullable, .. } => {
                let (data_type, suffix) =
                    split_type(definition(schema, column)?, &column.data_type)?;
                let suffix = with_nullability(suffix, *nullable)?;
                format!("MODIFY COLUMN {field} {data_type}{suffix}")
            }
            ColumnChange::Default {
                value: Some(value), ..
            } => format!("ALTER COLUMN {field} SET DEFAULT {value}"),
            ColumnChange::Default { value: None, .. } => {
                format!("ALTER COLUMN {field} DROP DEFAULT")
            }
            ColumnChange::Comment { text, .. } => {
                let definition = with_comment(definition(schema, column)?, &SQL.string(text))?;
                format!("MODIFY COLUMN {field} {definition}")
            }
        };
        Ok(format!("ALTER TABLE {table} {clause};"))
    }

    fn redefine(
        &self,
        target: &ColumnTarget<'_>,
        data_type: &str,
        nullable: bool,
    ) -> Result<Option<String>> {
        let column = target.column;
        let (_, suffix) = split_type(definition(target.schema, column)?, &column.data_type)?;
        Ok(Some(format!(
            "ALTER TABLE {} MODIFY COLUMN {} {data_type}{};",
            target.table,
            SQL.quote(&column.name),
            with_nullability(suffix, nullable)?
        )))
    }

    fn drop_column(&self, target: &ColumnTarget<'_>) -> Vec<String> {
        vec![drop_column_sql(&SQL, target)]
    }

    fn table_clause(&self, options: &TableOptions) -> String {
        option_clauses(options)
            .iter()
            .map(|clause| format!(" {clause}"))
            .collect()
    }

    fn change_options(&self, table: &str, options: &TableOptions) -> Option<String> {
        let clauses = option_clauses(options);
        (!clauses.is_empty()).then(|| format!("ALTER TABLE {table} {};", clauses.join(" ")))
    }

    fn copies_keys(&self) -> bool {
        true
    }

    fn duplicate(&self, source: &str, target: &str, with_data: bool) -> String {
        let create = format!("CREATE TABLE {target} LIKE {source};");
        if with_data {
            format!("{create}\nINSERT INTO {target} SELECT * FROM {source};")
        } else {
            create
        }
    }

    fn model_identity(&self, _data_type: &str, primary: bool) -> Option<&'static str> {
        primary.then_some("AUTO_INCREMENT")
    }

    /// `MODIFY` replaces the whole definition. Anything left out would be lost.
    fn conform(
        &self,
        target: &ColumnTarget<'_>,
        wanted: &mut Wanted<'_>,
    ) -> Result<Option<String>> {
        Ok(Some(format!(
            "ALTER TABLE {} MODIFY COLUMN {};\n",
            target.table,
            (wanted.definition)()
        )))
    }

    fn copy_column(
        &self,
        table: &str,
        source: &TableColumn,
        _differs: ColumnDifference,
    ) -> Vec<String> {
        vec![format!(
            "ALTER TABLE {table} MODIFY COLUMN {};",
            schema_diff::column_definition(&SQL, &RULES, source)
        )]
    }

    fn canonical_type(&self, name: &mut String, size: &mut String, _suffix: &str) {
        match name.as_str() {
            "integer" => *name = "int".into(),
            "bool" | "boolean" => {
                *size = "1".into();
                *name = "tinyint".into();
            }
            "numeric" | "dec" => *name = "decimal".into(),
            _ => {}
        }
        match name.as_str() {
            // Only a display width.
            "int" | "bigint" | "smallint" | "mediumint" => size.clear(),
            "tinyint" if size != "1" => size.clear(),
            "decimal" if size.is_empty() => *size = "10,0".into(),
            "char" if size.is_empty() => *size = "1".into(),
            _ => {}
        }
    }

    fn is_native_type(&self, declaration: &str) -> bool {
        static TYPES: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
            Regex::new(
                r"(?i)^(?:YEAR(?:\(4\))?|TINYBLOB|MEDIUMBLOB|LONGBLOB|(?:TINYINT|SMALLINT|MEDIUMINT|INT|BIGINT|DECIMAL|FLOAT|DOUBLE)(?:\([0-9]{1,3}(?:,[0-9]{1,2})?\))? UNSIGNED|GEOMETRY|POINT|LINESTRING|POLYGON|MULTIPOINT|MULTILINESTRING|MULTIPOLYGON|(?:ENUM|SET)\('[^'\\]*'(?:,'[^'\\]*')*\))$",
            )
        });
        TYPES
            .as_ref()
            .is_ok_and(|types| types.is_match(declaration))
    }
}

fn option_clauses(options: &TableOptions) -> Vec<String> {
    let mut clauses = Vec::new();
    if let Some(engine) = options.engine.as_deref().filter(|s| !s.trim().is_empty())
        && engine
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        clauses.push(format!("ENGINE={}", engine.trim()));
    }
    if let Some(charset) = options.charset.as_deref().filter(|s| !s.trim().is_empty())
        && charset
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        clauses.push(format!("DEFAULT CHARSET={}", charset.trim()));
    }
    if let Some(collation) = options
        .collation
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        && collation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        clauses.push(format!("COLLATE={}", collation.trim()));
    }
    if let Some(comment) = options.comment.as_deref().filter(|s| !s.is_empty()) {
        clauses.push(format!("COMMENT={}", SQL.string(comment)));
    }
    clauses
}

// MODIFY and CHANGE replace the entire column definition. Reuse SHOW CREATE TABLE
// verbatim to retain collation, quoted defaults, comments and ON UPDATE clauses.
// Never try to reconstruct a string default from unquoted metadata.
fn definition<'a>(schema: &'a TableSchema, column: &TableColumn) -> Result<&'a str> {
    let prefix = SQL.quote(&column.name);
    schema
        .ddl
        .lines()
        .find_map(|line| {
            let rest = line.trim().strip_prefix(&prefix)?.strip_prefix(' ')?.trim();
            (!rest.is_empty()).then(|| rest.trim_end_matches(','))
        })
        .context(tr("无法完整保留原有字段定义，请在 SQL 编辑器中修改"))
}

fn split_type<'a>(definition: &'a str, original_type: &str) -> Result<(&'a str, &'a str)> {
    let (data_type, suffix) = definition
        .split_at_checked(original_type.len())
        .context(tr("无法识别原有字段类型"))?;
    ensure!(
        data_type.eq_ignore_ascii_case(original_type)
            && (suffix.is_empty() || suffix.starts_with(' ')),
        tr("无法完整保留原有字段类型，请在 SQL 编辑器中修改")
    );
    Ok((data_type, suffix))
}

/// Replaces the comment in a definition from `SHOW CREATE TABLE`. MariaDB writes column checks
/// after the comment, so a new comment goes before them.
fn with_comment(definition: &str, literal: &str) -> Result<String> {
    let bytes = definition.as_bytes();
    let (mut start, mut end) = (definition.len(), definition.len());
    let mut depth = 0_usize;
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let rest = &bytes[at..];
        if depth == 0 && rest.starts_with(b" COMMENT '") {
            start = at;
            end = quoted_end(bytes, at + " COMMENT ".len())?;
            break;
        }
        if depth == 0 && start == definition.len() && rest.starts_with(b" CHECK (") {
            (start, end) = (at, at);
        }
        match byte {
            b'\'' | b'`' | b'"' => at = quoted_end(bytes, at)?,
            b'(' => {
                depth += 1;
                at += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                at += 1;
            }
            _ => at += 1,
        }
    }
    let (Some(before), Some(after)) = (definition.get(..start), definition.get(end..)) else {
        bail!(tr("无法完整保留原有字段定义，请在 SQL 编辑器中修改"))
    };
    Ok(format!("{before} COMMENT {literal}{after}"))
}

/// The position after the quoted text that starts at `at`.
fn quoted_end(bytes: &[u8], at: usize) -> Result<usize> {
    let quote = *bytes.get(at).context(tr("字段定义不完整"))?;
    let mut next = at + 1;
    while let Some(&byte) = bytes.get(next) {
        if byte == b'\\' && quote == b'\'' {
            next += 2;
        } else if byte != quote {
            next += 1;
        } else if bytes.get(next + 1) == Some(&quote) {
            next += 2;
        } else {
            return Ok(next + 1);
        }
    }
    bail!(tr("无法识别原有字段定义中的引号"))
}

fn with_nullability(suffix: &str, nullable: bool) -> Result<String> {
    static PARTS: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^((?: CHARACTER SET [a-z0-9_]+)?(?: COLLATE [a-z0-9_]+)?)( NOT NULL| NULL)?( DEFAULT NULL)?(.*)$",
        )
    });
    let parts = PARTS
        .as_ref()
        .map_err(Clone::clone)?
        .captures(suffix)
        .context(tr("无法判断原有空值约束"))?;
    let tail = parts.get(4).context(tr("缺少字段约束"))?.as_str();
    ensure!(
        tail.is_empty() || tail.starts_with(' '),
        tr("无法判断原有空值约束")
    );
    let nullability = if nullable { " NULL" } else { " NOT NULL" };
    let default = if nullable && parts.get(3).is_some() {
        " DEFAULT NULL"
    } else {
        ""
    };
    let charset = parts.get(1).context(tr("缺少字符集信息"))?.as_str();
    Ok(format!("{charset}{nullability}{default}{tail}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_change_only_the_nullability() -> Result<()> {
        assert_eq!(
            with_nullability(
                " CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL DEFAULT 'new' COMMENT '标签'",
                false,
            )?,
            " CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL DEFAULT 'new' COMMENT '标签'"
        );
        assert_eq!(
            with_nullability(" DEFAULT NULL COMMENT 'NULL'", false)?,
            " NOT NULL COMMENT 'NULL'"
        );
        assert_eq!(
            with_nullability(" NOT NULL DEFAULT 'abc'", true)?,
            " NULL DEFAULT 'abc'"
        );
        Ok(())
    }

    #[test]
    fn test_should_escape_backslashes_in_a_table_comment() {
        let options = TableOptions {
            comment: Some(r"C:\".into()),
            ..Default::default()
        };
        assert_eq!(option_clauses(&options), [r"COMMENT='C:\\'"]);
    }

    #[test]
    fn test_should_replace_only_the_comment_in_a_mysql_definition() -> Result<()> {
        for (before, after) in [
            ("int NOT NULL", "int NOT NULL COMMENT 'new'"),
            (
                "varchar(9) DEFAULT 'a COMMENT ''b' COMMENT 'old ''x\\\\'",
                "varchar(9) DEFAULT 'a COMMENT ''b' COMMENT 'new'",
            ),
            (
                "longtext DEFAULT NULL COMMENT 'old' CHECK (json_valid(`a`))",
                "longtext DEFAULT NULL COMMENT 'new' CHECK (json_valid(`a`))",
            ),
            (
                "longtext DEFAULT NULL CHECK (`a` <> ' COMMENT ')",
                "longtext DEFAULT NULL COMMENT 'new' CHECK (`a` <> ' COMMENT ')",
            ),
            (
                "int GENERATED ALWAYS AS (length(' COMMENT ')) VIRTUAL",
                "int GENERATED ALWAYS AS (length(' COMMENT ')) VIRTUAL COMMENT 'new'",
            ),
        ] {
            assert_eq!(with_comment(before, "'new'")?, after);
        }
        assert!(with_comment("varchar(9) DEFAULT 'open", "'new'").is_err());
        Ok(())
    }
}

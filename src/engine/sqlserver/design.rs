//! Tables of SQL Server. Defaults are constraints and comments are extended properties.
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;

use super::dialect::RULES as SQL;
use crate::{
    db::{
        ddl::{
            ColumnChange,
            FieldAction::{Comment, Rename, SetDefault, Type},
        },
        schema::TableColumn,
    },
    engine::{
        ColumnTarget, DesignRules, DropIndex, ForeignKeyActions, ForeignKeyRules, Identity, Stored,
        TableDesign, TableOption, Wanted,
    },
};

pub(super) struct Design;

static RULES: DesignRules = DesignRules {
    changes: &[Rename, Type, SetDefault, Comment],
    identity: Some(Identity::BeforeConstraints("IDENTITY(1,1)")),
    default_first: false,
    inline_comments: false,
    new_table_options: &[TableOption::Comment],
    table_options: &[TableOption::Comment],
    time_defaults: &[],
    add_column: "ADD",
    drop_foreign_key: "DROP CONSTRAINT",
    drop_check: "DROP CONSTRAINT",
    drop_index: DropIndex::OnTable,
    index_schema: None,
    has_keys: true,
    adds_keys: true,
    foreign_key_actions: ForeignKeyActions::All,
    foreign_key_rules: ForeignKeyRules {
        writes_restrict: false,
        restrict_differs: false,
        sets_default: true,
    },
    alters_columns: true,
    reuses_ddl: false,
    index_methods: &[],
    missing_defaults: &["TRUE", "FALSE", "CURRENT_DATE", "CURRENT_TIME"],
    key_type: "BIGINT",
    indexes_foreign_keys: false,
    clear_table: "TRUNCATE TABLE",
    text_type: "NVARCHAR(255)",
    types: &[
        "INT",
        "BIGINT",
        "NVARCHAR(255)",
        "NVARCHAR(MAX)",
        "DATE",
        "DATETIME2",
        "DECIMAL(10,2)",
        "BIT",
        "UNIQUEIDENTIFIER",
        "VARBINARY(MAX)",
    ],
};

impl TableDesign for Design {
    fn rules(&self) -> &'static DesignRules {
        &RULES
    }

    fn change(&self, target: &ColumnTarget<'_>, change: &ColumnChange) -> Result<String> {
        let table = target.table;
        let field = SQL.quote(&target.column.name);
        let column = target.column;
        Ok(match change {
            ColumnChange::Rename { new_name, .. } => format!(
                "EXEC sp_rename {}, {}, N'COLUMN';",
                text(&format!("{table}.{field}")),
                text(new_name)
            ),
            ColumnChange::Type { data_type, .. } => {
                definition(table, column, data_type, column.nullable)
            }
            ColumnChange::Nullable { nullable, .. } => {
                definition(table, column, &column.data_type, *nullable)
            }
            ColumnChange::Default {
                value: Some(value), ..
            } => set_default(table, column, value),
            ColumnChange::Default { value: None, .. } => drop_default(table, &column.name),
            ColumnChange::Comment { text, .. } => {
                let stored = if column.comment.is_some() {
                    Stored::Yes
                } else {
                    Stored::No
                };
                comment(&target.schema.name, Some(&column.name), stored, text)
            }
        })
    }

    fn redefine(
        &self,
        target: &ColumnTarget<'_>,
        data_type: &str,
        nullable: bool,
    ) -> Result<Option<String>> {
        Ok(Some(definition(
            target.table,
            target.column,
            data_type,
            nullable,
        )))
    }

    fn default_value(&self, value: &str) -> String {
        default_value(value)
    }

    fn plain_default(&self, value: &str) -> String {
        plain_default(value)
    }

    fn drop_column(&self, target: &ColumnTarget<'_>) -> Vec<String> {
        drop_column(target.table, target.column)
    }

    fn comment(
        &self,
        _table: &str,
        listed: &str,
        column: Option<&str>,
        stored: Stored,
        text: &str,
    ) -> Option<String> {
        Some(comment(listed, column, stored, text))
    }

    fn duplicate(&self, source: &str, target: &str, with_data: bool) -> String {
        let filter = if with_data { "" } else { " WHERE 1 = 0" };
        format!("SELECT * INTO {target} FROM {source}{filter};")
    }

    fn model_identity(&self, _data_type: &str, _primary: bool) -> Option<&'static str> {
        Some("IDENTITY(1,1)")
    }

    /// The default of the live column decides how the type can change.
    fn conform(
        &self,
        target: &ColumnTarget<'_>,
        wanted: &mut Wanted<'_>,
    ) -> Result<Option<String>> {
        let mut sql = definition(
            target.table,
            target.column,
            wanted.data_type,
            wanted.nullable,
        );
        sql.push('\n');
        Ok(Some(sql))
    }

    fn canonical_type(&self, name: &mut String, _size: &mut String, _suffix: &str) {
        if name == "integer" {
            *name = "int".into();
        }
    }

    fn is_native_type(&self, declaration: &str) -> bool {
        static TYPES: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
            Regex::new(
                r"(?i)^(?:UNIQUEIDENTIFIER|MONEY|SMALLMONEY|SMALLDATETIME|DATETIMEOFFSET(?:\([0-7]\))?|NTEXT|IMAGE)$",
            )
        });
        TYPES
            .as_ref()
            .is_ok_and(|types| types.is_match(declaration))
    }
}

/// `ALTER COLUMN` for SQL Server. A default allows a new length or nullability, but not a new type.
fn definition(target: &str, column: &TableColumn, data_type: &str, nullable: bool) -> String {
    let null = if nullable { "NULL" } else { "NOT NULL" };
    let base = |name: &str| {
        let name = name.split('(').next().unwrap_or_default();
        name.trim().to_ascii_lowercase()
    };
    if column.default_value.is_some() && base(&column.data_type) != base(data_type) {
        return retype(target, &column.name, data_type, null);
    }
    let field = SQL.quote(&column.name);
    format!("ALTER TABLE {target} ALTER COLUMN {field} {data_type} {null};")
}

fn text(value: &str) -> String {
    SQL.string(value)
}

fn default_source(target: &str, column: &str) -> String {
    format!(
        "FROM sys.default_constraints d JOIN sys.columns c ON c.object_id = d.parent_object_id \
         AND c.column_id = d.parent_column_id WHERE d.parent_object_id = OBJECT_ID({}) AND c.name \
         = {}",
        text(target),
        text(column)
    )
}

/// Removes the default of `column`. It does nothing when there is none.
fn drop_default(target: &str, column: &str) -> String {
    let script = format!(
        "DECLARE @sql nvarchar(max); SELECT @sql = {} + QUOTENAME(d.name) {}; IF @sql IS NOT NULL \
         EXEC sys.sp_executesql @sql",
        text(&format!("ALTER TABLE {target} DROP CONSTRAINT ")),
        default_source(target, column)
    );
    format!("EXEC sys.sp_executesql {};", text(&script))
}

fn set_default(target: &str, column: &TableColumn, value: &str) -> String {
    let add = format!(
        "ALTER TABLE {target} ADD DEFAULT {} FOR {};",
        default_value(value),
        SQL.quote(&column.name)
    );
    if column.default_value.is_none() {
        return add;
    }
    format!("{}\n{add}", drop_default(target, &column.name))
}

/// Changes the type of a column that has a default. The constraint is removed and added again
/// with the same name and expression, in one transaction.
fn retype(target: &str, column: &str, data_type: &str, null: &str) -> String {
    let field = SQL.quote(column);
    let script = format!(
        "SET XACT_ABORT ON; DECLARE @drop nvarchar(max), @add nvarchar(max); SELECT @drop = {} + \
         QUOTENAME(d.name), @add = {} + CASE WHEN d.is_system_named = 1 THEN N'' ELSE \
         N'CONSTRAINT ' + QUOTENAME(d.name) + N' ' END + N'DEFAULT ' + d.definition + {} {}; \
         BEGIN TRANSACTION; IF @drop IS NOT NULL EXEC sys.sp_executesql @drop; ALTER TABLE \
         {target} ALTER COLUMN {field} {data_type} {null}; IF @add IS NOT NULL EXEC \
         sys.sp_executesql @add; COMMIT",
        text(&format!("ALTER TABLE {target} DROP CONSTRAINT ")),
        text(&format!("ALTER TABLE {target} ADD ")),
        text(&format!(" FOR {field}")),
        default_source(target, column)
    );
    format!("EXEC sys.sp_executesql {};", text(&script))
}

/// Drops a column with its default.
fn drop_column(target: &str, column: &TableColumn) -> Vec<String> {
    let drop = format!(
        "ALTER TABLE {target} DROP COLUMN {};",
        SQL.quote(&column.name)
    );
    if column.default_value.is_none() {
        return vec![drop];
    }
    vec![drop_default(target, &column.name), drop]
}

/// Sets the comment of a table, or of one of its columns. An empty text removes it.
fn comment(table: &str, column: Option<&str>, stored: Stored, value: &str) -> String {
    let (schema, name) = table.split_once('.').unwrap_or(("dbo", table));
    let place = column
        .map(|column| format!(", @level2type = N'COLUMN', @level2name = {}", text(column)))
        .unwrap_or_default();
    let call = |verb: &str, value: &str| {
        format!(
            "EXEC sys.sp_{verb}extendedproperty @name = N'MS_Description'{value}, @level0type = \
             N'SCHEMA', @level0name = {}, @level1type = N'TABLE', @level1name = {}{place};",
            text(schema),
            text(name)
        )
    };
    let set = format!(", @value = {}", text(value));
    match stored {
        Stored::Yes if value.is_empty() => call("drop", ""),
        Stored::Yes => call("update", &set),
        Stored::No => call("add", &set),
        Stored::Unknown => format!(
            "IF EXISTS (SELECT 1 FROM sys.fn_listextendedproperty(N'MS_Description', N'SCHEMA', \
             {}, N'TABLE', {}, {}, {}))\n    {}\nELSE\n    {}",
            text(schema),
            text(name),
            if column.is_some() {
                "N'COLUMN'"
            } else {
                "NULL"
            },
            column.map_or_else(|| "NULL".to_owned(), text),
            call("update", &set),
            call("add", &set)
        ),
    }
}

/// A plain quoted text is read in the code page of the database, which loses other characters.
fn default_value(value: &str) -> String {
    if value.starts_with('\'') && !value.is_ascii() {
        return format!("N{value}");
    }
    value.to_owned()
}

/// A default from the catalog without the parentheses that the server adds, in the form that the
/// designer and other engines accept.
fn plain_default(value: &str) -> String {
    let mut value = value.trim();
    while let Some(inner) = value.strip_prefix('(').and_then(|v| v.strip_suffix(')'))
        && encloses(value)
    {
        value = inner.trim();
    }
    if value.eq_ignore_ascii_case("getdate()") {
        return "CURRENT_TIMESTAMP".to_owned();
    }
    value.to_owned()
}

/// Whether the first parenthesis is closed by the last one.
fn encloses(value: &str) -> bool {
    let (mut depth, mut quoted) = (0_usize, false);
    for (index, c) in value.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            '(' if !quoted => depth = depth.saturating_add(1),
            ')' if !quoted => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return index + 1 == value.len();
                }
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_strip_only_enclosing_parentheses() {
        for (stored, plain) in [
            ("((7))", "7"),
            ("('a)b(')", "'a)b('"),
            ("(N'北京')", "N'北京'"),
            ("(getdate())", "CURRENT_TIMESTAMP"),
            ("((1)+(2))", "(1)+(2)"),
            ("(1)+(2)", "(1)+(2)"),
        ] {
            assert_eq!(plain_default(stored), plain, "{stored}");
        }
    }

    #[test]
    fn test_should_quote_names_inside_dynamic_sql() {
        let sql = drop_default("[dbo].[it's]", "a'b");
        assert!(sql.contains("OBJECT_ID(N''[dbo].[it''''s]'')"), "{sql}");
        assert!(sql.contains("c.name = N''a''''b''"), "{sql}");
    }
}

//! Schema designer. Keep identifiers separate from SQL types and literals until
//! the final render so that the preview and the executed SQL are identical.
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;

use super::{
    quote_identifier,
    schema::{TableColumn, TableSchema},
    table_identifier,
};
use crate::config::connection::DatabaseKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldAction {
    Rename,
    Type,
    AllowNull,
    RequireValue,
    SetDefault,
    DropDefault,
}

impl FieldAction {
    pub fn choices(kind: &DatabaseKind, column: &TableColumn) -> Vec<Self> {
        use DatabaseKind::*;
        let mut actions = Vec::new();
        if matches!(kind, Sqlite | Postgres | Mysql | Clickhouse) {
            actions.push(Self::Rename);
        }
        let extra = column.extra.to_ascii_lowercase();
        let generated = extra.contains("virtual")
            || extra.contains("stored")
            || extra.contains("identity")
            || extra.contains("auto_increment")
            || extra.contains("computed")
            || extra.contains("generated always");
        if generated {
            return actions;
        }
        if matches!(kind, Postgres | Mysql | SqlServer) {
            actions.push(Self::Type);
            if !column.primary_key {
                actions.push(if column.nullable {
                    Self::RequireValue
                } else {
                    Self::AllowNull
                });
            }
        }
        if matches!(kind, Postgres | Mysql) {
            actions.push(Self::SetDefault);
            if column.default_value.is_some() {
                actions.push(Self::DropDefault);
            }
        }
        actions
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColumnChange {
    Rename { old_name: String, new_name: String },
    Type { name: String, data_type: String },
    Nullable { name: String, nullable: bool },
    Default { name: String, value: Option<String> },
}

impl ColumnChange {
    pub fn original_name(&self) -> &str {
        match self {
            Self::Rename { old_name, .. } => old_name,
            Self::Type { name, .. } | Self::Nullable { name, .. } | Self::Default { name, .. } => {
                name
            }
        }
    }
}

#[derive(Default)]
pub struct TableDraft {
    pub columns: Vec<(String, String)>,
    pub changes: Vec<ColumnChange>,
    pub drop_columns: Vec<String>,
    pub indexes: Vec<(String, Vec<String>, bool)>,
    pub drop_indexes: Vec<String>,
}

fn valid_identifier(name: &str) -> bool {
    !name.trim().is_empty() && !name.chars().any(char::is_control)
}

// The designer accepts type names with sizes and common modifiers. Arbitrary
// expressions, constraints and vendor-specific type definitions belong in SQL.
pub(crate) fn valid_type(value: &str) -> bool {
    static TYPE: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"(?i-u)^[a-z_][a-z0-9_]*(?: +(?:precision|varying))?(?: *\( *(?:[0-9]+(?: *, *[0-9]+)?|max) *\))?(?: +(?:unsigned|zerofill|with(?:out)? +time +zone))*(?:\[\])*$",
        )
    });
    value.len() <= 256 && TYPE.as_ref().is_ok_and(|pattern| pattern.is_match(value))
}

pub(crate) fn valid_default(kind: &DatabaseKind, value: &str) -> bool {
    if matches!(
        value.to_ascii_uppercase().as_str(),
        "NULL" | "TRUE" | "FALSE" | "CURRENT_TIMESTAMP" | "CURRENT_DATE" | "CURRENT_TIME"
    ) || value.parse::<f64>().is_ok_and(f64::is_finite)
    {
        return true;
    }
    let Some(text) = value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) else {
        return false;
    };
    if matches!(
        kind,
        DatabaseKind::Mysql | DatabaseKind::Postgres | DatabaseKind::Clickhouse
    ) && text.contains('\\')
    {
        return false;
    }
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c.is_control() || c == '\'' && chars.next() != Some('\'') {
            return false;
        }
    }
    true
}

pub struct NewColumn<'a> {
    pub name: &'a str,
    pub data_type: &'a str,
    pub default: &'a str,
    pub not_null: bool,
    pub primary: bool,
    pub unique: bool,
}

impl TableDraft {
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
            && self.changes.is_empty()
            && self.drop_columns.is_empty()
            && self.indexes.is_empty()
            && self.drop_indexes.is_empty()
    }

    pub fn field_names(&self, schema: Option<&TableSchema>) -> Vec<String> {
        schema
            .into_iter()
            .flat_map(|s| &s.columns)
            .filter(|column| !self.drop_columns.contains(&column.name))
            .map(|c| {
                self.changes
                    .iter()
                    .find_map(|change| match change {
                        ColumnChange::Rename { old_name, new_name } if *old_name == c.name => {
                            Some(new_name.clone())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| c.name.clone())
            })
            .chain(self.columns.iter().map(|(name, _)| name.clone()))
            .collect()
    }

    fn has_name(&self, schema: Option<&TableSchema>, name: &str) -> bool {
        self.columns.iter().any(|(n,_)|n.eq_ignore_ascii_case(name))
        || self.changes.iter().any(|c|matches!(c,ColumnChange::Rename{new_name,..} if new_name.eq_ignore_ascii_case(name)))
        || schema.is_some_and(|s|s.columns.iter().any(|c|c.name.eq_ignore_ascii_case(name)))
    }

    pub fn add_column(
        &mut self,
        kind: &DatabaseKind,
        schema: Option<&TableSchema>,
        field: NewColumn<'_>,
    ) -> Result<()> {
        let NewColumn {
            name,
            data_type,
            default,
            not_null,
            primary,
            unique,
        } = field;
        ensure!(valid_identifier(name), "请输入字段名，不能包含控制字符");
        ensure!(!self.has_name(schema, name), "字段 {name} 已存在");
        ensure!(
            valid_type(data_type),
            "请检查数据类型，例如 TEXT 或 DECIMAL(10,2)"
        );
        ensure!(
            default.is_empty() || valid_default(kind, default),
            "请检查默认值，文本需使用单引号"
        );
        ensure!(
            !(primary
                && (self.columns.iter().any(
                    |(_, d)| d.ends_with(" PRIMARY KEY") || d.ends_with(" PRIMARY KEY UNIQUE")
                ) || schema.is_some_and(|s| s.columns.iter().any(|c| c.primary_key)))),
            "已指定主键，联合主键请使用 SQL 编辑器创建"
        );
        ensure!(
            kind != &DatabaseKind::Sqlite || schema.is_none() || !(unique || primary),
            "SQLite 添加主键或唯一约束需要重建表"
        );
        ensure!(
            !(not_null && default.eq_ignore_ascii_case("null")),
            "非空字段不能以 NULL 作为默认值"
        );
        let mut definition = data_type.to_string();
        if not_null {
            definition.push_str(" NOT NULL");
        }
        if !default.is_empty() {
            definition.push_str(" DEFAULT ");
            definition.push_str(default);
        }
        if primary {
            definition.push_str(" PRIMARY KEY");
        }
        if unique {
            definition.push_str(" UNIQUE");
        }
        self.columns.push((name.to_string(), definition));
        Ok(())
    }

    pub fn stage_change(
        &mut self,
        kind: &DatabaseKind,
        schema: &TableSchema,
        name: &str,
        action: FieldAction,
        value: &str,
    ) -> Result<()> {
        let col = schema
            .columns
            .iter()
            .find(|c| c.name == name)
            .context("该字段已不在表结构中，请刷新")?;
        ensure!(
            FieldAction::choices(kind, col).contains(&action),
            "该字段不支持此操作"
        );
        ensure!(
            !self.drop_columns.iter().any(|n| n == name),
            "请先撤销删除字段 {name}"
        );
        ensure!(
            !self.changes.iter().any(|c| c.original_name() == name),
            "字段 {name} 已有变更，请先移除原变更"
        );
        let value = value.trim();
        let name = name.to_owned();
        let change = match action {
            FieldAction::Rename => {
                ensure!(valid_identifier(value), "请填写新的字段名");
                ensure!(name != value, "新字段名与原名相同");
                ensure!(!self.has_name(Some(schema), value), "字段 {value} 已存在");
                ensure!(
                    !self.references_field(&name),
                    "请先移除使用该字段的索引草稿"
                );
                ColumnChange::Rename {
                    old_name: name,
                    new_name: value.to_owned(),
                }
            }
            FieldAction::Type => {
                ensure!(
                    valid_type(value),
                    "请检查数据类型，例如 VARCHAR(120) 或 DECIMAL(10,2)"
                );
                ensure!(
                    !col.data_type.eq_ignore_ascii_case(value),
                    "字段类型没有变化"
                );
                ColumnChange::Type {
                    name,
                    data_type: value.to_owned(),
                }
            }
            FieldAction::RequireValue | FieldAction::AllowNull => ColumnChange::Nullable {
                name,
                nullable: action == FieldAction::AllowNull,
            },
            FieldAction::SetDefault => {
                ensure!(
                    valid_default(kind, value),
                    "请输入数字、单引号文本或时间默认值"
                );
                ensure!(
                    col.nullable || !value.eq_ignore_ascii_case("NULL"),
                    "非空字段不能以 NULL 作为默认值"
                );
                ColumnChange::Default {
                    name,
                    value: Some(value.to_owned()),
                }
            }
            FieldAction::DropDefault => ColumnChange::Default { name, value: None },
        };
        change.sql(kind, schema, "")?;
        self.changes.push(change);
        Ok(())
    }

    pub fn references_field(&self, name: &str) -> bool {
        self.indexes
            .iter()
            .any(|(_, fields, _)| fields.iter().any(|n| n == name))
    }

    pub fn add_index(
        &mut self,
        schema: Option<&TableSchema>,
        name: &str,
        columns: &[String],
        unique: bool,
    ) -> Result<()> {
        ensure!(valid_identifier(name), "请输入索引名");
        ensure!(
            !self
                .indexes
                .iter()
                .any(|(n, _, _)| n.eq_ignore_ascii_case(name))
                && !schema
                    .is_some_and(|s| s.indexes.iter().any(|i| i.name.eq_ignore_ascii_case(name))),
            "索引 {name} 已存在"
        );
        ensure!(!columns.is_empty(), "请至少选择一个索引字段");
        let fields = self.field_names(schema);
        for (i, col) in columns.iter().enumerate() {
            ensure!(fields.contains(col), "索引字段 {col} 不在当前表中");
            ensure!(!columns[..i].contains(col), "索引字段 {col} 重复");
        }
        self.indexes
            .push((name.to_owned(), columns.to_vec(), unique));
        Ok(())
    }

    pub fn sql(
        &self,
        kind: &DatabaseKind,
        namespace: Option<&str>,
        table: &str,
        schema: Option<&TableSchema>,
    ) -> Result<String> {
        ensure!(valid_identifier(table), "请输入表名");
        ensure!(!self.is_empty(), "请先添加字段、索引或结构变更");
        let quote = |name: &str| quote_identifier(kind, name);
        let namespace = namespace.filter(|ns| !ns.is_empty() && *kind == DatabaseKind::Postgres);
        let qualify = |name: &str| {
            namespace.map_or_else(
                || quote(name),
                |ns| format!("{}.{}", quote(ns), quote(name)),
            )
        };
        let target = if *kind == DatabaseKind::Postgres {
            qualify(table)
        } else {
            table_identifier(kind, table)
        };
        let mut statements = Vec::new();
        let sqlite = *kind == DatabaseKind::Sqlite;
        let index = |name: &str| {
            if sqlite {
                format!("main.{}", quote(name))
            } else {
                quote(name)
            }
        };
        let fields = self.field_names(schema);
        ensure!(!fields.is_empty(), "表中至少需要保留一个字段");
        if *kind == DatabaseKind::Clickhouse {
            ensure!(
                self.indexes.is_empty() && self.drop_indexes.is_empty(),
                "请在 SQL 编辑器中定义 ClickHouse 数据跳数索引"
            );
        }
        if let Some(schema) = schema {
            ensure!(schema.name == table, "表结构与所选表不符，请刷新后重试");
            for name in &self.drop_indexes {
                ensure!(
                    schema.indexes.iter().any(|i| i.name == *name),
                    "索引 {name} 已不存在"
                );
                statements.push(match kind {
                    DatabaseKind::Mysql | DatabaseKind::SqlServer => {
                        format!("DROP INDEX {} ON {target};", quote(name))
                    }
                    DatabaseKind::Postgres => format!("DROP INDEX {};", qualify(name)),
                    _ => format!("DROP INDEX {};", index(name)),
                });
            }
            let add = if *kind == DatabaseKind::SqlServer {
                "ADD"
            } else {
                "ADD COLUMN"
            };
            for (name, definition) in &self.columns {
                statements.push(format!(
                    "ALTER TABLE {target} {add} {} {definition};",
                    quote(name)
                ));
            }
            for name in &self.drop_columns {
                ensure!(
                    schema.columns.iter().any(|c| c.name == *name),
                    "字段 {name} 已不存在"
                );
                ensure!(
                    !self.changes.iter().any(|c| c.original_name() == name),
                    "字段 {name} 同时被修改和删除"
                );
                statements.push(format!("ALTER TABLE {target} DROP COLUMN {};", quote(name)));
            }
            for change in &self.changes {
                statements.push(change.sql(kind, schema, &target)?);
            }
        } else {
            ensure!(
                self.changes.is_empty()
                    && self.drop_columns.is_empty()
                    && self.drop_indexes.is_empty(),
                "无法在新表中修改或删除已有字段"
            );
            let definitions = self
                .columns
                .iter()
                .map(|(name, definition)| format!("  {} {definition}", quote(name)))
                .collect::<Vec<_>>()
                .join(",\n");
            let engine = if *kind == DatabaseKind::Clickhouse {
                " ENGINE = MergeTree ORDER BY tuple()"
            } else {
                ""
            };
            statements.push(format!(
                "CREATE TABLE {target} (\n{definitions}\n){engine};"
            ));
        }
        // SQLite qualifies the index instead of the table for CREATE INDEX.
        let on = if sqlite { quote(table) } else { target };
        for (name, columns, unique) in &self.indexes {
            let prefix = if *unique { "UNIQUE " } else { "" };
            ensure!(
                columns.iter().all(|c| fields.contains(c)),
                "索引 {name} 包含无效字段"
            );
            let columns = columns
                .iter()
                .map(|n| quote(n))
                .collect::<Vec<_>>()
                .join(", ");
            statements.push(format!(
                "CREATE {prefix}INDEX {} ON {on} ({columns});",
                index(name)
            ));
        }
        Ok(statements.join("\n"))
    }
}

impl ColumnChange {
    fn sql(&self, kind: &DatabaseKind, schema: &TableSchema, target: &str) -> Result<String> {
        let name = self.original_name();
        let column = schema
            .columns
            .iter()
            .find(|c| c.name == name)
            .context("请先刷新表结构")?;
        let quote = |name: &str| quote_identifier(kind, name);
        let field = quote(name);
        let clause = match self {
            Self::Rename { new_name, .. } if *kind == DatabaseKind::Mysql => {
                let original = mysql_definition(schema, column)?;
                format!("CHANGE COLUMN {field} {} {original}", quote(new_name))
            }
            Self::Rename { new_name, .. } if *kind != DatabaseKind::SqlServer => {
                format!("RENAME COLUMN {field} TO {}", quote(new_name))
            }
            Self::Type { data_type, .. } if *kind == DatabaseKind::Postgres => {
                format!("ALTER COLUMN {field} TYPE {data_type}")
            }
            Self::Nullable { nullable, .. } if *kind == DatabaseKind::Postgres => format!(
                "ALTER COLUMN {field} {} NOT NULL",
                if *nullable { "DROP" } else { "SET" }
            ),
            Self::Type { .. } | Self::Nullable { .. } if *kind == DatabaseKind::SqlServer => {
                let data_type = if let Self::Type { data_type, .. } = self {
                    data_type
                } else {
                    &column.data_type
                };
                let nullable = if let Self::Nullable { nullable, .. } = self {
                    *nullable
                } else {
                    column.nullable
                };
                format!(
                    "ALTER COLUMN {field} {data_type} {}",
                    if nullable { "NULL" } else { "NOT NULL" }
                )
            }
            Self::Type { .. } | Self::Nullable { .. } if *kind == DatabaseKind::Mysql => {
                let original = mysql_definition(schema, column)?;
                let (data_type, suffix) = mysql_parts(original, &column.data_type)?;
                let definition = match self {
                    Self::Type { data_type, .. } => format!("{data_type}{suffix}"),
                    Self::Nullable { nullable, .. } => {
                        format!("{data_type}{}", mysql_nullability(suffix, *nullable)?)
                    }
                    _ => unreachable!(),
                };
                format!("MODIFY COLUMN {field} {definition}")
            }
            Self::Default { value, .. }
                if matches!(kind, DatabaseKind::Postgres | DatabaseKind::Mysql) =>
            {
                match value {
                    Some(value) => format!("ALTER COLUMN {field} SET DEFAULT {value}"),
                    None => format!("ALTER COLUMN {field} DROP DEFAULT"),
                }
            }
            _ => bail!("该数据库不支持此字段操作"),
        };
        Ok(format!("ALTER TABLE {target} {clause};"))
    }
}

// MODIFY and CHANGE replace the entire column definition. Reuse SHOW CREATE TABLE
// verbatim to retain collation, quoted defaults, comments and ON UPDATE clauses.
// Never try to reconstruct a string default from unquoted metadata.
fn mysql_definition<'a>(schema: &'a TableSchema, column: &TableColumn) -> Result<&'a str> {
    let prefix = quote_identifier(&DatabaseKind::Mysql, &column.name);
    schema
        .ddl
        .lines()
        .find_map(|line| {
            let rest = line.trim().strip_prefix(&prefix)?.strip_prefix(' ')?.trim();
            (!rest.is_empty()).then(|| rest.trim_end_matches(','))
        })
        .context("无法完整保留原有字段定义，请在 SQL 编辑器中修改")
}

fn mysql_parts<'a>(definition: &'a str, original_type: &str) -> Result<(&'a str, &'a str)> {
    let (data_type, suffix) = definition
        .split_at_checked(original_type.len())
        .context("无法识别原有字段类型")?;
    ensure!(
        data_type.eq_ignore_ascii_case(original_type)
            && (suffix.is_empty() || suffix.starts_with(' ')),
        "无法完整保留原有字段类型，请在 SQL 编辑器中修改"
    );
    Ok((data_type, suffix))
}

fn mysql_nullability(suffix: &str, nullable: bool) -> Result<String> {
    static PARTS: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^((?: CHARACTER SET [a-z0-9_]+)?(?: COLLATE [a-z0-9_]+)?)( NOT NULL| NULL)?( DEFAULT NULL)?(.*)$",
        )
    });
    let parts = PARTS
        .as_ref()
        .map_err(Clone::clone)?
        .captures(suffix)
        .context("无法判断原有空值约束")?;
    let tail = parts.get(4).context("缺少字段约束")?.as_str();
    ensure!(
        tail.is_empty() || tail.starts_with(' '),
        "无法判断原有空值约束"
    );
    let nullability = if nullable { " NULL" } else { " NOT NULL" };
    let default = if nullable && parts.get(3).is_some() {
        " DEFAULT NULL"
    } else {
        ""
    };
    let charset = parts.get(1).context("缺少字符集信息")?.as_str();
    Ok(format!("{charset}{nullability}{default}{tail}"))
}

/// One preview can include several dependent statements (e.g. an added field
/// and an index). Use the managed transaction connection where DDL is atomic.
pub async fn execute_design(
    driver: &dyn super::DatabaseDriver,
    kind: &DatabaseKind,
    sql: &str,
) -> Result<Vec<super::QueryResultSet>> {
    if matches!(kind, DatabaseKind::Postgres | DatabaseKind::Sqlite) {
        let statements = super::sql_splitter::split_sql_with_kind(sql, Some(kind));
        driver
            .execute_transaction(&statements)
            .await
            .map_err(|error| {
                let detail = error.to_string();
                if let Some(index) = detail
                    .strip_prefix("IMPORT_ROW_INDEX=")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    let cause = error
                        .chain()
                        .nth(1)
                        .unwrap_or(error.root_cause())
                        .to_string();
                    let message =
                        if let Some(field) = cause.strip_prefix("UNIQUE constraint failed: ") {
                            format!("{field} 存在重复值，无法创建唯一索引")
                        } else {
                            cause
                        };
                    anyhow::anyhow!("第 {} 条结构变更失败 · {message}", index + 1)
                } else {
                    error
                }
            })?;
        Ok(Vec::new())
    } else {
        driver.execute_object_sql(sql).await
    }
}

#[cfg(test)]
mod tests;

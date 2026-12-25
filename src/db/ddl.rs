//! Schema designer. Keep identifiers separate from SQL types and literals until
//! the final render so that the preview and the executed SQL are identical.
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use regex::Regex;

use super::{
    listed_name, quote_identifier,
    schema::{TableColumn, TableSchema},
    table_identifier,
};
use crate::{
    config::connection::DatabaseKind,
    engine::{
        ColumnTarget, DesignRules, DropIndex, ForeignKeyActions, Identity, SqlRules, Stored,
        TableDesign,
    },
    error_text::cause_text,
    i18n::{tf, tr},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldAction {
    Rename,
    Type,
    AllowNull,
    RequireValue,
    SetDefault,
    DropDefault,
    Comment,
}

impl FieldAction {
    pub fn choices(kind: &DatabaseKind, column: &TableColumn) -> Vec<Self> {
        let offered = kind
            .engine()
            .design()
            .map_or(&[][..], |design| design.rules().changes);
        let mut actions = Vec::new();
        if offered.contains(&Self::Rename) {
            actions.push(Self::Rename);
        }
        let extra = column.extra.to_ascii_lowercase();
        let generated = extra.contains("virtual")
            || extra.contains("stored")
            || extra.contains("identity")
            || extra.contains("auto_increment")
            || extra.contains("computed")
            || extra.contains("generated always");
        if !generated && offered.contains(&Self::Type) {
            actions.push(Self::Type);
            if !column.primary_key {
                actions.push(if column.nullable {
                    Self::RequireValue
                } else {
                    Self::AllowNull
                });
            }
        }
        if !generated && offered.contains(&Self::SetDefault) {
            actions.push(Self::SetDefault);
            if column.default_value.is_some() {
                actions.push(Self::DropDefault);
            }
        }
        // A comment does not touch the definition, so generated columns can have one as well.
        if offered.contains(&Self::Comment) {
            actions.push(Self::Comment);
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
    Comment { name: String, text: String },
}

impl ColumnChange {
    pub fn original_name(&self) -> &str {
        match self {
            Self::Rename { old_name, .. } => old_name,
            Self::Type { name, .. }
            | Self::Nullable { name, .. }
            | Self::Default { name, .. }
            | Self::Comment { name, .. } => name,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
    pub on_update: String,
    pub on_delete: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewCheck {
    pub name: String,
    pub expression: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableOptions {
    pub comment: Option<String>,
    pub engine: Option<String>,
    pub charset: Option<String>,
    pub collation: Option<String>,
}

impl TableOptions {
    pub fn is_empty(&self) -> bool {
        self.comment.as_deref().is_none_or(str::is_empty)
            && self.engine.as_deref().is_none_or(str::is_empty)
            && self.charset.as_deref().is_none_or(str::is_empty)
            && self.collation.as_deref().is_none_or(str::is_empty)
    }
}

#[derive(Default)]
pub struct TableDraft {
    pub columns: Vec<(String, String)>,
    pub primary_keys: Vec<String>,
    pub column_comments: Vec<(String, String)>,
    pub changes: Vec<ColumnChange>,
    pub drop_columns: Vec<String>,
    pub indexes: Vec<(String, Vec<String>, bool)>,
    pub drop_indexes: Vec<String>,
    pub foreign_keys: Vec<NewForeignKey>,
    pub drop_foreign_keys: Vec<String>,
    pub checks: Vec<NewCheck>,
    pub drop_checks: Vec<String>,
    pub options: TableOptions,
}

fn valid_identifier(name: &str) -> bool {
    !name.trim().is_empty() && !name.chars().any(char::is_control)
}

// The designer accepts type names with sizes and common modifiers. Arbitrary
// expressions, constraints and vendor-specific type definitions belong in SQL.
pub(crate) fn valid_type(value: &str) -> bool {
    static TYPE: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"(?i-u)^[a-z_][a-z0-9_]*(?: +(?:precision|varying))?(?: *\( *(?:(?:[0-9]+|\*)(?: *, *-?[0-9]+)?|[0-9]+ +(?:char|byte)|max) *\))?(?: +(?:unsigned|zerofill|with(?:out)? +time +zone|with +local +time +zone))*(?:\[\])*$",
        )
    });
    value.len() <= 256 && TYPE.as_ref().is_ok_and(|pattern| pattern.is_match(value))
}

pub(crate) fn valid_default(kind: &DatabaseKind, value: &str) -> bool {
    if matches!(
        value.to_ascii_uppercase().as_str(),
        "NULL" | "TRUE" | "FALSE" | "CURRENT_TIMESTAMP" | "CURRENT_DATE" | "CURRENT_TIME"
    ) || value.parse::<f64>().is_ok_and(f64::is_finite)
        || kind.engine().design().is_some_and(|design| {
            let names = design.rules().time_defaults;
            names.iter().any(|name| value.eq_ignore_ascii_case(name))
        })
    {
        return true;
    }
    let rules = kind.rules();
    let value = if rules.text.national_strings {
        value.strip_prefix('N').unwrap_or(value)
    } else {
        value
    };
    let Some(text) = value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) else {
        return false;
    };
    if (rules.lexical.backslash_strings || rules.lexical.escape_strings) && text.contains('\\') {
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
    pub auto_increment: bool,
    pub comment: &'a str,
}

impl TableDraft {
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
            && self.changes.is_empty()
            && self.drop_columns.is_empty()
            && self.indexes.is_empty()
            && self.drop_indexes.is_empty()
            && self.foreign_keys.is_empty()
            && self.drop_foreign_keys.is_empty()
            && self.checks.is_empty()
            && self.drop_checks.is_empty()
            && self.options.is_empty()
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
            auto_increment,
            comment,
        } = field;
        ensure!(valid_identifier(name), tr("请输入字段名，不能包含控制字符"));
        ensure!(
            !self.has_name(schema, name),
            tf!("字段 {name} 已存在", "Column {name} exists")
        );
        ensure!(
            valid_type(data_type),
            tr("请检查数据类型，例如 TEXT 或 DECIMAL(10,2)")
        );
        ensure!(
            default.is_empty() || valid_default(kind, default),
            tr("请检查默认值，文本需使用单引号")
        );
        ensure!(
            !(schema.is_some()
                && primary
                && (schema.is_some_and(|s| s.columns.iter().any(|c| c.primary_key))
                    || !self.primary_keys.is_empty())),
            tr("已有表已包含主键，请通过 SQL 编辑器调整联合主键")
        );
        ensure!(
            !(not_null && default.eq_ignore_ascii_case("null")),
            tr("非空字段不能以 NULL 作为默认值")
        );
        ensure!(
            comment.len() <= 1024 && !comment.contains('\0'),
            tr("字段注释不能超过 1024 字节或包含空字符")
        );
        let design = kind.design()?;
        let rules = design.rules();
        let identity = rules.identity.filter(|_| auto_increment);
        let mut definition = if not_null {
            design.required_type(data_type).to_owned()
        } else {
            data_type.to_string()
        };
        if let Some(Identity::BeforeConstraints(clause)) = identity {
            definition.push_str(&format!(" {clause}"));
        }
        if not_null && !rules.default_first {
            definition.push_str(" NOT NULL");
        }
        if let Some(Identity::AfterConstraints(clause)) = identity {
            definition.push_str(&format!(" {clause}"));
        }
        if !default.is_empty() {
            definition.push_str(" DEFAULT ");
            definition.push_str(&design.default_value(default));
        }
        if not_null && rules.default_first {
            definition.push_str(" NOT NULL");
        }
        if primary && schema.is_some() {
            definition.push_str(" PRIMARY KEY");
        } else if primary {
            self.primary_keys.push(name.to_owned());
        }
        if unique {
            definition.push_str(" UNIQUE");
        }
        if !comment.is_empty() && rules.inline_comments {
            definition.push_str(" COMMENT ");
            definition.push_str(&super::string_literal(kind, comment));
        } else if !comment.is_empty() {
            self.column_comments
                .push((name.to_owned(), comment.to_owned()));
        }
        self.columns.push((name.to_string(), definition));
        Ok(())
    }

    pub fn add_foreign_key(
        &mut self,
        schema: Option<&TableSchema>,
        fk: NewForeignKey,
    ) -> Result<()> {
        const ACTIONS: [&str; 5] = [
            "NO ACTION",
            "RESTRICT",
            "CASCADE",
            "SET NULL",
            "SET DEFAULT",
        ];
        ensure!(valid_identifier(&fk.name), tr("请输入外键名称"));
        ensure!(
            valid_identifier(&fk.referenced_table),
            tr("请输入引用的目标表名")
        );
        ensure!(
            !fk.columns.is_empty() && fk.columns.len() == fk.referenced_columns.len(),
            tr("外键字段数量须与目标表字段数量一致")
        );
        let fields = self.field_names(schema);
        for col in &fk.columns {
            ensure!(
                fields.contains(col),
                tf!(
                    "外键字段 {col} 不在当前表中",
                    "Foreign key column {col} is not in this table"
                )
            );
        }
        for rcol in &fk.referenced_columns {
            ensure!(valid_identifier(rcol), tr("引用字段名无效"));
        }
        ensure!(
            ACTIONS.contains(&fk.on_update.to_ascii_uppercase().as_str())
                && ACTIONS.contains(&fk.on_delete.to_ascii_uppercase().as_str()),
            tr("外键级联规则无效")
        );
        ensure!(
            !self
                .foreign_keys
                .iter()
                .any(|existing| existing.name.eq_ignore_ascii_case(&fk.name))
                && !schema.is_some_and(|s| {
                    s.foreign_keys
                        .iter()
                        .any(|existing| existing.name.eq_ignore_ascii_case(&fk.name))
                }),
            tf!("外键 {} 已存在", "Foreign key {} exists", fk.name)
        );
        self.foreign_keys.push(fk);
        Ok(())
    }

    pub fn add_check(&mut self, name: &str, expression: &str) -> Result<()> {
        let name = name.trim();
        let expr = expression.trim();
        ensure!(valid_identifier(name), tr("请输入检查约束名称"));
        ensure!(
            !expr.is_empty() && expr.len() <= 1024 && !expr.contains('\0'),
            tr("检查约束表达式不能为空或超过 1024 字节")
        );
        ensure!(
            !expr.contains(';') && !expr.contains("--") && !expr.contains("/*"),
            tr("检查约束表达式不能包含分号或 SQL 注释")
        );
        ensure!(
            !self
                .checks
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case(name)),
            tf!("检查约束 {name} 已存在", "Check constraint {name} exists")
        );
        self.checks.push(NewCheck {
            name: name.to_owned(),
            expression: expr.to_owned(),
        });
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
            .context(tr("该字段已不在表结构中，请刷新"))?;
        ensure!(
            FieldAction::choices(kind, col).contains(&action),
            tr("该字段不支持此操作")
        );
        ensure!(
            !self.drop_columns.iter().any(|n| n == name),
            tf!(
                "请先撤销删除字段 {name}",
                "Undo the deletion of column {name} first"
            )
        );
        ensure!(
            !self.changes.iter().any(|c| c.original_name() == name),
            tf!(
                "字段 {name} 已有变更，请先移除原变更",
                "Column {name} already has a change. Remove that change first"
            )
        );
        let value = value.trim();
        let name = name.to_owned();
        let change = match action {
            FieldAction::Rename => {
                ensure!(valid_identifier(value), tr("请填写新的字段名"));
                ensure!(name != value, tr("新字段名与原名相同"));
                ensure!(
                    !self.has_name(Some(schema), value),
                    tf!("字段 {value} 已存在", "Column {value} exists")
                );
                ensure!(
                    !self.references_field(&name),
                    tr("请先移除使用该字段的索引草稿")
                );
                ColumnChange::Rename {
                    old_name: name,
                    new_name: value.to_owned(),
                }
            }
            FieldAction::Type => {
                ensure!(
                    valid_type(value),
                    tr("请检查数据类型，例如 VARCHAR(120) 或 DECIMAL(10,2)")
                );
                ensure!(
                    !col.data_type.eq_ignore_ascii_case(value),
                    tr("字段类型没有变化")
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
                    tr("请输入数字、单引号文本或时间默认值")
                );
                ensure!(
                    col.nullable || !value.eq_ignore_ascii_case("NULL"),
                    tr("非空字段不能以 NULL 作为默认值")
                );
                ColumnChange::Default {
                    name,
                    value: Some(value.to_owned()),
                }
            }
            FieldAction::DropDefault => ColumnChange::Default { name, value: None },
            FieldAction::Comment => {
                ensure!(
                    value.len() <= 1024 && !value.contains('\0'),
                    tr("注释过长或含有无效字符")
                );
                ensure!(
                    col.comment.as_deref().unwrap_or_default() != value,
                    tr("字段注释没有变化")
                );
                ColumnChange::Comment {
                    name,
                    text: value.to_owned(),
                }
            }
        };
        change.sql(kind.design()?, schema, "")?;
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
        ensure!(valid_identifier(name), tr("请输入索引名"));
        ensure!(
            !self
                .indexes
                .iter()
                .any(|(n, _, _)| n.eq_ignore_ascii_case(name))
                && !schema
                    .is_some_and(|s| s.indexes.iter().any(|i| i.name.eq_ignore_ascii_case(name))),
            tf!("索引 {name} 已存在", "Index {name} exists")
        );
        ensure!(!columns.is_empty(), tr("请至少选择一个索引字段"));
        let fields = self.field_names(schema);
        for (i, col) in columns.iter().enumerate() {
            ensure!(
                fields.contains(col),
                tf!(
                    "索引字段 {col} 不在当前表中",
                    "Index column {col} is not in this table"
                )
            );
            ensure!(
                !columns[..i].contains(col),
                tf!("索引字段 {col} 重复", "Duplicate index column {col}")
            );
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
        ensure!(valid_identifier(table), tr("请输入表名"));
        ensure!(!self.is_empty(), tr("请先添加字段、索引或结构变更"));
        let design = kind.design()?;
        let rules = design.rules();
        let quote = |name: &str| quote_identifier(kind, name);
        let table = listed_name(kind, table);
        let table = table.as_str();
        let namespace = namespace.filter(|name| !name.is_empty() && kind.spans_schemas());
        let qualify = |name: &str| {
            namespace.map_or_else(
                || quote(name),
                |ns| format!("{}.{}", quote(ns), quote(name)),
            )
        };
        let target = if namespace.is_some() {
            qualify(table)
        } else {
            table_identifier(kind, table)
        };
        let mut statements = Vec::new();
        let index = |name: &str| {
            rules
                .index_schema
                .map_or_else(|| quote(name), |schema| format!("{schema}.{}", quote(name)))
        };
        let fields = self.field_names(schema);
        ensure!(!fields.is_empty(), tr("表中至少需要保留一个字段"));
        if !rules.has_keys {
            ensure!(
                self.indexes.is_empty() && self.drop_indexes.is_empty(),
                tr("请在 SQL 编辑器中定义 ClickHouse 数据跳数索引")
            );
            ensure!(self.foreign_keys.is_empty(), tr("该数据库不支持外键"));
        }
        if let Some(schema) = schema
            && let Some(script) = design.rebuild(self, table, schema)
        {
            return script;
        }
        if let Some(schema) = schema {
            ensure!(
                listed_name(kind, &schema.name) == table,
                tr("表结构与所选表不符，请刷新后重试")
            );
            for fk_name in &self.drop_foreign_keys {
                statements.push(format!(
                    "ALTER TABLE {target} {} {};",
                    rules.drop_foreign_key,
                    quote(fk_name)
                ));
            }
            for check_name in &self.drop_checks {
                statements.push(format!(
                    "ALTER TABLE {target} {} {};",
                    rules.drop_check,
                    quote(check_name)
                ));
            }
            for name in &self.drop_indexes {
                ensure!(
                    schema.indexes.iter().any(|i| i.name == *name),
                    tf!("索引 {name} 已不存在", "Index {name} no longer exists")
                );
                statements.push(match rules.drop_index {
                    DropIndex::OnTable => format!("DROP INDEX {} ON {target};", quote(name)),
                    DropIndex::ByName if namespace.is_some() => {
                        format!("DROP INDEX {};", qualify(name))
                    }
                    DropIndex::ByName => format!("DROP INDEX {};", index(name)),
                });
            }
            for (name, definition) in &self.columns {
                statements.push(format!(
                    "ALTER TABLE {target} {} {} {definition};",
                    rules.add_column,
                    quote(name)
                ));
            }
            for name in &self.drop_columns {
                let column = schema.columns.iter().find(|c| c.name == *name);
                let column = column.with_context(|| {
                    tf!("字段 {name} 已不存在", "Column {name} no longer exists")
                })?;
                ensure!(
                    !self.changes.iter().any(|c| c.original_name() == name),
                    tf!(
                        "字段 {name} 同时被修改和删除",
                        "Column {name} is both modified and dropped"
                    )
                );
                statements.extend(design.drop_column(&ColumnTarget {
                    table: &target,
                    schema,
                    column,
                }));
            }
            for change in &self.changes {
                statements.push(change.sql(design, schema, &target)?);
            }
            for fk in &self.foreign_keys {
                statements.push(format!(
                    "ALTER TABLE {target} ADD {};",
                    foreign_key_sql(kind.rules(), rules, fk)
                ));
            }
            for check in &self.checks {
                statements.push(format!(
                    "ALTER TABLE {target} ADD CONSTRAINT {} CHECK ({});",
                    quote(&check.name),
                    check.expression
                ));
            }
            statements.extend(design.change_options(&target, &self.options));
        } else {
            ensure!(
                self.changes.is_empty()
                    && self.drop_columns.is_empty()
                    && self.drop_indexes.is_empty(),
                tr("无法在新表中修改或删除已有字段")
            );
            let mut lines: Vec<String> = self
                .columns
                .iter()
                .map(|(name, definition)| {
                    let is_single_pk =
                        self.primary_keys.len() == 1 && self.primary_keys.first() == Some(name);
                    if is_single_pk {
                        format!("  {} {definition} PRIMARY KEY", quote(name))
                    } else {
                        format!("  {} {definition}", quote(name))
                    }
                })
                .collect();
            if self.primary_keys.len() > 1 {
                let pk_cols = self
                    .primary_keys
                    .iter()
                    .map(|c| quote(c))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!("  PRIMARY KEY ({pk_cols})"));
            }
            for fk in &self.foreign_keys {
                lines.push(format!("  {}", foreign_key_sql(kind.rules(), rules, fk)));
            }
            for check in &self.checks {
                lines.push(format!(
                    "  CONSTRAINT {} CHECK ({})",
                    quote(&check.name),
                    check.expression
                ));
            }
            let engine = design.table_clause(&self.options);
            statements.push(format!(
                "CREATE TABLE {target} (\n{}\n){engine};",
                lines.join(",\n")
            ));
        }
        if let Some(comment) = self.options.comment.as_deref().filter(|s| !s.is_empty()) {
            let stored = if schema.is_some() {
                Stored::Unknown
            } else {
                Stored::No
            };
            statements.extend(design.comment(&target, table, None, stored, comment));
        }
        for (column, comment) in &self.column_comments {
            let column = Some(column.as_str());
            statements.extend(design.comment(&target, table, column, Stored::No, comment));
        }
        // SQLite qualifies the index instead of the table for CREATE INDEX.
        let on = if rules.index_schema.is_some() {
            quote(table)
        } else {
            target
        };
        for (name, columns, unique) in &self.indexes {
            let prefix = if *unique { "UNIQUE " } else { "" };
            ensure!(
                columns.iter().all(|c| fields.contains(c)),
                tf!(
                    "索引 {name} 包含无效字段",
                    "Index {name} has an invalid column"
                )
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

pub(crate) fn foreign_key_sql(sql: &SqlRules, design: &DesignRules, fk: &NewForeignKey) -> String {
    let list = |names: &[String]| {
        names
            .iter()
            .map(|name| sql.quote(name))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = format!(
        "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})",
        sql.quote(&fk.name),
        list(&fk.columns),
        sql.quote(&fk.referenced_table),
        list(&fk.referenced_columns)
    );
    let on_delete = fk.on_delete.to_ascii_uppercase();
    match design.foreign_key_actions {
        ForeignKeyActions::All => out.push_str(&format!(
            " ON UPDATE {} ON DELETE {on_delete}",
            fk.on_update.to_ascii_uppercase()
        )),
        ForeignKeyActions::DeleteUnlessDefault if on_delete != "NO ACTION" => {
            out.push_str(&format!(" ON DELETE {on_delete}"));
        }
        ForeignKeyActions::DeleteUnlessDefault | ForeignKeyActions::None => {}
    }
    out
}

pub(crate) fn drop_column_sql(sql: &SqlRules, target: &ColumnTarget<'_>) -> String {
    format!(
        "ALTER TABLE {} DROP COLUMN {};",
        target.table,
        sql.quote(&target.column.name)
    )
}

impl ColumnChange {
    fn sql(&self, design: &dyn TableDesign, schema: &TableSchema, table: &str) -> Result<String> {
        let column = schema
            .columns
            .iter()
            .find(|c| c.name == self.original_name())
            .context(tr("请先刷新表结构"))?;
        design.change(
            &ColumnTarget {
                table,
                schema,
                column,
            },
            self,
        )
    }
}

/// Change the type and nullability of one column without losing its default, comment or charset.
///
/// Each returned statement can run on its own.
///
/// # Errors
///
/// Returns an error when the engine has no such statement, or when the original definition cannot
/// be kept in full.
pub(crate) fn alter_column(
    kind: &DatabaseKind,
    schema: &TableSchema,
    target: &str,
    column: &TableColumn,
    data_type: Option<&str>,
    nullable: Option<bool>,
) -> Result<Vec<String>> {
    let design = kind.design()?;
    let name = column.name.clone();
    if let (Some(data_type), Some(nullable)) = (data_type, nullable) {
        let place = ColumnTarget {
            table: target,
            schema,
            column,
        };
        if let Some(sql) = design.redefine(&place, data_type, nullable)? {
            return Ok(vec![sql.trim_end_matches(';').to_owned()]);
        }
    }
    let changes = [
        data_type.map(|data_type| ColumnChange::Type {
            name: name.clone(),
            data_type: data_type.to_owned(),
        }),
        nullable.map(|nullable| ColumnChange::Nullable { name, nullable }),
    ];
    changes
        .iter()
        .flatten()
        .map(|change| {
            Ok(change
                .sql(design, schema, target)?
                .trim_end_matches(';')
                .to_owned())
        })
        .collect()
}

/// One preview can include several dependent statements (e.g. an added field
/// and an index). Use the managed transaction connection where DDL is atomic.
pub async fn execute_design(
    driver: &dyn super::DatabaseDriver,
    kind: &DatabaseKind,
    sql: &str,
) -> Result<Vec<super::QueryResultSet>> {
    if kind.info().transactional_ddl {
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
                    let cause = cause_text(error.chain().nth(1).unwrap_or(error.root_cause()));
                    let message =
                        if let Some(field) = cause.strip_prefix("UNIQUE constraint failed: ") {
                            tf!(
                                "{field} 存在重复值，无法创建唯一索引",
                                "{field} has duplicate values, so a unique index cannot be created"
                            )
                        } else {
                            cause
                        };
                    // The number only helps when there is more than one.
                    if statements.len() == 1 {
                        anyhow::anyhow!(message)
                    } else {
                        anyhow::anyhow!(tf!(
                            "第 {} 条结构变更失败 · {message}",
                            "Structure change {} failed · {message}",
                            index + 1
                        ))
                    }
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

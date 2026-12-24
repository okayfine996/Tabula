//! Compute a model migration only from validated metadata, always previewed in
//! the SQL editor.
//!
//! Statement order matters: outdated keys and indexes go first, then new
//! tables and columns, then indexes, and foreign keys last so that every
//! referenced table and unique index already exists.
use super::*;
use crate::{
    engine::{ColumnTarget, DesignRules, DropIndex, ForeignKeyActions, ForeignKeyRules, Wanted},
    i18n::tf,
};

/// Statements grouped by the order in which they must run.
struct Migration<'a> {
    kind: &'a Db,
    rules: &'static DesignRules,
    namespace: &'a str,
    allow_drop: bool,
    drop_keys: String,
    drop_indexes: String,
    columns: String,
    indexes: String,
    keys: String,
    drop_tables: String,
    warnings: Vec<String>,
}

/// What a foreign key enforces, independent of its name.
#[derive(PartialEq, Eq)]
struct KeyRule {
    parent: String,
    pairs: Vec<(String, String)>,
    on_update: String,
    on_delete: String,
}

fn rule_name(rules: ForeignKeyRules, rule: &str) -> String {
    let rule = rule.trim().replace('_', " ").to_uppercase();
    match rule.as_str() {
        "" => "NO ACTION".into(),
        "RESTRICT" if !rules.restrict_differs => "NO ACTION".into(),
        _ => rule,
    }
}

fn key_rule(kind: &Db, parts: &[&ForeignKeySchema]) -> Option<KeyRule> {
    let first = parts.first()?;
    let design = kind.engine().design()?.rules();
    let rules = design.foreign_key_rules;
    Some(KeyRule {
        parent: first.referenced_table.clone(),
        pairs: parts
            .iter()
            .map(|p| (p.column.clone(), p.referenced_column.clone()))
            .collect(),
        // An engine without update rules does not report any.
        on_update: if design.foreign_key_actions == ForeignKeyActions::DeleteUnlessDefault {
            String::new()
        } else {
            rule_name(rules, &first.on_update)
        },
        on_delete: rule_name(rules, &first.on_delete),
    })
}

/// Compare type names after resolving the aliases a catalog never reports back.
pub(crate) fn same_type(kind: &Db, left: &str, right: &str) -> bool {
    canonical_type(kind, left) == canonical_type(kind, right)
}

fn canonical_type(kind: &Db, name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    let (base, rest) = lower
        .split_once('(')
        .map_or((lower.as_str(), ""), |(base, rest)| (base.trim_end(), rest));
    let (size, suffix) = rest.split_once(')').unwrap_or((rest, ""));
    let mut size = size.split_whitespace().collect::<String>();
    let mut base = base.to_owned();
    if let Some(design) = kind.engine().design() {
        design.canonical_type(&mut base, &mut size, suffix);
    }
    if !size.is_empty() && base == "numeric" && !size.contains(',') {
        size.push_str(",0");
    }
    let mut out = base.split_whitespace().collect::<Vec<_>>().join(" ");
    if !size.is_empty() {
        out.push_str(&format!("({size})"));
    }
    for word in suffix.split_whitespace() {
        out.push(' ');
        out.push_str(word);
    }
    out
}

fn primary_key(table: &TableSchema) -> Vec<&str> {
    table
        .columns
        .iter()
        .filter(|c| c.primary_key)
        .map(|c| c.name.as_str())
        .collect()
}

/// Indexes that exist only to enforce the primary key are not listed.
fn secondary_indexes(table: &TableSchema) -> impl Iterator<Item = &IndexSchema> {
    let key = primary_key(table);
    table
        .indexes
        .iter()
        .filter(move |ix| !(ix.unique && ix.columns == key))
}

fn same_index(left: &IndexSchema, right: &IndexSchema) -> bool {
    left.unique == right.unique && left.columns == right.columns
}

impl Migration<'_> {
    fn table(&self, name: &str) -> String {
        object_name(self.kind, self.namespace, name)
    }

    fn drop_key(&mut self, table: &str, name: &str) {
        let clause = self.rules.drop_foreign_key;
        self.drop_keys.push_str(&format!(
            "ALTER TABLE {} {clause} {};\n",
            self.table(table),
            quote(self.kind, name)
        ));
    }

    fn drop_index(&mut self, table: &str, name: &str) {
        let (name, on) = match self.rules.drop_index {
            DropIndex::OnTable => (quote(self.kind, name), format!(" ON {}", self.table(table))),
            DropIndex::ByName if self.kind.rules().text.qualified => {
                (self.table(name), String::new())
            }
            DropIndex::ByName => (quote(self.kind, name), String::new()),
        };
        self.drop_indexes
            .push_str(&format!("DROP INDEX {name}{on};\n"));
    }

    fn finish(self, create: Script) -> Script {
        let mut warnings = create.warnings;
        for warning in self.warnings {
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
        Script {
            sql: [
                self.drop_keys,
                self.drop_indexes,
                create.sql,
                self.columns,
                self.indexes,
                self.keys,
                self.drop_tables,
            ]
            .concat(),
            warnings,
        }
    }
}

impl Document {
    /// Build the statements that make `live` match this model.
    ///
    /// Objects missing from the model are reported, and dropped only when
    /// `allow_drop` is set. A key or index whose definition changed is replaced
    /// either way, because no rows are lost.
    ///
    /// # Errors
    ///
    /// Returns an error when the model is invalid or a relation cannot be
    /// expressed in the target engine.
    pub fn sync_plan(
        &self,
        live: &[TableSchema],
        kind: &Db,
        namespace: &str,
        allow_drop: bool,
    ) -> Result<Script> {
        self.validate()?;
        let existing = live
            .iter()
            .map(|t| (t.name.as_str(), t))
            .collect::<BTreeMap<_, _>>();
        let mut plan = Migration {
            kind,
            rules: kind.design()?.rules(),
            namespace,
            allow_drop,
            drop_keys: String::new(),
            drop_indexes: String::new(),
            columns: String::new(),
            indexes: String::new(),
            keys: String::new(),
            drop_tables: String::new(),
            warnings: Vec::new(),
        };
        let missing = self
            .entities
            .iter()
            .map(|e| e.table.name.clone())
            .filter(|name| !existing.contains_key(name.as_str()))
            .collect::<BTreeSet<_>>();
        let create = if missing.is_empty() {
            Script {
                sql: String::new(),
                warnings: self.warnings.clone(),
            }
        } else {
            self.create_script(kind, Some(&missing), Some(namespace), &mut plan.keys)?
        };
        for entity in &self.entities {
            if let Some(table) = existing.get(entity.table.name.as_str()) {
                self.compare_columns(&entity.table, table, &mut plan)?;
                self.compare_indexes(&entity.table, table, &mut plan)?;
                self.compare_keys(&entity.table, table, &mut plan)?;
            }
        }
        self.drop_extra_tables(live, &mut plan);
        Ok(plan.finish(create))
    }

    fn drop_extra_tables(&self, live: &[TableSchema], plan: &mut Migration<'_>) {
        let extra = live
            .iter()
            .filter(|t| !self.entities.iter().any(|e| e.table.name == t.name))
            .collect::<Vec<_>>();
        for table in extra {
            if !plan.allow_drop {
                plan.warnings.push(tf!(
                    "跳过多余表 {}（开启“允许删除”后将生成 DROP TABLE）",
                    "Extra table {} is skipped (turn on Allow dropping to generate DROP TABLE)",
                    table.name
                ));
                continue;
            }
            // Dropping the keys first makes the table order irrelevant.
            if plan.rules.alters_columns {
                for name in foreign_groups(table).keys() {
                    plan.drop_key(&table.name, name);
                }
            }
            let sql = format!("DROP TABLE {};\n", plan.table(&table.name));
            plan.drop_tables.push_str(&sql);
        }
    }

    fn compare_columns(
        &self,
        model: &TableSchema,
        live: &TableSchema,
        plan: &mut Migration<'_>,
    ) -> Result<()> {
        let kind = plan.kind;
        let design = kind.design()?;
        let table = plan.table(&model.name);
        if primary_key(model) != primary_key(live) {
            plan.warnings.push(tf!(
                "{} 的主键不同，请在表设计器中重建主键",
                "The primary key of {} differs. Rebuild it in the table designer",
                model.name
            ));
        }
        for column in &model.columns {
            let Some(existing) = live.columns.iter().find(|c| c.name == column.name) else {
                let definition = column_def(column, model, &self.engine, kind, &mut plan.warnings)?;
                let add = plan.rules.add_column;
                if !column.nullable && column.default_value.is_none() {
                    plan.warnings.push(tf!(
                        "{}.{} 不允许为空且没有默认值，表中已有数据时会执行失败",
                        "{}.{} is not null and has no default. This fails if the table has data",
                        model.name,
                        column.name
                    ));
                }
                plan.columns
                    .push_str(&format!("ALTER TABLE {table} {add} {definition};\n"));
                continue;
            };
            let wanted = kind_of(column, &self.engine, kind);
            let retype = !same_type(kind, &existing.data_type, &wanted);
            // Every engine enforces NOT NULL on key columns, whatever it reports.
            let renull = !column.primary_key
                && !existing.primary_key
                && existing.nullable != column.nullable;
            if !retype && !renull {
                continue;
            }
            let place = ColumnTarget {
                table: &table,
                schema: live,
                column: existing,
            };
            let mut failure = None;
            let warnings = &mut plan.warnings;
            let mut definition = || {
                column_def(column, model, &self.engine, kind, warnings).unwrap_or_else(|error| {
                    failure = Some(error);
                    String::new()
                })
            };
            let change = design.conform(
                &place,
                &mut Wanted {
                    data_type: &wanted,
                    nullable: column.nullable && !column.primary_key,
                    retype,
                    renull,
                    definition: &mut definition,
                },
            )?;
            if let Some(error) = failure {
                return Err(error);
            }
            match change {
                Some(sql) => plan.columns.push_str(&sql),
                None => plan.warnings.push(tf!(
                    "{}.{} 类型或可空性有变化，{} 请在表设计器中使用事务重建",
                    "The type or nullability of {}.{} changed. For {}, rebuild it in a \
                     transaction in the table designer",
                    model.name,
                    column.name,
                    kind.info().name
                )),
            }
        }
        for extra in &live.columns {
            if model.columns.iter().any(|c| c.name == extra.name) {
                continue;
            }
            if plan.allow_drop {
                for sql in design.drop_column(&ColumnTarget {
                    table: &table,
                    schema: live,
                    column: extra,
                }) {
                    plan.columns.push_str(&sql);
                    plan.columns.push('\n');
                }
            } else {
                plan.warnings.push(tf!(
                    "跳过多余列 {}.{}（开启“允许删除”后将生成 DROP COLUMN）",
                    "Extra column {}.{} is skipped (turn on Allow dropping to generate DROP \
                     COLUMN)",
                    model.name,
                    extra.name
                ));
            }
        }
        Ok(())
    }

    fn compare_indexes(
        &self,
        model: &TableSchema,
        live: &TableSchema,
        plan: &mut Migration<'_>,
    ) -> Result<()> {
        let kind = plan.kind;
        let mut replaced = BTreeSet::new();
        for index in secondary_indexes(model) {
            if secondary_indexes(live).any(|ix| same_index(ix, index)) {
                continue;
            }
            if index.columns.is_empty()
                || !index
                    .columns
                    .iter()
                    .all(|n| model.columns.iter().any(|c| &c.name == n))
            {
                plan.warnings.push(tf!(
                    "{} 的表达式索引 {} 需要手动创建",
                    "Expression index {} {} must be created manually",
                    model.name,
                    index.name
                ));
                continue;
            }
            identifier(&index.name)?;
            if live.indexes.iter().any(|ix| ix.name == index.name) {
                replaced.insert(index.name.as_str());
                plan.drop_index(&model.name, &index.name);
            }
            plan.indexes.push_str(&format!(
                "CREATE {}INDEX {} ON {} ({});\n",
                if index.unique { "UNIQUE " } else { "" },
                quote(kind, &index.name),
                plan.table(&model.name),
                list(kind, &index.columns)
            ));
        }
        let groups = foreign_groups(model);
        for extra in secondary_indexes(live) {
            if replaced.contains(extra.name.as_str())
                || secondary_indexes(model).any(|ix| same_index(ix, extra))
            {
                continue;
            }
            let supports_key = kind.design()?.rules().indexes_foreign_keys
                && groups.values().any(|parts| {
                    extra.columns.len() >= parts.len()
                        && parts
                            .iter()
                            .zip(&extra.columns)
                            .all(|(p, c)| &p.column == c)
                });
            if supports_key {
                continue;
            }
            if plan.allow_drop && !extra.name.starts_with("sqlite_autoindex_") {
                plan.drop_index(&model.name, &extra.name);
            } else {
                plan.warnings.push(tf!(
                    "跳过多余索引 {}.{}",
                    "Extra index {}.{} is skipped",
                    model.name,
                    extra.name
                ));
            }
        }
        Ok(())
    }

    fn compare_keys(
        &self,
        model: &TableSchema,
        live: &TableSchema,
        plan: &mut Migration<'_>,
    ) -> Result<()> {
        let kind = plan.kind;
        let wanted = foreign_groups(model);
        let current = foreign_groups(live);
        let rules = |groups: &BTreeMap<String, Vec<&ForeignKeySchema>>| {
            groups
                .values()
                .filter_map(|parts| key_rule(kind, parts))
                .collect::<Vec<_>>()
        };
        let (wanted_rules, current_rules) = (rules(&wanted), rules(&current));
        for (name, parts) in &wanted {
            if key_rule(kind, parts).is_some_and(|rule| current_rules.contains(&rule)) {
                continue;
            }
            if !plan.rules.alters_columns {
                plan.warnings.push(tf!(
                    "{} 的外键 {name} 有变化，{} 请在表设计器中使用事务重建",
                    "A foreign key changed · {} {name}. For {}, rebuild it in a transaction in \
                     the table designer",
                    model.name,
                    kind.info().name
                ));
                continue;
            }
            let namespace = plan.namespace;
            let object = |table: &str| object_name(kind, namespace, table);
            let Some(definition) =
                self.foreign_definition(name, parts, kind, &object, &mut plan.warnings)?
            else {
                continue;
            };
            if current.contains_key(name) {
                plan.drop_key(&model.name, name);
            }
            plan.keys.push_str(&format!(
                "ALTER TABLE {} ADD {definition};\n",
                object(&model.name)
            ));
        }
        for (name, parts) in &current {
            if wanted.contains_key(name)
                || key_rule(kind, parts).is_some_and(|rule| wanted_rules.contains(&rule))
            {
                continue;
            }
            if plan.allow_drop && plan.rules.alters_columns {
                plan.drop_key(&model.name, name);
            } else {
                plan.warnings.push(tf!(
                    "跳过多余外键 {}.{name}",
                    "Extra foreign key {}.{name} is skipped",
                    model.name
                ));
            }
        }
        Ok(())
    }
}

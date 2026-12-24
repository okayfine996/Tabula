//! Forward engineering deliberately emits DDL from validated metadata.
//! File-provided DDL, expressions and comments are never concatenated.
use super::*;
use crate::{
    db::table_identifier,
    engine::{DropIndex, ForeignKeyActions, Stored, TableName},
    i18n::{tf, tr},
    studio::{carried_name, listed_name, object_name},
};

mod sync;
pub(crate) use sync::same_type;

#[derive(Clone, Default)]
pub struct Script {
    pub sql: String,
    pub warnings: Vec<String>,
}
fn list(kind: &Db, values: &[String]) -> String {
    values
        .iter()
        .map(|s| quote(kind, s))
        .collect::<Vec<_>>()
        .join(", ")
}
fn action(kind: &Db, rule: &str) -> Result<&'static str> {
    let rules = kind.design()?.rules().foreign_key_rules;
    Ok(match rule.trim().to_uppercase().as_str() {
        "" | "NO ACTION" | "NO_ACTION" => "NO ACTION",
        "RESTRICT" if !rules.writes_restrict => "NO ACTION",
        "RESTRICT" => "RESTRICT",
        "CASCADE" => "CASCADE",
        "SET NULL" | "SET_NULL" => "SET NULL",
        "SET DEFAULT" | "SET_DEFAULT" if rules.sets_default => "SET DEFAULT",
        _ => bail!(tf!(
            "请调整不支持的级联规则 {rule}",
            "Change unsupported cascade rule {rule}"
        )),
    })
}

fn kind_of(c: &TableColumn, from: &Db, to: &Db) -> String {
    if from == to && ddl::valid_type(c.data_type.trim()) {
        c.data_type.trim().to_owned()
    } else {
        transfer::type_name(c, to)
    }
}

fn column_def(
    c: &TableColumn,
    table: &TableSchema,
    from: &Db,
    kind: &Db,
    warnings: &mut Vec<String>,
) -> Result<String> {
    let design = kind.design()?;
    let rules = design.rules();
    let id = quote(kind, &c.name);
    let ty = kind_of(c, from, kind);
    if from == kind && ty != c.data_type.trim() {
        warnings.push(tf!(
            "{}.{} 的类型已转为 {ty}",
            "The type of {}.{} was converted to {ty}",
            table.name,
            c.name
        ))
    }
    let required = c.primary_key || !c.nullable;
    let mut def = if required {
        format!("{id} {}", design.required_type(&ty))
    } else {
        format!("{id} {ty}")
    };
    let extra = c.extra.to_uppercase();
    let identity = extra.contains("AUTO_INCREMENT")
        || extra.contains("IDENTITY")
        || c.default_value
            .as_deref()
            .is_some_and(|s| s.starts_with("nextval("));
    let integral = matches!(
        ty.to_ascii_lowercase().as_str(),
        "bigint" | "int" | "integer" | "int4" | "int8" | "smallint"
    ) || ty.starts_with("NUMBER") && !ty.contains(',');
    if identity && integral {
        match design.model_identity(&ty, c.primary_key) {
            Some(clause) if !clause.is_empty() => def.push_str(&format!(" {clause}")),
            Some(_) => {}
            None => warnings.push(tf!(
                "{}.{} 未保留自增属性",
                "The auto-increment of {}.{} was not kept",
                table.name,
                c.name
            )),
        }
    } else if !extra.is_empty() && extra != "DEFAULT_GENERATED" {
        warnings.push(tf!(
            "{}.{} 的扩展属性需要手动核对",
            "Check the extended attributes of {}.{} manually",
            table.name,
            c.name
        ));
    }
    if required && !rules.default_first {
        def.push_str(" NOT NULL")
    }
    let national = |kind: &Db| kind.rules().text.national_strings;
    let default = c.default_value.as_deref().map(|value| {
        let plain = from
            .design()
            .map_or_else(|_| value.to_owned(), |design| design.plain_default(value));
        match plain.strip_prefix("N'") {
            Some(rest) if national(from) && !national(kind) => format!("'{rest}"),
            _ => plain,
        }
    });
    if !identity && let Some(default) = &default {
        if ddl::valid_default(kind, default)
            && !rules
                .missing_defaults
                .iter()
                .any(|name| default.eq_ignore_ascii_case(name))
        {
            def.push_str(" DEFAULT ");
            def.push_str(default);
        } else {
            warnings.push(tf!(
                "{}.{} 未移植默认表达式",
                "The default expression of {}.{} was not ported",
                table.name,
                c.name
            ));
        }
    }
    if required && rules.default_first {
        def.push_str(" NOT NULL")
    }
    if rules.inline_comments
        && let Some(comment) = c
            .comment
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let comment = comment
            .chars()
            .filter(|ch| !ch.is_control())
            .collect::<String>();
        def.push_str(" COMMENT ");
        def.push_str(&kind.rules().string(&comment));
    }
    Ok(def)
}
impl Document {
    fn catalog(&self) -> Dictionary {
        Dictionary {
            label: self.name.clone(),
            namespace: self.namespace.clone(),
            captured: String::new(),
            engine: Some(self.engine.clone()),
            objects: self.entities.iter().map(|e| e.table.clone()).collect(),
            views: BTreeSet::new(),
            missing: vec![],
            failures: vec![],
            extra_objects: vec![],
        }
    }
    /// Gives every table the name that the catalog of `kind` would list, so that a model of
    /// one engine can be compared with, or created in, another.
    fn carry_names(&mut self, kind: &Db) -> Result<()> {
        let engine = self.engine.clone();
        let carried = |name: &str| carried_name(&engine, kind, name);
        for index in 0..self.entities.len() {
            let Some(old) = self.entities.get(index).map(|e| e.table.name.clone()) else {
                break;
            };
            let new = carried(&old);
            if new == old {
                continue;
            }
            self.rename(index, new.clone())?;
            if let Some(label) = self.glossary.remove(&old) {
                self.glossary.insert(new, label);
            }
        }
        for table in self.entities.iter_mut().map(|e| &mut e.table) {
            for key in &mut table.foreign_keys {
                // References to tables outside the model keep their target too.
                if engine != *kind && key.referenced_table.contains('.') {
                    continue;
                }
                key.referenced_table = listed_name(kind, &key.referenced_table);
            }
        }
        self.missing = self.missing.iter().map(|name| carried(name)).collect();
        Ok(())
    }

    /// # Errors
    /// Returns an error when two tables would get the same name in `kind`.
    pub fn convert(&mut self, kind: Db) -> Result<()> {
        self.carry_names(&kind)?;
        if self.engine == kind {
            return Ok(());
        }
        for e in &mut self.entities {
            for c in &mut e.table.columns {
                c.data_type = kind_of(c, &self.engine, &kind);
            }
            for fk in &mut e.table.foreign_keys {
                if fk.referenced_schema.as_ref() == Some(&self.namespace) {
                    fk.referenced_schema = None
                }
            }
        }
        self.engine = kind;
        self.namespace.clear();
        self.warnings
            .push(tr("已转换为通用字段类型，请确认自增、默认值和索引长度。").into());
        Ok(())
    }
    pub fn script(&self, kind: &Db) -> Result<Script> {
        let mut links = String::new();
        let mut model = self.clone();
        model.carry_names(kind)?;
        let mut initial = model.create_script(kind, None, None, &mut links)?;
        initial.sql.push_str(&links);
        Ok(initial)
    }
    fn create_script(
        &self,
        kind: &Db,
        include: Option<&BTreeSet<String>>,
        namespace: Option<&str>,
        links: &mut String,
    ) -> Result<Script> {
        self.validate()?;
        ensure!(!self.entities.is_empty(), tr("请先添加实体或反向生成模型"));
        let mut warnings = self.warnings.clone();
        let design = kind.design()?;
        let rules = design.rules();
        let qualified = kind.rules().text.qualified;
        let with_schema = matches!(kind.rules().text.table_name, TableName::WithSchema(_));
        let object = |name: &str| match namespace {
            Some(ns) if qualified => object_name(kind, ns, name),
            _ if with_schema => table_identifier(kind, name),
            _ => quote(kind, name),
        };
        let mut sql = String::new();
        let mut indexes = String::new();
        let mut index_names = BTreeSet::new();
        for e in &self.entities {
            let t = &e.table;
            if include.is_some_and(|s| !s.contains(&t.name)) {
                continue;
            }
            let table = object(&t.name);
            ensure!(
                !t.columns.is_empty(),
                tf!("{} 没有字段", "{} has no columns", t.name)
            );
            let mut defs = t
                .columns
                .iter()
                .map(|c| column_def(c, t, &self.engine, kind, &mut warnings))
                .collect::<Result<Vec<_>>>()?;
            let keys = t
                .columns
                .iter()
                .filter(|c| c.primary_key)
                .map(|c| c.name.clone())
                .collect::<Vec<_>>();
            if !keys.is_empty() {
                defs.push(format!("PRIMARY KEY ({})", list(kind, &keys)))
            }
            for ix in &t.indexes {
                if ix.unique && ix.columns == keys {
                    continue;
                }
                if ix.columns.is_empty()
                    || ix
                        .columns
                        .iter()
                        .any(|n| !t.columns.iter().any(|c| &c.name == n))
                {
                    warnings.push(tf!(
                        "{} 的表达式索引 {} 需要手动创建",
                        "Expression index {} {} must be created manually",
                        t.name,
                        ix.name
                    ));
                    continue;
                }
                if ix.name.starts_with("sqlite_autoindex_") && ix.unique {
                    defs.push(format!("UNIQUE ({})", list(kind, &ix.columns)));
                    continue;
                }
                identifier(&ix.name)?;
                if rules.drop_index == DropIndex::ByName {
                    ensure!(
                        index_names.insert(ix.name.clone()),
                        tf!(
                            "目标库的索引名必须唯一 · {}",
                            "Index names must be unique in the target database · {}",
                            ix.name
                        )
                    );
                }
                if !matches!(
                    ix.index_type.to_ascii_uppercase().as_str(),
                    "" | "BTREE" | "B-TREE" | "NONCLUSTERED" | "NORMAL"
                ) {
                    warnings.push(tf!(
                        "索引 {} 已转为普通索引",
                        "Index {} was converted to a regular index",
                        ix.name
                    ));
                }
                indexes.push_str(&format!(
                    "CREATE {}INDEX {} ON {table} ({});\n",
                    if ix.unique { "UNIQUE " } else { "" },
                    quote(kind, &ix.name),
                    list(kind, &ix.columns)
                ));
            }
            for (name, parts) in foreign_groups(t) {
                let Some(definition) =
                    self.foreign_definition(&name, &parts, kind, &object, &mut warnings)?
                else {
                    continue;
                };
                if !rules.alters_columns {
                    defs.push(definition)
                } else {
                    links.push_str(&format!("ALTER TABLE {table} ADD {definition};\n"));
                }
            }
            sql.push_str(&format!(
                "CREATE TABLE {table} (\n  {}\n);\n\n",
                defs.join(",\n  ")
            ));
            for c in &t.columns {
                let text = c.comment.as_deref().unwrap_or_default().trim();
                if text.is_empty() {
                    continue;
                }
                if let Some(statement) =
                    design.comment(&table, &t.name, Some(&c.name), Stored::No, text)
                {
                    sql.push_str(&statement);
                    sql.push('\n');
                }
            }
        }
        if !indexes.is_empty() {
            sql.push_str(&indexes);
            sql.push('\n')
        }
        Ok(Script { sql, warnings })
    }

    pub fn difference(&self, db: &Source, other: &Self, allow_drop: bool) -> Result<Script> {
        self.validate()?;
        other.validate()?;
        ensure!(
            other.missing.is_empty(),
            tf!(
                "比较目标有 {} 张表的结构未能读取，请补齐后再比较",
                "The structures of {} target tables could not be read. Fix that before you compare",
                other.missing.len()
            )
        );
        let mut other = other.clone();
        other.convert(db.kind.clone())?;
        let mut model = self.clone();
        model.convert(db.kind.clone())?;
        let left = model.catalog();
        let right = other.catalog();
        let report = compare::compare(db, &left, &right, true, None, &CancellationToken::new())?;
        let mut script = model.sync_plan(&right.objects, &db.kind, &db.namespace, allow_drop)?;
        for note in &other.warnings {
            script
                .warnings
                .push(tf!("目标模型 · {note}", "Target model · {note}"));
        }
        script.warnings.insert(
            0,
            report.text().replace(
                tr("生成可移植建表语句，仅包含字段、主键和非空约束"),
                tr("根据模型生成建表语句"),
            ),
        );
        Ok(script)
    }
}

fn foreign_groups(table: &TableSchema) -> BTreeMap<String, Vec<&ForeignKeySchema>> {
    let mut groups: BTreeMap<String, Vec<&ForeignKeySchema>> = BTreeMap::new();
    for (n, fk) in table.foreign_keys.iter().enumerate() {
        let name = if fk.name.trim().is_empty() {
            format!("fk_{}_{}", table.name, n.saturating_add(1))
        } else {
            fk.name.clone()
        };
        groups.entry(name).or_default().push(fk);
    }
    groups
}

impl Document {
    fn foreign_definition(
        &self,
        name: &str,
        parts: &[&ForeignKeySchema],
        kind: &Db,
        object: &impl Fn(&str) -> String,
        warnings: &mut Vec<String>,
    ) -> Result<Option<String>> {
        identifier(name)?;
        let fk = parts.first().context(tr("外键缺少字段"))?;
        if fk
            .referenced_schema
            .as_deref()
            .is_some_and(|s| !s.is_empty() && s != self.namespace)
        {
            warnings.push(tf!(
                "跨架构外键 {name} 需要手动创建",
                "Foreign key {name} crosses schemas and must be created manually"
            ));
            return Ok(None);
        }
        let Some(parent) = self
            .entities
            .iter()
            .map(|e| &e.table)
            .find(|t| t.name == fk.referenced_table)
        else {
            warnings.push(tf!(
                "外键 {name} 引用了未加载的表 {}，请单独创建",
                "Foreign key {name} refers to table {}, which is not loaded. Create it separately",
                fk.referenced_table
            ));
            return Ok(None);
        };
        ensure!(
            parts
                .iter()
                .all(|p| p.referenced_table == fk.referenced_table
                    && p.referenced_schema == fk.referenced_schema
                    && p.on_delete == fk.on_delete
                    && p.on_update == fk.on_update),
            tf!(
                "关系 {name} 的字段规则不一致",
                "The column rules of relationship {name} do not match"
            )
        );
        let fields = parts.iter().map(|p| p.column.clone()).collect::<Vec<_>>();
        let remote = parts
            .iter()
            .map(|p| p.referenced_column.clone())
            .collect::<Vec<_>>();
        ensure!(
            fields.iter().collect::<BTreeSet<_>>().len() == fields.len()
                && remote.iter().collect::<BTreeSet<_>>().len() == remote.len(),
            tf!(
                "关系 {name} 的字段重复",
                "Relationship {name} has duplicate columns"
            )
        );
        let parent_key = parent
            .columns
            .iter()
            .filter(|c| c.primary_key)
            .map(|c| c.name.clone())
            .collect::<Vec<_>>();
        ensure!(
            remote
                .iter()
                .all(|s| parent.columns.iter().any(|c| c.name == *s)),
            tf!(
                "关系 {name} 引用了未知字段",
                "Relationship {name} refers to an unknown column"
            )
        );
        ensure!(
            remote == parent_key
                || parent
                    .indexes
                    .iter()
                    .any(|ix| ix.unique && ix.columns == remote),
            tf!(
                "关系 {name} 的目标字段需要主键或唯一索引",
                "The target columns of relationship {name} need a primary key or unique index"
            )
        );
        let on_update = action(kind, &fk.on_update)?;
        let on_delete = action(kind, &fk.on_delete)?;
        let actions = kind.design()?.rules().foreign_key_actions;
        let rules = if actions == ForeignKeyActions::DeleteUnlessDefault {
            if on_update != "NO ACTION" {
                warnings.push(tf!(
                    "{} 没有更新级联，关系 {name} 未保留该规则",
                    "{} has no update cascade, so the rule of relationship {name} was not kept",
                    kind.info().name
                ));
            }
            match on_delete {
                "NO ACTION" => String::new(),
                rule => format!(" ON DELETE {rule}"),
            }
        } else {
            format!(" ON UPDATE {on_update} ON DELETE {on_delete}")
        };
        Ok(Some(format!(
            "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}){rules}",
            quote(kind, name),
            list(kind, &fields),
            object(&fk.referenced_table),
            list(kind, &remote),
        )))
    }
}

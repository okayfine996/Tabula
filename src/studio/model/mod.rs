//! Local relational design documents. They contain metadata only. SQL
//! imports are parsed offline and regenerated from structured definitions.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{Source, compare, dictionary::Dictionary, transfer};
use crate::{
    config::connection::DatabaseKind as Db,
    db::{
        ddl, quote_identifier as quote,
        schema::{ForeignKeySchema, IndexSchema, TableColumn, TableSchema},
    },
    i18n::{tf, tr},
};

mod drawing;
mod fields;
mod pages;
mod parser;
pub use fields::{FieldChange, FieldFilter};
pub use pages::{DiagramItem, Position, Routing};
mod physical;
pub(crate) use drawing::first_half;
pub use drawing::{Drawing, HEADER, Node, ROW, WIDTH};
pub use physical::Script;
pub(crate) use physical::same_type;

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Collection {
    pub documents: Vec<Document>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Notation {
    #[default]
    CrowsFoot,
    Idef1x,
    Barker,
    Uml,
    Simple,
}
impl Notation {
    pub const ALL: [Self; 5] = [
        Self::CrowsFoot,
        Self::Idef1x,
        Self::Barker,
        Self::Uml,
        Self::Simple,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::CrowsFoot => "Crow's Foot",
            Self::Idef1x => "IDEF1X",
            Self::Barker => "Barker",
            Self::Uml => "UML",
            Self::Simple => tr("简洁"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiagramNote {
    pub title: String,
    pub body: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagramPage {
    pub name: String,
    #[serde(default)]
    pub entities: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub positions: BTreeMap<String, Position>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<DiagramNote>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Document {
    pub name: String,
    pub engine: Db,
    pub namespace: String,
    pub level: Level,
    #[serde(default)]
    pub notation: Notation,
    #[serde(default)]
    pub routing: Routing,
    pub entities: Vec<Entity>,
    #[serde(default)]
    pub notes: Vec<DiagramNote>,
    #[serde(default)]
    pub pages: Vec<DiagramPage>,
    #[serde(default)]
    pub glossary: BTreeMap<String, String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Metadata failures are distinct from conversion and import notes.
    #[serde(default)]
    pub missing: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Level {
    Conceptual,
    Logical,
    #[default]
    Physical,
}
impl Level {
    pub const ALL: [Self; 3] = [Self::Conceptual, Self::Logical, Self::Physical];
    pub fn label(self) -> &'static str {
        match self {
            Self::Conceptual => tr("概念"),
            Self::Logical => tr("逻辑"),
            Self::Physical => tr("物理"),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Role {
    #[default]
    Table,
    Fact,
    Dimension,
    Hub,
    Link,
    Satellite,
}
impl Role {
    pub const ALL: [Self; 6] = [
        Self::Table,
        Self::Fact,
        Self::Dimension,
        Self::Hub,
        Self::Link,
        Self::Satellite,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Table => tr("实体"),
            Self::Fact => tr("事实表"),
            Self::Dimension => tr("维度表"),
            Self::Hub => "Hub",
            Self::Link => "Link",
            Self::Satellite => "Satellite",
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entity {
    pub table: TableSchema,
    pub x: f32,
    pub y: f32,
    #[serde(default)]
    pub role: Role,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub color: Option<String>,
}
impl Entity {
    pub fn from_schema(mut table: TableSchema) -> Self {
        // A diagram never stores executable raw DDL from an imported file.
        table.ddl.clear();
        Self {
            table,
            x: 0.,
            y: 0.,
            role: Role::Table,
            note: String::new(),
            color: None,
        }
    }
}
pub fn column(name: String, ty: String, pk: bool, nullable: bool) -> TableColumn {
    TableColumn {
        name,
        data_type: ty,
        primary_key: pk,
        nullable: nullable && !pk,
        default_value: None,
        extra: String::new(),
        comment: None,
    }
}
fn identifier(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty()
            && name.chars().count() <= 256
            && !name.chars().any(char::is_control),
        tr("名称不可为空、含控制符或超过 256 字符")
    );
    Ok(())
}
pub fn empty_table(name: String) -> TableSchema {
    TableSchema {
        name,
        ddl: String::new(),
        columns: vec![],
        foreign_keys: vec![],
        indexes: vec![],
    }
}
fn valid_hex_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
}

impl Document {
    pub fn blank(name: String, engine: Db) -> Self {
        Self {
            name,
            engine,
            namespace: String::new(),
            level: Level::Physical,
            notation: Notation::CrowsFoot,
            routing: Routing::default(),
            entities: vec![],
            notes: vec![],
            pages: vec![],
            glossary: BTreeMap::new(),
            warnings: vec![],
            missing: BTreeSet::new(),
        }
    }

    /// Promote model abstraction level (Conceptual -> Logical -> Physical),
    /// ensuring every entity has a primary key when entering Logical/Physical.
    pub fn promote_level(&mut self, target: Level) {
        self.level = target;
        if matches!(target, Level::Logical | Level::Physical) {
            let pk_type = self
                .engine
                .engine()
                .design()
                .map_or("INTEGER", |design| design.rules().key_type);
            for e in &mut self.entities {
                if !e.table.columns.iter().any(|c| c.primary_key) {
                    if let Some(existing) = e
                        .table
                        .columns
                        .iter_mut()
                        .find(|c| c.name.eq_ignore_ascii_case("id"))
                    {
                        existing.primary_key = true;
                        existing.nullable = false;
                    } else {
                        e.table
                            .columns
                            .insert(0, column("id".into(), pk_type.into(), true, false));
                    }
                }
            }
        }
        if target == Level::Physical {
            let engine = self.engine.clone();
            for e in &mut self.entities {
                for c in &mut e.table.columns {
                    c.data_type = transfer::type_name(c, &engine);
                }
            }
        }
    }
    pub async fn reverse(db: &Source, name: String, cancel: &CancellationToken) -> Result<Self> {
        let names = db.driver.list_tables(&db.namespace).await?;
        Self::reverse_selected(db, name, names, cancel).await
    }
    pub async fn reverse_selected(
        db: &Source,
        name: String,
        mut names: Vec<String>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        super::check_cancel(cancel)?;
        names.sort();
        names.dedup();
        ensure!(
            names.len() <= 600,
            tr("库内超过 600 张表，请按子集创建模型")
        );
        let source = Dictionary::load(db, name, names, BTreeSet::new(), cancel).await?;
        Self::from_dictionary(source)
    }
    pub fn from_dictionary(source: Dictionary) -> Result<Self> {
        let mut model = Self::blank(source.label, source.engine.unwrap_or_default());
        model.namespace = source.namespace;
        model.entities = source
            .objects
            .into_iter()
            .filter(|t| !source.views.contains(&t.name))
            .map(Entity::from_schema)
            .collect();
        model.missing = source.missing.iter().cloned().collect();
        model.warnings = source
            .missing
            .into_iter()
            .map(|n| {
                tf!(
                    "无法读取 {n}，已跳过",
                    "{n} could not be read and was skipped"
                )
            })
            .collect();
        model.validate()?;
        model.layout();
        Ok(model)
    }
    pub fn validate(&self) -> Result<()> {
        identifier(&self.name)?;
        ensure!(super::relational(&self.engine), tr("该模型类型暂不可用"));
        ensure!(self.entities.len() <= 600, tr("模型最多容纳 600 个实体"));
        let mut names = BTreeSet::new();
        for e in &self.entities {
            let t = &e.table;
            identifier(&t.name)?;
            ensure!(
                names.insert(&t.name),
                tf!("实体重名 · {}", "Duplicate entity · {}", t.name)
            );
            ensure!(
                e.x.is_finite()
                    && e.y.is_finite()
                    && (0.0..=1_000_000.).contains(&e.x)
                    && (0.0..=1_000_000.).contains(&e.y),
                tr("无效的实体位置")
            );
            ensure!(
                t.columns.len() <= 4096,
                tf!("表 {} 字段过多", "Table {} has too many columns", t.name)
            );
            let mut seen = BTreeSet::new();
            for c in &t.columns {
                identifier(&c.name)?;
                ensure!(
                    seen.insert(&c.name),
                    tf!(
                        "字段重名 · {}.{}",
                        "Duplicate column · {}.{}",
                        t.name,
                        c.name
                    )
                );
            }
            if let Some(color) = &e.color {
                ensure!(
                    valid_hex_color(color),
                    tf!(
                        "实体颜色格式无效 · {color}",
                        "Invalid entity color format · {color}"
                    )
                );
            }
            for fk in &t.foreign_keys {
                ensure!(
                    seen.contains(&fk.column),
                    tf!(
                        "{} 中缺少外键列 {}",
                        "{} lacks foreign key column {}",
                        t.name,
                        fk.column
                    )
                );
            }
        }
        self.validate_pages(&names)
    }
    pub fn table_names(&self) -> Vec<String> {
        self.entities.iter().map(|e| e.table.name.clone()).collect()
    }
    pub fn info(&self) -> String {
        let fields: usize = self.entities.iter().map(|e| e.table.columns.len()).sum();
        let links: usize = self
            .entities
            .iter()
            .map(|e| {
                e.table
                    .foreign_keys
                    .iter()
                    .map(|f| &f.name)
                    .collect::<BTreeSet<_>>()
                    .len()
            })
            .sum();
        tf!(
            "{} 张表 · {fields} 个字段 · {links} 个关系",
            "Tables: {} · Columns: {fields} · Relationships: {links}",
            self.entities.len()
        )
    }
    pub fn create(&mut self, name: String) -> Result<usize> {
        identifier(&name)?;
        ensure!(
            self.entities.len() < 600
                && !self
                    .entities
                    .iter()
                    .any(|e| e.table.name.eq_ignore_ascii_case(&name)),
            tr("表名已存在或达到实体数量上限")
        );
        let mut table = empty_table(name);
        table
            .columns
            .push(column("id".into(), "INTEGER".into(), true, false));
        let mut entity = Entity::from_schema(table);
        entity.x = 24.;
        entity.y = self
            .entities
            .iter()
            .map(|e| e.y + e.height(self.level) + 44.)
            .fold(24., f32::max);
        self.entities.push(entity);
        Ok(self.entities.len() - 1)
    }
    pub fn rename(&mut self, index: usize, name: String) -> Result<()> {
        identifier(&name)?;
        ensure!(
            !self
                .entities
                .iter()
                .enumerate()
                .any(|(i, e)| i != index && e.table.name.eq_ignore_ascii_case(&name)),
            tr("此名称已有表")
        );
        let e = self.entities.get_mut(index).context(tr("未选中表"))?;
        let old = std::mem::replace(&mut e.table.name, name.clone());
        for page in &mut self.pages {
            if let Some(key) = page.entities.iter_mut().find(|n| **n == old) {
                key.clone_from(&name);
            }
            if let Some(pos) = page.positions.remove(&old) {
                page.positions.insert(name.clone(), pos);
            }
        }
        for item in &mut self.entities {
            for fk in &mut item.table.foreign_keys {
                if fk.referenced_table == old
                    && fk
                        .referenced_schema
                        .as_deref()
                        .is_none_or(|s| s == self.namespace)
                {
                    fk.referenced_table = name.clone();
                }
            }
        }
        Ok(())
    }
    pub fn remove_table(&mut self, index: usize) -> Result<()> {
        ensure!(index < self.entities.len(), tr("请选择实体"));
        let old = self.entities.remove(index).table.name;
        for page in &mut self.pages {
            page.entities.retain(|n| *n != old);
            page.positions.remove(&old);
        }
        for item in &mut self.entities {
            item.table
                .foreign_keys
                .retain(|f| f.referenced_table != old);
        }
        Ok(())
    }
    pub fn field(
        &mut self,
        index: usize,
        col: Option<usize>,
        mut field: TableColumn,
    ) -> Result<usize> {
        identifier(&field.name)?;
        ensure!(
            ddl::valid_type(field.data_type.trim()),
            tr("请使用合法字段类型，如 VARCHAR(255)、DECIMAL(12,2)")
        );
        if field.primary_key {
            field.nullable = false
        }
        let t = &mut self
            .entities
            .get_mut(index)
            .context(tr("请先选中实体"))?
            .table;
        ensure!(
            !t.columns
                .iter()
                .enumerate()
                .any(|(i, c)| Some(i) != col && c.name.eq_ignore_ascii_case(&field.name)),
            tr("同名字段已存在")
        );
        let Some(i) = col else {
            t.columns.push(field);
            return Ok(t.columns.len() - 1);
        };
        let old = t.columns.get_mut(i).context(tr("字段已移除"))?;
        let new = field.name.clone();
        let original = std::mem::replace(old, field).name;
        let target = t.name.clone();
        for link in &mut t.foreign_keys {
            if link.column == original {
                link.column = new.clone()
            }
        }
        for c in t.indexes.iter_mut().flat_map(|ix| ix.columns.iter_mut()) {
            if *c == original {
                *c = new.clone()
            }
        }
        for e in &mut self.entities {
            for link in &mut e.table.foreign_keys {
                if link.referenced_table == target && link.referenced_column == original {
                    link.referenced_column = new.clone();
                }
            }
        }
        Ok(i)
    }
    pub fn remove_field(&mut self, index: usize, col: usize) -> Result<()> {
        let t = &mut self
            .entities
            .get_mut(index)
            .context(tr("请先选中实体"))?
            .table;
        ensure!(col < t.columns.len(), tr("请选择字段"));
        let old = t.columns.remove(col).name;
        let table = t.name.clone();
        t.indexes.retain(|ix| !ix.columns.contains(&old));
        // Removing one part of a composite key drops the whole constraint.
        for e in &mut self.entities {
            let removed = e
                .table
                .foreign_keys
                .iter()
                .filter(|f| {
                    (e.table.name == table && f.column == old)
                        || (f.referenced_table == table && f.referenced_column == old)
                })
                .map(|f| f.name.clone())
                .collect::<BTreeSet<_>>();
            e.table.foreign_keys.retain(|f| !removed.contains(&f.name));
        }
        Ok(())
    }
    pub fn relate(
        &mut self,
        from: usize,
        field: usize,
        to: usize,
        foreign: usize,
        delete: &str,
    ) -> Result<()> {
        let target = &self.entities.get(to).context(tr("请选择关联表"))?.table;
        let key = target
            .columns
            .get(foreign)
            .context(tr("请选择关联字段"))?
            .name
            .clone();
        let other = target.name.clone();
        let t = &mut self.entities.get_mut(from).context(tr("请选择实体"))?.table;
        let c = t.columns.get(field).context(tr("请选择字段"))?;
        ensure!(from != to || field != foreign, tr("字段不能指向自身"));
        ensure!(
            delete != "SET NULL" || c.nullable,
            tr("SET NULL 要求外键字段允许为空")
        );
        ensure!(
            !t.foreign_keys.iter().any(|f| f.column == c.name
                && f.referenced_table == other
                && f.referenced_column == key),
            tr("该关系已存在")
        );
        let mut n = t.foreign_keys.len() + 1;
        let name = loop {
            let name = format!("fk_{}_{}", t.name.chars().take(14).collect::<String>(), n);
            if !t.foreign_keys.iter().any(|f| f.name == name) {
                break name;
            }
            n += 1;
        };
        t.foreign_keys.push(ForeignKeySchema {
            name,
            column: c.name.clone(),
            referenced_table: other,
            referenced_schema: None,
            referenced_column: key,
            on_update: "NO ACTION".into(),
            on_delete: delete.into(),
        });
        Ok(())
    }
    /// Merge a new catalog snapshot without losing manual positions,
    /// modeling notes, glossary entries or local-only entities.
    pub fn refresh(&mut self, other: Self) -> Result<()> {
        ensure!(
            self.engine == other.engine,
            tr("模型与来源使用不同的数据库类型")
        );
        for fresh in other.entities {
            if let Some(old) = self
                .entities
                .iter_mut()
                .find(|e| e.table.name == fresh.table.name)
            {
                old.table = fresh.table;
            } else {
                let i = self.create(fresh.table.name.clone())?;
                self.entities
                    .get_mut(i)
                    .context(tr("新建实体不存在"))?
                    .table = fresh.table;
            }
        }
        self.namespace = other.namespace;
        self.missing = other.missing;
        self.warnings = other.warnings;
        self.validate()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Naming {
    Snake,
    Pascal,
    Upper,
}
impl Naming {
    pub const ALL: [Self; 3] = [Self::Snake, Self::Pascal, Self::Upper];
    pub fn label(self) -> &'static str {
        match self {
            Self::Snake => "snake_case",
            Self::Upper => "UPPER_CASE",
            Self::Pascal => "PascalCase",
        }
    }
    fn apply(self, raw: &str) -> String {
        let mut words = String::new();
        let mut was_lower = false;
        for c in raw.chars() {
            if !c.is_alphanumeric() {
                words.push(' ');
                was_lower = false;
            } else {
                if c.is_uppercase() && was_lower {
                    words.push(' ')
                }
                was_lower = c.is_lowercase() || c.is_numeric();
                words.extend(c.to_lowercase());
            }
        }
        let words = words.split_whitespace().collect::<Vec<_>>();
        match self {
            Self::Snake => words.join("_"),
            Self::Upper => words.join("_").to_uppercase(),
            Self::Pascal => words
                .iter()
                .filter_map(|w| {
                    let mut chars = w.chars();
                    let mut s = chars.next()?.to_uppercase().to_string();
                    s.push_str(chars.as_str());
                    Some(s)
                })
                .collect(),
        }
    }
}
impl Document {
    pub fn normalize(&mut self, style: Naming, prefix: &str) -> Result<()> {
        let mut result = self.clone();
        let convert = |s: &str| {
            format!(
                "{prefix}{}",
                style.apply(s.strip_prefix(prefix).unwrap_or(s))
            )
        };
        for e in &mut result.entities {
            let t = &mut e.table;
            t.name = convert(&t.name);
            for c in &mut t.columns {
                c.name = style.apply(&c.name)
            }
            for ix in &mut t.indexes {
                for c in &mut ix.columns {
                    *c = style.apply(c)
                }
            }
            for fk in &mut t.foreign_keys {
                fk.column = style.apply(&fk.column);
                if fk
                    .referenced_schema
                    .as_ref()
                    .is_none_or(|s| s == &self.namespace)
                {
                    fk.referenced_table = convert(&fk.referenced_table);
                    fk.referenced_column = style.apply(&fk.referenced_column)
                }
            }
        }
        for page in &mut result.pages {
            for table in &mut page.entities {
                *table = convert(table);
            }
            page.positions = std::mem::take(&mut page.positions)
                .into_iter()
                .map(|(name, point)| (convert(&name), point))
                .collect();
        }
        let mut glossary = BTreeMap::new();
        for (term, label) in &self.glossary {
            let new = if self.entities.iter().any(|e| &e.table.name == term) {
                convert(term)
            } else {
                style.apply(term)
            };
            ensure!(
                glossary.insert(new, label.clone()).is_none(),
                tr("命名标准会合并术语，请先调整")
            );
        }
        result.glossary = glossary;
        result.validate()?;
        *self = result;
        Ok(())
    }
    pub fn add_index(
        &mut self,
        id: usize,
        columns: Vec<String>,
        name: String,
        unique: bool,
    ) -> Result<()> {
        let table = &mut self.entities.get_mut(id).context(tr("请选择实体"))?.table;
        identifier(&name)?;
        ensure!(
            !columns.is_empty()
                && columns
                    .iter()
                    .all(|col| table.columns.iter().any(|c| c.name == *col)),
            tr("请选择索引字段")
        );
        ensure!(
            !table.indexes.iter().any(|i| i.name == name),
            tr("索引重名")
        );
        table.indexes.push(IndexSchema {
            simple: false,
            partial: false,
            name,
            columns,
            unique,
            index_type: "BTREE".into(),
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests;

//! Compare live schemas or a saved dictionary against a destination.
//! A file can describe columns but its SQL, defaults, type expressions and
//! index expressions are never passed to the connection.
pub mod sync;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    path::Path,
};

use anyhow::{Result, ensure};
use tokio_util::sync::CancellationToken;

use super::{
    Source, check_cancel,
    dictionary::Dictionary,
    transfer::{portable_table, type_name},
};
use crate::{
    config::connection::DatabaseKind,
    db::{quote_identifier, schema::TableSchema},
    local_file::{MIB, read_limited},
};

#[derive(Default)]
pub struct Report {
    pub deltas: Vec<Delta>,
    pub equal: usize,
    pub warnings: Vec<String>,
    pub label: String,
}
pub struct Delta {
    pub name: String,
    pub notes: Vec<String>,
    pub sql: String,
}
impl Report {
    pub fn script(&self) -> String {
        let mut out = String::new();
        for change in &self.deltas {
            if !change.sql.trim().is_empty() {
                out.push_str(change.sql.trim_end_matches([';', ' ', '\n']));
                out.push_str(";\n\n");
            }
        }
        out
    }
    pub fn text(&self) -> String {
        let mut out = format!(
            "{}\n{} 项差异 · {} 个对象相同\n\n",
            self.label,
            self.deltas.len(),
            self.equal
        );
        for msg in &self.warnings {
            let _ = writeln!(out, "! {msg}");
        }
        for delta in &self.deltas {
            let _ = writeln!(out, "\n[{}]", delta.name);
            for diff in &delta.notes {
                let _ = writeln!(out, "- {diff}");
            }
        }
        out
    }
}
pub fn read(path: &Path) -> Result<Dictionary> {
    ensure!(
        path.metadata()?.len() <= 32 * 1024 * 1024,
        "结构快照不能超过 32 MiB"
    );
    let dict: Dictionary = serde_json::from_slice(&read_limited(path, 32 * MIB)?)?;
    let mut seen = BTreeSet::new();
    for obj in &dict.objects {
        ensure!(
            seen.insert(&obj.name)
                && !obj.name.is_empty()
                && !obj.name.chars().any(char::is_control),
            "快照对象名重复或无效"
        );
        let mut names = BTreeSet::new();
        for col in &obj.columns {
            ensure!(
                names.insert(&col.name)
                    && !col.name.is_empty()
                    && !col.name.chars().any(char::is_control),
                "快照字段名重复或无效"
            );
        }
    }
    Ok(dict)
}
pub async fn live(db: &Source, label: String, cancel: &CancellationToken) -> Result<Dictionary> {
    let mut objects = db.driver.list_tables(&db.namespace).await?;
    let views = db
        .driver
        .list_views(&db.namespace)
        .await?
        .into_iter()
        .collect::<BTreeSet<_>>();
    objects.extend(views.iter().cloned());
    objects.sort();
    objects.dedup();
    Dictionary::load(db, label, objects, views, cancel).await
}

fn table_delta(
    db: &Source,
    source: &TableSchema,
    target: Option<&TableSchema>,
    schema: &str,
    live_same_kind: bool,
    same_name: bool,
) -> Result<Delta> {
    let kind = &db.kind;
    let name = target.map_or_else(|| source.name.clone(), |t| t.name.clone());
    if live_same_kind
        && same_name
        && matches!(kind, DatabaseKind::Postgres | DatabaseKind::Mysql)
        && !schema.is_empty()
        && !db.namespace.is_empty()
    {
        let diff = crate::db::schema_diff::compare_table_schemas(
            kind,
            schema,
            &db.namespace,
            source,
            target,
        );
        return Ok(Delta {
            name,
            notes: diff.changes,
            sql: diff.sync_sql,
        });
    }
    let mut delta = Delta {
        name: name.clone(),
        notes: vec![],
        sql: String::new(),
    };
    let Some(target) = target else {
        delta.notes.push("目标缺少表".into());
        if live_same_kind
            && *kind == DatabaseKind::Sqlite
            && same_name
            && source
                .ddl
                .trim_start()
                .to_ascii_uppercase()
                .starts_with("CREATE TABLE ")
        {
            delta.sql = source.ddl.clone();
        } else {
            delta.sql = portable_table(db, &name, source)?.1;
            delta
                .notes
                .push("生成可移植建表语句，仅包含字段、主键和非空约束".into());
        }
        return Ok(delta);
    };
    for c in &source.columns {
        if let Some(t) = target.columns.iter().find(|t| t.name == c.name) {
            if !t.data_type.eq_ignore_ascii_case(&c.data_type) {
                delta.notes.push(format!(
                    "字段 {} 类型不同 · 源 {} / 目标 {}",
                    c.name, c.data_type, t.data_type
                ));
            }
            if c.primary_key != t.primary_key
                || c.nullable != t.nullable
                || c.default_value != t.default_value
                || c.extra != t.extra
            {
                delta.notes.push(format!(
                    "字段 {} 的主键、空值规则、默认值或附加属性不同",
                    c.name
                ));
            }
            if c.comment != t.comment {
                delta.notes.push(format!("字段 {} 的注释不同", c.name));
            }
        } else {
            delta.notes.push(format!("目标缺少字段 {}", c.name));
            if c.nullable && !c.primary_key && c.extra.is_empty() && c.default_value.is_none() {
                let alter = if *kind == DatabaseKind::SqlServer {
                    "ADD"
                } else {
                    "ADD COLUMN"
                };
                let ty = if *kind == DatabaseKind::Sqlite
                    && live_same_kind
                    && matches!(
                        c.data_type.to_ascii_uppercase().as_str(),
                        "TEXT" | "INTEGER" | "REAL" | "NUMERIC" | "BLOB"
                    ) {
                    c.data_type.clone()
                } else {
                    type_name(c, kind)
                };
                let _ = writeln!(
                    delta.sql,
                    "ALTER TABLE {} {alter} {} {ty};",
                    db.object(&name),
                    quote_identifier(kind, &c.name)
                );
            }
        }
    }
    for c in &target.columns {
        if !source.columns.iter().any(|s| s.name == c.name) {
            delta.notes.push(format!("保留目标独有字段 {}", c.name));
        }
    }
    for idx in &source.indexes {
        if let Some(t) = target.indexes.iter().find(|t| t.name == idx.name) {
            if t.columns != idx.columns || t.unique != idx.unique || t.index_type != idx.index_type
            {
                delta.notes.push(format!("索引 {} 定义不同", idx.name));
            }
        } else {
            delta.notes.push(format!("目标缺少索引 {}", idx.name));
            if *kind == DatabaseKind::Sqlite
                && same_name
                && live_same_kind
                && !idx.name.starts_with("sqlite_")
                && !idx.columns.is_empty()
                && idx
                    .columns
                    .iter()
                    .all(|key| target.columns.iter().any(|c| &c.name == key))
            {
                // Only include a known simple index, never synthesize a
                // different expression, partial or collation-specific index.
                let cols = idx
                    .columns
                    .iter()
                    .map(|c| quote_identifier(kind, c))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "CREATE {}INDEX {} ON {} ({cols});",
                    if idx.unique { "UNIQUE " } else { "" },
                    quote_identifier(kind, &idx.name),
                    quote_identifier(kind, &name)
                );
                if source.ddl.contains(&sql) {
                    let _ = writeln!(delta.sql, "{sql}");
                }
            }
        }
    }
    for index in &target.indexes {
        if !source.indexes.iter().any(|i| i.name == index.name) {
            delta.notes.push(format!("保留目标独有索引 {}", index.name));
        }
    }
    let foreign_keys = |s: &TableSchema| {
        s.foreign_keys
            .iter()
            .map(|k| {
                (
                    &k.column,
                    &k.referenced_table,
                    &k.referenced_column,
                    &k.on_update,
                    &k.on_delete,
                )
            })
            .map(|(c, t, f, u, d)| (c.clone(), t.clone(), f.clone(), u.clone(), d.clone()))
            .collect::<BTreeSet<_>>()
    };
    if foreign_keys(source) != foreign_keys(target) {
        delta.notes.push("外键关系或级联规则不同".into());
    }
    Ok(delta)
}

pub fn compare(
    db: &Source,
    source: &Dictionary,
    target: &Dictionary,
    external: bool,
    pair: Option<(&str, &str)>,
    cancel: &CancellationToken,
) -> Result<Report> {
    let mut report = Report {
        label: format!("{}  →  {}", source.label, target.label),
        ..Report::default()
    };
    for (which, dict) in [("来源", source), ("目标", target)] {
        for name in &dict.missing {
            report
                .warnings
                .push(format!("{which}无法读取 {name}，跳过比较"));
        }
    }
    let native = !external && source.engine.as_ref() == Some(&db.kind);
    let targets = target
        .objects
        .iter()
        .map(|o| (o.name.as_str(), o))
        .collect::<BTreeMap<_, _>>();
    let sources = source
        .objects
        .iter()
        .map(|o| o.name.as_str())
        .collect::<BTreeSet<_>>();
    for object in &source.objects {
        check_cancel(cancel)?;
        if pair.is_some_and(|(name, _)| name != object.name) {
            continue;
        }
        let target_name = pair.map(|(_, t)| t).unwrap_or(&object.name);
        if target.missing.iter().any(|o| o == target_name) {
            continue;
        }
        let other = targets.get(target_name).copied();
        let source_view = source.views.contains(&object.name);
        let target_view = target.views.contains(target_name);
        let same_name = target_name == object.name;
        let mut delta = if source_view || target_view {
            let diff = match other {
                None => Some("目标缺少视图"),
                Some(_) if source_view != target_view => Some("源和目标的对象类型不同"),
                Some(view) if object.ddl.trim() != view.ddl.trim() => Some("视图 SQL 定义不同"),
                _ => None,
            };
            Delta {
                name: object.name.clone(),
                notes: diff.into_iter().map(str::to_string).collect(),
                sql: String::new(),
            }
        } else {
            table_delta(db, object, other, &source.namespace, native, same_name)?
        };
        if !same_name {
            delta.name = format!("{} → {}", object.name, target_name);
        }
        if delta.notes.is_empty() {
            report.equal += 1;
        } else {
            report.deltas.push(delta);
        }
    }
    if pair.is_none() {
        for t in &target.objects {
            if !sources.contains(t.name.as_str()) && !source.missing.contains(&t.name) {
                report.deltas.push(Delta {
                    name: t.name.clone(),
                    notes: vec!["目标独有，保留此对象".into()],
                    sql: String::new(),
                });
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn compare_labels_and_untrusted_metadata_are_separate_from_sql() -> Result<()> {
        let db = crate::studio::demo().await?;
        let token = CancellationToken::new();
        let mut src = live(&db, "src".into(), &token).await?;
        let dst = live(&db, "dest".into(), &token).await?;
        let report = compare(&db, &src, &dst, false, None, &token)?;
        assert_eq!(report.equal, 10);
        assert!(report.deltas.is_empty());
        let mut field = src.objects[0].columns[0].clone();
        field.name = "extra".into();
        field.primary_key = false;
        field.nullable = true;
        field.data_type = "TEXT; DROP TABLE orders; --".into();
        src.objects[0].columns.push(field);
        let report = compare(&db, &src, &dst, true, None, &token)?;
        assert_eq!(report.deltas.len(), 1);
        let sql = report.script();
        assert!(sql.contains("ADD COLUMN"));
        assert!(!sql.contains("DROP TABLE"));
        db.rows(&sql).await?;
        assert!(
            db.schema(&src.objects[0].name)
                .await?
                .columns
                .iter()
                .any(|c| c.name == "extra")
        );
        Ok(())
    }
}

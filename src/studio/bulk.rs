//! Multi-table transfers share the single-table value conversion and
//! optimistic write guards. The preview, exported script and transaction
//! have one ordering: create, parent-first upsert, child-first delete.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{
    Source,
    changes::{Destination, Plan},
    check_cancel, quote_identifier,
    transfer::{self, Method, Request},
};
use crate::{config::connection::DatabaseKind as Db, db::schema::TableSchema};

pub const MAX_TABLES: usize = 200;
const MAX_SQL: usize = 96 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Options {
    pub tables: Vec<String>,
    pub method: Method,
    pub prefix: String,
    pub suffix: String,
    pub limit: usize,
    pub schema_only: bool,
    pub foreign_keys: bool,
    pub create_missing: bool,
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            tables: vec![],
            method: Method::Create,
            prefix: "copy_".into(),
            suffix: String::new(),
            limit: 10000,
            schema_only: false,
            foreign_keys: true,
            create_missing: false,
            insert: true,
            update: true,
            delete: false,
        }
    }
}

pub struct Batch {
    pub destination: Destination,
    pub plans: Vec<Plan>,
    pub warnings: Vec<String>,
}
#[derive(Default, Debug, PartialEq)]
pub struct Counts {
    pub creates: usize,
    pub inserts: usize,
    pub updates: usize,
    pub deletes: usize,
    pub unchanged: usize,
    pub retained: usize,
    pub links: usize,
}

fn renamed(name: &str, kind: &Db, prefix: &str, suffix: &str) -> Result<String> {
    let value = if *kind == Db::SqlServer
        && let Some((schema, table)) = name.split_once('.')
    {
        format!("{schema}.{prefix}{table}{suffix}")
    } else {
        format!("{prefix}{name}{suffix}")
    };
    ensure!(
        !value.trim().is_empty() && !value.chars().any(char::is_control),
        "目标表名无效"
    );
    match kind {
        Db::Postgres => ensure!(
            value.len() <= 63,
            "目标表名 {value} 超过 PostgreSQL 的 63 字节限制"
        ),
        Db::Mysql => ensure!(
            value.chars().count() <= 64,
            "目标表名 {value} 超过 64 个字符"
        ),
        Db::SqlServer => ensure!(
            value
                .split('.')
                .all(|s| !s.is_empty() && s.chars().count() <= 128)
                && value.split('.').count() <= 2,
            "SQL Server 目标名称无效"
        ),
        _ => (),
    }
    Ok(value)
}

fn action(value: &str, kind: &Db) -> Result<&'static str> {
    Ok(
        match value.replace('_', " ").to_ascii_uppercase().as_str() {
            "" | "NO ACTION" => "NO ACTION",
            "RESTRICT" if *kind == Db::SqlServer => "NO ACTION",
            "RESTRICT" => "RESTRICT",
            "CASCADE" => "CASCADE",
            "SET NULL" => "SET NULL",
            "SET DEFAULT" => {
                bail!("外键使用 SET DEFAULT，跨库复制不迁移默认值，请关闭复制外键后单独处理")
            }
            _ => bail!("不支持的外键规则 {value}"),
        },
    )
}

fn same_namespace(schema: Option<&str>, source: &Source) -> bool {
    schema.is_none_or(|value| value.is_empty() || value == source.namespace)
}

// Preserve the order of component columns reported by the database.
// Constraint names and actions are never pasted verbatim into the DDL.
fn add_links(
    db: &Source,
    source: &TableSchema,
    targets: &BTreeMap<String, String>,
    plan: &mut Plan,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for fk in &source.foreign_keys {
        groups.entry(&fk.name).or_default().push(fk);
    }
    let target = &plan.target.db;
    let q = |n: &str| quote_identifier(&target.kind, n);
    let mut clauses = String::new();
    for (name, columns) in groups {
        let first = columns[0];
        let Some(parent) = targets
            .get(&first.referenced_table)
            .filter(|_| same_namespace(first.referenced_schema.as_deref(), db))
        else {
            warnings.push(format!(
                "{} · 未选择被引用表 {}，不复制外键 {name}",
                source.name, first.referenced_table
            ));
            continue;
        };
        ensure!(
            columns
                .iter()
                .all(|c| c.referenced_table == first.referenced_table
                    && !c.referenced_column.is_empty()
                    && source.columns.iter().any(|field| field.name == c.column)),
            "外键 {name} 的字段不完整"
        );
        let local = columns
            .iter()
            .map(|c| q(&c.column))
            .collect::<Vec<_>>()
            .join(", ");
        let remote = columns
            .iter()
            .map(|c| q(&c.referenced_column))
            .collect::<Vec<_>>()
            .join(", ");
        let reference = if target.kind == Db::Sqlite {
            q(parent)
        } else {
            target.object(parent)
        };
        let on_update = action(&first.on_update, &target.kind)?;
        let on_delete = action(&first.on_delete, &target.kind)?;
        clauses.push_str(&format!(
            ",\n  FOREIGN KEY ({local}) REFERENCES {reference} ({remote}) ON UPDATE {on_update} \
             ON DELETE {on_delete}"
        ));
        for c in columns {
            let mut fk = c.clone();
            fk.referenced_table = parent.to_owned();
            fk.referenced_schema = Some(target.namespace.clone());
            plan.table.foreign_keys.push(fk);
        }
    }
    if !clauses.is_empty() {
        let ddl = plan.create.as_mut().context("需要新建目标表")?;
        let at = ddl.rfind("\n)").context("建表语句缺少结尾")?;
        ddl.insert_str(at, &clauses);
        plan.table.ddl = ddl.clone();
    }
    Ok(())
}

fn dependency_order(plans: Vec<Plan>) -> Result<Vec<Plan>> {
    let mut all = plans
        .into_iter()
        .map(|p| (p.table.name.clone(), p))
        .collect::<BTreeMap<_, _>>();
    let mut ordered = Vec::new();
    while !all.is_empty() {
        let found = all
            .iter()
            .find(|(name, plan)| {
                !plan.table.foreign_keys.iter().any(|fk| {
                    fk.referenced_table != name.as_str()
                        && same_namespace(fk.referenced_schema.as_deref(), &plan.target.db)
                        && all.contains_key(&fk.referenced_table)
                })
            })
            .map(|(name, _)| name.clone());
        let Some(name) = found else {
            bail!(
                "存在循环外键依赖，无法安排写入顺序 · {}。请拆分传输或先单独处理外键",
                all.keys().take(8).cloned().collect::<Vec<_>>().join("、")
            )
        };
        ordered.push(all.remove(&name).context("无法定位传输计划中的表")?);
    }
    Ok(ordered)
}

impl Options {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_TABLES).contains(&self.tables.len()),
            "请选择 1 到 {MAX_TABLES} 张表"
        );
        ensure!((1..=100000).contains(&self.limit), "每表行数上限超出范围");
        ensure!(
            !self.schema_only || self.method == Method::Create,
            "仅复制结构需要选择新建表"
        );
        ensure!(
            !self.delete || self.method == Method::Sync,
            "删除仅适用于同步"
        );
        ensure!(
            self.method != Method::Sync || self.insert || self.update || self.delete,
            "请至少选择一项同步操作"
        );
        ensure!(
            self.tables.iter().collect::<BTreeSet<_>>().len() == self.tables.len(),
            "源表不能重复"
        );
        Ok(())
    }
    pub async fn prepare(
        &self,
        db: &Source,
        dest: Destination,
        cancel: &CancellationToken,
    ) -> Result<Batch> {
        self.validate()?;
        check_cancel(cancel)?;
        ensure!(
            super::relational(&db.kind) && super::relational(&dest.db.kind),
            "源和目标需要关系数据库"
        );
        let mut names = BTreeMap::new();
        let mut unique = BTreeSet::new();
        let old = dest
            .db
            .driver
            .list_tables(&dest.db.namespace)
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
        let views = dest
            .db
            .driver
            .list_views(&dest.db.namespace)
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
        for table in &self.tables {
            let to = renamed(table, &dest.db.kind, &self.prefix, &self.suffix)?;
            ensure!(unique.insert(to.to_lowercase()), "目标表名称冲突 · {to}");
            ensure!(!views.contains(&to), "目标名称已被视图使用 · {to}");
            if Arc::ptr_eq(&db.driver, &dest.db.driver) && db.namespace == dest.db.namespace {
                ensure!(
                    !self.tables.iter().any(|n| n.eq_ignore_ascii_case(&to)),
                    "目标与源表重叠 · {to}，请设置前缀或后缀"
                );
            }
            names.insert(table.clone(), to);
        }
        let mut bytes = 0;
        let mut warnings = vec![];
        let mut plans = vec![];
        for (from, to) in &names {
            check_cancel(cancel)?;
            let method = if self.method == Method::Sync && self.create_missing && !old.contains(to)
            {
                ensure!(self.insert, "新建缺少的表需要启用新增行");
                Method::Create
            } else {
                self.method
            };
            ensure!(
                method != Method::Create || !old.contains(to),
                "目标表 {to} 已存在，未覆盖。可改用同步或添加前缀"
            );
            ensure!(
                method == Method::Create || old.contains(to),
                "目标表 {to} 不存在"
            );
            let schema = db.schema(from).await?;
            let (table, ddl) = if method == Method::Create {
                let (table, ddl) = transfer::portable_table(&dest.db, to, &schema)?;
                (table, Some(ddl))
            } else {
                (dest.db.schema(to).await?, None)
            };
            let mut plan = Plan::new(dest.clone(), table, ddl);
            if method == Method::Create && self.foreign_keys {
                add_links(db, &schema, &names, &mut plan, &mut warnings)?;
            }
            if !self.schema_only {
                let mapping = transfer::by_name(&schema, &plan.table, &dest.db.kind);
                let missing = schema
                    .columns
                    .iter()
                    .filter(|c| !mapping.iter().any(|m| m.source.as_deref() == Some(&c.name)))
                    .map(|c| c.name.clone())
                    .collect::<Vec<_>>();
                if !missing.is_empty() {
                    warnings.push(format!("{from} · 未映射的源字段 {}", missing.join("、")));
                }
                let req = Request {
                    from: from.clone(),
                    to: to.clone(),
                    method,
                    insert: self.insert,
                    update: self.update,
                    delete: self.delete && method == Method::Sync,
                    limit: self.limit,
                    mapping,
                };
                let data = db.sample(from, self.limit).await?;
                ensure!(
                    !data.partial(),
                    "源表 {from} 超过 {} 行，不能传输不完整的数据",
                    self.limit
                );
                check_cancel(cancel)?;
                let target = if method == Method::Sync {
                    let target = dest.db.sample(to, self.limit).await?;
                    ensure!(
                        !target.partial(),
                        "目标表 {to} 超过 {} 行，不能比较不完整的数据",
                        self.limit
                    );
                    Some(target.set)
                } else {
                    None
                };
                req.compare(&mut plan, &data.set, target.as_ref(), &req.mapping, cancel)
                    .with_context(|| format!("{from} → {to}"))?;
            }
            bytes += plan
                .create
                .iter()
                .chain(&plan.statements)
                .map(String::len)
                .sum::<usize>();
            ensure!(bytes <= MAX_SQL, "本次生成的 SQL 超过 96 MiB，请分批传输");
            plans.push(plan);
        }
        let plans = dependency_order(plans)?;
        if plans.iter().any(|p| p.deletes > 0) {
            check_delete_scope(&dest.db, &plans, cancel).await?;
        }
        Ok(Batch {
            destination: dest,
            plans,
            warnings,
        })
    }
}

// Cascading deletes can remove records outside the bounds of a preview.
// Require a separately reviewed parent delete in that case.
async fn check_delete_scope(db: &Source, plans: &[Plan], cancel: &CancellationToken) -> Result<()> {
    let deleted = plans
        .iter()
        .filter(|p| p.deletes > 0)
        .map(|p| p.table.name.as_str())
        .collect::<BTreeSet<_>>();
    for table in db.driver.list_tables(&db.namespace).await? {
        check_cancel(cancel)?;
        let schema = db.schema(&table).await?;
        for fk in &schema.foreign_keys {
            if deleted.contains(fk.referenced_table.as_str())
                && same_namespace(fk.referenced_schema.as_deref(), db)
                && matches!(
                    fk.on_delete.to_ascii_uppercase().replace('_', " ").as_str(),
                    "CASCADE" | "SET NULL" | "SET DEFAULT"
                )
            {
                bail!(
                    "删除 {} 的行可能通过外键修改 {table} \
                     的其他数据。请关闭删除选项，单独核对这些记录",
                    fk.referenced_table
                );
            }
        }
    }
    Ok(())
}

impl Batch {
    pub fn counts(&self) -> Counts {
        let mut out = Counts::default();
        for p in &self.plans {
            out.creates += usize::from(p.create.is_some());
            out.inserts += p.inserts;
            out.updates += p.updates;
            out.deletes += p.deletes;
            out.unchanged += p.unchanged;
            out.retained += p.retained;
            if p.create.is_some() {
                out.links += p
                    .table
                    .foreign_keys
                    .iter()
                    .map(|fk| &fk.name)
                    .collect::<BTreeSet<_>>()
                    .len();
            }
        }
        out
    }
    pub fn summary(&self) -> String {
        let c = self.counts();
        format!(
            "{} 张表 · 新建 {} · 新增 {} · 更新 {} · 删除 {}",
            self.plans.len(),
            c.creates,
            c.inserts,
            c.updates,
            c.deletes
        )
    }
    pub fn empty(&self) -> bool {
        self.plans.iter().all(Plan::is_empty)
    }
    fn ddl(&self) -> impl Iterator<Item = &String> {
        self.plans.iter().filter_map(|p| p.create.as_ref())
    }
    fn data(&self) -> impl Iterator<Item = &String> {
        self.plans
            .iter()
            .flat_map(|p| p.statements.iter().take(p.statements.len() - p.deletes))
            .chain(
                self.plans
                    .iter()
                    .rev()
                    .flat_map(|p| p.statements.iter().skip(p.statements.len() - p.deletes)),
            )
    }
    pub fn sql(&self, limit: usize) -> String {
        let mut out = String::new();
        for statement in self.ddl().chain(self.data()).take(limit) {
            out.push_str(statement.trim_end_matches(';'));
            out.push_str(";\n");
        }
        out
    }
    pub async fn apply(&self) -> Result<u64> {
        ensure!(!self.destination.read_only, "目标连接只读");
        ensure!(!self.empty(), "没有需要写入的变更");
        let db = &self.destination.db;
        ensure!(db.driver.supports_transactions(), "目标数据库不支持事务");
        db.driver.ensure_can_reopen()?;
        let current = db
            .driver
            .list_tables(&db.namespace)
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
        for p in &self.plans {
            let table = &p.table.name;
            if p.create.is_some() {
                ensure!(
                    !current.contains(table),
                    "目标表 {table} 已存在，请重新预览"
                );
                continue;
            }
            ensure!(current.contains(table), "目标表 {table} 已移除，请重新预览");
            let schema = db.schema(table).await?;
            let fingerprint = |s: &TableSchema| serde_json::to_vec(&(&s.columns, &s.foreign_keys));
            ensure!(
                fingerprint(&schema)? == fingerprint(&p.table)?,
                "目标表 {table} 的字段或外键已改变，请重新比较"
            );
            if !p.statements.is_empty() {
                db.driver.ensure_atomic_import_target(table).await?;
            }
        }
        if self.plans.iter().any(|p| p.deletes > 0) {
            check_delete_scope(db, &self.plans, &CancellationToken::new()).await?;
        }
        let mut operations = Vec::new();
        let mut created = Vec::new();
        if db.kind == Db::Mysql {
            // MySQL implicitly commits DDL. Finish all checks first. Do not
            // issue a compensating DROP, which could remove concurrent data.
            for plan in &self.plans {
                let Some(ddl) = &plan.create else { continue };
                let table = &plan.table.name;
                db.driver.execute_object_sql(ddl).await.with_context(|| {
                    format!(
                        "创建 {table} 失败。此前已独立提交的 {} 张表将保留，尚未写入数据",
                        created.len()
                    )
                })?;
                created.push(table.as_str());
                db.driver
                    .ensure_atomic_import_target(table)
                    .await
                    .with_context(|| format!("无法确认新表 {table} 支持事务，已创建的表将保留"))?;
            }
        } else {
            operations.extend(self.ddl().cloned());
        }
        operations.extend(self.data().cloned());
        if operations.is_empty() {
            return Ok(0);
        }
        let written = db.driver.execute_transaction(&operations).await;
        if created.is_empty() {
            written
        } else {
            written.with_context(|| {
                format!(
                    "数据写入失败，MySQL 单独创建的表仍会保留 · {}",
                    created.join("、")
                )
            })
        }
    }
}

#[cfg(test)]
mod tests;

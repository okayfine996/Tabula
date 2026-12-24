use std::path::Path;

use sqlparser::{
    ast::{
        AlterTableOperation, ColumnOption, Expr, ForeignKeyConstraint, IndexColumn, ObjectName,
        Statement, TableConstraint,
    },
    dialect::{Dialect, GenericDialect},
    parser::Parser,
};

use super::*;
use crate::{
    db::sql_splitter::split_sql_with_kind,
    i18n::{tf, tr},
    local_file::{MIB, read_text},
};

fn short(name: &ObjectName) -> Result<String> {
    name.0
        .last()
        .and_then(|n| n.as_ident())
        .map(|n| n.value.clone())
        .context(tr("需要静态对象名"))
}
fn fields(columns: &[IndexColumn]) -> Result<Vec<String>> {
    columns
        .iter()
        .map(|i| match &i.column.expr {
            Expr::Identifier(id) => Ok(id.value.clone()),
            _ => bail!(tr("模型只接受按列创建的普通索引")),
        })
        .collect()
}
fn index(table: &mut TableSchema, name: Option<String>, columns: Vec<String>, unique: bool) {
    let name = name.unwrap_or_else(|| format!("ix_{}_{}", table.name, table.indexes.len() + 1));
    table.indexes.push(IndexSchema {
        simple: false,
        name,
        columns,
        unique,
        index_type: "BTREE".into(),
    });
}
fn reference(table: &mut TableSchema, source: Vec<String>, fk: ForeignKeyConstraint) -> Result<()> {
    let other = short(&fk.foreign_table)?;
    let target = fk.referred_columns;
    ensure!(
        target.is_empty() || target.len() == source.len(),
        tr("外键列数量不一致")
    );
    let name = fk
        .name
        .or(fk.index_name)
        .map(|n| n.value)
        .unwrap_or_else(|| format!("fk_{}_{}", table.name, table.foreign_keys.len() + 1));
    for (i, column) in source.into_iter().enumerate() {
        table.foreign_keys.push(ForeignKeySchema {
            name: name.clone(),
            column,
            referenced_table: other.clone(),
            referenced_schema: None,
            referenced_column: target.get(i).map(|v| v.value.clone()).unwrap_or_default(),
            on_update: fk
                .on_update
                .map(|x| x.to_string())
                .unwrap_or_else(|| "NO ACTION".into()),
            on_delete: fk
                .on_delete
                .map(|x| x.to_string())
                .unwrap_or_else(|| "NO ACTION".into()),
        })
    }
    Ok(())
}
fn constraint(
    table: &mut TableSchema,
    item: TableConstraint,
    warnings: &mut Vec<String>,
) -> Result<()> {
    match item {
        TableConstraint::PrimaryKey(pk) => {
            let names = fields(&pk.columns)?;
            for name in names {
                let col = table
                    .columns
                    .iter_mut()
                    .find(|c| c.name == name)
                    .context(tr("主键引用了未知字段"))?;
                col.primary_key = true;
                col.nullable = false;
            }
        }
        TableConstraint::Unique(key) => index(
            table,
            key.index_name.or(key.name).map(|n| n.value),
            fields(&key.columns)?,
            true,
        ),
        TableConstraint::Index(key) => index(
            table,
            key.name.map(|n| n.value),
            fields(&key.columns)?,
            false,
        ),
        TableConstraint::ForeignKey(fk) => reference(
            table,
            fk.columns.iter().map(|n| n.value.clone()).collect(),
            fk,
        )?,
        _ => warnings.push(tf!(
            "{} · 保留字段，跳过高级约束",
            "{} · columns kept, advanced constraints skipped",
            table.name
        )),
    }
    Ok(())
}
impl Document {
    pub fn read(path: &Path, engine: Db) -> Result<Self> {
        ensure!(
            path.metadata()?.len() <= 16 * 1024 * 1024,
            tr("模型或 SQL 文件不能超过 16 MiB")
        );
        let s = read_text(path, 16 * MIB)?;
        if path
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("sql"))
        {
            return Self::parse_sql(
                path.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                engine,
                &s,
            );
        }
        if let Ok(mut doc) = serde_json::from_str::<Document>(&s) {
            doc.validate()?;
            for e in &mut doc.entities {
                e.table.ddl.clear()
            }
            return Ok(doc);
        }
        Self::from_dictionary(
            serde_json::from_str(&s).context(tr("请选择模型 JSON、数据字典 JSON 或 SQL 文件"))?,
        )
    }

    pub fn parse_sql(name: String, engine: Db, sql: &str) -> Result<Self> {
        let dialect = engine.engine().parser();
        let mut model = Self::blank(name, engine.clone());
        let mut deferred = Vec::new();
        let mut ignored = 0;
        for (i, chunk) in split_sql_with_kind(sql, Some(&engine)).iter().enumerate() {
            let parse = |d: &dyn Dialect| {
                Parser::new(d)
                    .with_recursion_limit(96)
                    .try_with_sql(chunk)?
                    .parse_statements()
            };
            let statements = match parse(dialect).or_else(|_| parse(&GenericDialect {})) {
                Ok(items) => items,
                Err(_) => {
                    model.warnings.push(tf!(
                        "第 {} 段 SQL 未能解析，已跳过",
                        "SQL section {} could not be parsed and was skipped",
                        i + 1
                    ));
                    continue;
                }
            };
            for stmt in statements {
                match stmt {
                    Statement::CreateTable(t) if !t.columns.is_empty() => {
                        let mut table = empty_table(short(&t.name)?);
                        for field in t.columns {
                            let mut c =
                                column(field.name.value, field.data_type.to_string(), false, true);
                            if c.data_type.is_empty() {
                                c.data_type = "TEXT".into()
                            }
                            for opt in field.options {
                                match opt.option {
                                    ColumnOption::PrimaryKey(_) => {
                                        c.primary_key = true;
                                        c.nullable = false;
                                    }
                                    ColumnOption::NotNull => c.nullable = false,
                                    ColumnOption::Null => {}
                                    ColumnOption::Default(e) => {
                                        c.default_value = Some(e.to_string())
                                    }
                                    ColumnOption::Comment(s) => c.comment = Some(s),
                                    ColumnOption::Unique(_) => index(
                                        &mut table,
                                        opt.name.map(|n| n.value),
                                        vec![c.name.clone()],
                                        true,
                                    ),
                                    ColumnOption::ForeignKey(fk) => {
                                        reference(&mut table, vec![c.name.clone()], fk)?
                                    }
                                    ColumnOption::Identity(_) => c.extra = "identity".into(),
                                    ColumnOption::DialectSpecific(ref ts)
                                        if ts.iter().any(|v| {
                                            matches!(
                                                v.to_string().to_ascii_uppercase().as_str(),
                                                "AUTO_INCREMENT" | "AUTOINCREMENT"
                                            )
                                        }) =>
                                    {
                                        c.extra = "auto_increment".into()
                                    }
                                    _ => model.warnings.push(tf!(
                                        "{}.{} 有未映射的列属性",
                                        "{}.{} has column attributes that were not mapped",
                                        table.name,
                                        c.name
                                    )),
                                }
                            }
                            table.columns.push(c);
                        }
                        for item in t.constraints {
                            constraint(&mut table, item, &mut model.warnings)?
                        }
                        model.entities.push(Entity::from_schema(table));
                    }
                    Statement::CreateIndex(_) | Statement::AlterTable(_) => deferred.push(stmt),
                    _ => ignored += 1,
                }
            }
        }
        for item in deferred {
            match item {
                Statement::CreateIndex(ix) if ix.predicate.is_none() => {
                    let table_name = short(&ix.table_name)?;
                    if let Some(t) = model
                        .entities
                        .iter_mut()
                        .find(|e| e.table.name == table_name)
                    {
                        index(
                            &mut t.table,
                            ix.name.as_ref().map(short).transpose()?,
                            fields(&ix.columns)?,
                            ix.unique,
                        );
                    } else {
                        ignored += 1
                    }
                }
                Statement::AlterTable(alter) => {
                    let name = short(&alter.name)?;
                    if let Some(t) = model.entities.iter_mut().find(|e| e.table.name == name) {
                        for operation in alter.operations {
                            if let AlterTableOperation::AddConstraint { constraint: c, .. } =
                                operation
                            {
                                constraint(&mut t.table, c, &mut model.warnings)?;
                            } else {
                                ignored += 1
                            }
                        }
                    } else {
                        ignored += 1
                    }
                }
                _ => ignored += 1,
            }
        }
        if ignored > 0 {
            model.warnings.push(tf!(
                "跳过 {ignored} 条数据操作、视图或不支持的语句，未执行文件中的 SQL",
                "{ignored} data operations, views or unsupported statements were skipped. The SQL \
                 in the file was not run"
            ))
        }
        ensure!(
            !model.entities.is_empty(),
            tr("未解析到带字段的 CREATE TABLE 定义")
        );
        let keys = model
            .entities
            .iter()
            .map(|e| {
                (
                    &e.table.name,
                    e.table
                        .columns
                        .iter()
                        .filter(|c| c.primary_key)
                        .map(|c| c.name.clone())
                        .collect::<Vec<_>>(),
                )
            })
            .map(|(n, k)| (n.clone(), k))
            .collect::<BTreeMap<_, _>>();
        for e in &mut model.entities {
            let mut parts = BTreeMap::new();
            for fk in &mut e.table.foreign_keys {
                if fk.referenced_column.is_empty() {
                    let part = parts.entry(fk.name.clone()).or_insert(0);
                    fk.referenced_column = keys
                        .get(&fk.referenced_table)
                        .and_then(|v| v.get(*part))
                        .context(tr("省略了引用字段，且未找到对应主键"))?
                        .clone();
                    *part += 1;
                }
            }
        }
        model.validate()?;
        model.layout();
        Ok(model)
    }
}

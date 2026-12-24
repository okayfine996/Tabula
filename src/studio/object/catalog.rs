use super::*;
use crate::i18n::{tf, tr};

/// The namespace as text, or the expression for the current one.
pub(crate) fn schema_or(db: &Source, current: &str) -> String {
    if db.namespace.is_empty() {
        current.to_owned()
    } else {
        text_literal(&db.kind, &db.namespace)
    }
}

/// The table definition that contains an index.
pub(crate) async fn owner_definition(db: &Source, table: &str) -> Result<String> {
    let definition = db.schema(table).await?.ddl;
    ensure!(!definition.is_empty(), tr("请在表结构中查看索引"));
    Ok(tf!(
        "-- 索引所属表的定义\n{definition}",
        "-- Definition of the table that owns the index\n{definition}"
    ))
}

pub async fn list(db: &Source, kind: Kind) -> Result<Vec<Object>> {
    ensure!(
        Kind::available(&db.kind).contains(&kind),
        tr("不支持的对象类型")
    );
    if let Some(sql) = objects(&db.kind)?.list(db, kind) {
        let rows = db.rows(&sql).await?;
        return Ok(rows
            .rows
            .iter()
            .map(|row| Object {
                kind,
                name: field(row, 0),
                parent: field(row, 1),
                schema: field(row, 2),
                arguments: field(row, 3),
                description: field(row, 4),
                definition: field(row, 5),
            })
            .collect());
    }
    let names = match kind {
        Kind::Table => db.driver.list_tables(&db.namespace).await?,
        Kind::View => db.driver.list_views(&db.namespace).await?,
        Kind::Database => db.driver.list_databases().await?,
        Kind::Schema => db.driver.list_schemas().await?,
        _ => bail!(tr("当前数据库不支持浏览这类对象")),
    };
    Ok(names
        .into_iter()
        .map(|name| Object {
            kind,
            name,
            parent: String::new(),
            schema: String::new(),
            arguments: String::new(),
            description: String::new(),
            definition: String::new(),
        })
        .collect())
}

impl Object {
    pub async fn definition(&self, db: &Source) -> Result<String> {
        let code = match self.kind {
            Kind::Table => db.schema(&self.name).await?.ddl,
            Kind::View => db.driver.describe_view(&db.namespace, &self.name).await?,
            kind => match objects(&db.kind)?.definition(db, self).await? {
                Some(code) => code,
                None if matches!(kind, Kind::Schema | Kind::Database) => {
                    let (keyword, name) = (kind.keyword(), self.target(db));
                    tf!(
                        "-- 基础创建语句，不包含权限及自定义选项\nCREATE {keyword} {name}",
                        "-- Basic create statement without permissions and custom options\nCREATE \
                         {keyword} {name}"
                    )
                }
                None => self.definition.clone(),
            },
        };
        let code = code.trim_end();
        ensure!(
            !code.trim().is_empty(),
            tr("服务器没有返回定义，可能需要查看定义的权限")
        );
        // A script that ends with a slash has its own terminator.
        if code.ends_with("\n/") {
            return Ok(code.trim_start().to_owned());
        }
        Ok(format!("{};", code.trim_end_matches(';')))
    }
}

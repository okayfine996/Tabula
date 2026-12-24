//! Direct grants from the Oracle data dictionary. The `DBA_` views are required: the `ALL_` views
//! leave out grants between other accounts, which would look like missing privileges here.
use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};

use super::{MAX_ROWS, Matrix, Object, Principal, Scope, Source, Target};
use crate::{db::quote_identifier, i18n::tr, studio::text_literal};

async fn rows(db: &Source, sql: &str) -> Result<Vec<Vec<String>>> {
    let set = db.rows(sql).await.context(tr(
        "读取授权需要 DBA_USERS、DBA_TAB_PRIVS 等管理视图的查询权限"
    ))?;
    ensure!(set.rows.len() <= MAX_ROWS, tr("直接授权记录超过 50,000 条"));
    Ok(set
        .rows
        .iter()
        .map(|row| row.iter().map(|value| value.display()).collect())
        .collect())
}

pub(super) async fn read(db: &Source, user: Principal, scope: Scope) -> Result<Matrix> {
    let name = text_literal(&db.kind, &user.name);
    let identity = if user.category == "角色" {
        format!("SELECT '0' FROM SYS.DBA_ROLES WHERE ROLE = {name}")
    } else {
        format!("SELECT TO_CHAR(USER_ID) FROM SYS.DBA_USERS WHERE USERNAME = {name}")
    };
    let found = rows(db, &identity).await?;
    let id = found
        .first()
        .and_then(|row| row.first())
        .context(tr("目标账户已不存在"))?;
    let principal_id = Some(id.parse().context(tr("账户编号异常"))?);
    let owner = if db.namespace.is_empty() {
        "SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')".to_owned()
    } else {
        text_literal(&db.kind, &db.namespace)
    };
    let objects = match &scope {
        Scope::System => vec![system(db, &name).await?],
        Scope::Columns(table) => columns(db, &name, &owner, table).await?,
        Scope::Tables => named(db, &name, &owner, "'TABLE', 'VIEW'").await?,
        Scope::Sequences => named(db, &name, &owner, "'SEQUENCE'").await?,
        Scope::Functions => named(db, &name, &owner, "'FUNCTION'").await?,
        Scope::Procedures => named(db, &name, &owner, "'PROCEDURE', 'PACKAGE'").await?,
        Scope::Schema | Scope::Database => anyhow::bail!(tr("不支持当前授权范围")),
    };
    Ok(Matrix {
        user,
        scope,
        objects,
        view_only: false,
        principal_id,
    })
}

async fn system(db: &Source, grantee: &str) -> Result<Object> {
    let mut object = Object::new(tr("系统权限").into(), Target::plain(String::new()));
    let sql =
        format!("SELECT PRIVILEGE, ADMIN_OPTION FROM SYS.DBA_SYS_PRIVS WHERE GRANTEE = {grantee}");
    for row in rows(db, &sql).await? {
        if let [right, admin] = row.as_slice() {
            object.insert(right, admin == "YES")?;
        }
    }
    Ok(object)
}

/// Tables, views, sequences and program units share one namespace within a schema, so the name
/// alone connects a grant to its object.
async fn named(db: &Source, grantee: &str, owner: &str, types: &str) -> Result<Vec<Object>> {
    let sql = format!(
        "SELECT o.OBJECT_NAME, TO_CHAR(o.OBJECT_ID), p.PRIVILEGE, p.GRANTABLE FROM \
         SYS.DBA_OBJECTS o LEFT JOIN SYS.DBA_TAB_PRIVS p ON p.OWNER = o.OWNER AND p.TABLE_NAME = \
         o.OBJECT_NAME AND p.GRANTEE = {grantee} WHERE o.OWNER = {owner} AND o.OBJECT_TYPE IN \
         ({types}) AND o.GENERATED = 'N' AND o.SECONDARY = 'N' AND o.OBJECT_NAME NOT LIKE 'BIN$%' \
         ORDER BY 1"
    );
    let mut objects = BTreeMap::new();
    for row in rows(db, &sql).await? {
        let [name, id, right, grantable] = row.as_slice() else {
            continue;
        };
        if !objects.contains_key(name) {
            let mut target = Target::plain(db.object(name));
            target.oid = Some(id.parse().context(tr("对象编号异常"))?);
            objects.insert(name.clone(), Object::new(name.clone(), target));
        }
        if let Some(object) = objects.get_mut(name)
            && !right.is_empty()
            && right != "NULL"
        {
            object.insert(right, grantable == "YES")?;
        }
    }
    Ok(objects.into_values().collect())
}

async fn columns(db: &Source, grantee: &str, owner: &str, table: &str) -> Result<Vec<Object>> {
    let name = text_literal(&db.kind, table);
    let sql = format!(
        "SELECT c.COLUMN_NAME, p.PRIVILEGE, p.GRANTABLE FROM SYS.DBA_TAB_COLUMNS c LEFT JOIN \
         SYS.DBA_COL_PRIVS p ON p.OWNER = c.OWNER AND p.TABLE_NAME = c.TABLE_NAME AND \
         p.COLUMN_NAME = c.COLUMN_NAME AND p.GRANTEE = {grantee} WHERE c.OWNER = {owner} AND \
         c.TABLE_NAME = {name} ORDER BY c.COLUMN_ID"
    );
    let mut objects: Vec<Object> = vec![];
    for row in rows(db, &sql).await? {
        let [column, right, grantable] = row.as_slice() else {
            continue;
        };
        if objects.last().is_none_or(|object| object.name != *column) {
            let mut target = Target::plain(db.object(table));
            target.column = Some(quote_identifier(&db.kind, column));
            objects.push(Object::new(column.clone(), target));
        }
        if let Some(object) = objects.last_mut()
            && !right.is_empty()
            && right != "NULL"
        {
            object.insert(right, grantable == "YES")?;
        }
    }
    Ok(objects)
}

//! MySQL and MariaDB share table and column GRANT OPTION. Read the separate
//! grant flag even for an object with no currently granted ordinary rights.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use sqlx::{MySqlPool, query_as, query_scalar};

use super::{MAX_ROWS, Matrix, Object, Principal, Scope, Source, Target};
use crate::{db::quote_identifier, i18n::tr};

type Entry = (String, Option<String>, i64);

pub(super) async fn read(
    pool: &MySqlPool,
    db: &Source,
    user: Principal,
    scope: Scope,
) -> Result<Matrix> {
    ensure!(!db.namespace.is_empty(), tr("请先选择数据库"));
    let view_only = user.category == "当前用户";
    if !view_only {
        let present: Option<i64> = query_scalar(
            "SELECT CAST(1 AS SIGNED) FROM mysql.user WHERE BINARY User=BINARY ? AND BINARY \
             Host=BINARY ? LIMIT 1",
        )
        .bind(&user.name)
        .bind(&user.host)
        .fetch_optional(pool)
        .await
        .context(tr("无法重新核对账户身份"))?;
        ensure!(present.is_some(), tr("目标账户已不存在"));
    }
    let objects = match &scope {
        Scope::Tables => table_rights(db, pool, &user, None, view_only).await?,
        Scope::Columns(table) => table_rights(db, pool, &user, Some(table), view_only).await?,
        Scope::Database => vec![database_rights(db, pool, &user, view_only).await?],
        Scope::Procedures | Scope::Functions => {
            ensure!(!view_only, tr("查看例程权限需要读取 mysql.procs_priv"));
            routine_rights(db, pool, &user, &scope).await?
        }
        _ => bail!(tr("不支持当前授权范围")),
    };
    Ok(Matrix {
        user,
        scope,
        objects,
        view_only,
        principal_id: None,
    })
}

async fn table_rights(
    db: &Source,
    pool: &MySqlPool,
    user: &Principal,
    table: Option<&str>,
    view_only: bool,
) -> Result<Vec<Object>> {
    let options: BTreeSet<String> = if view_only {
        BTreeSet::new()
    } else {
        let rows: Vec<String> = query_scalar(
            "SELECT CAST(Table_name AS CHAR CHARACTER SET utf8mb4) FROM mysql.tables_priv
             WHERE BINARY User=BINARY ? AND BINARY Host=BINARY ? AND BINARY Db=BINARY ?
               AND FIND_IN_SET('Grant',Table_priv)>0 LIMIT 50001",
        )
        .bind(&user.name)
        .bind(&user.host)
        .bind(&db.namespace)
        .fetch_all(pool)
        .await
        .context(tr("无法核对 mysql.tables_priv 的转授设置"))?;
        ensure!(rows.len() <= MAX_ROWS, tr("表授权记录超过 50,000 条"));
        rows.into_iter().collect()
    };
    let rows: Vec<Entry> = if let Some(table) = table {
        query_as(
            "SELECT CAST(c.COLUMN_NAME AS CHAR CHARACTER SET utf8mb4), CAST(p.PRIVILEGE_TYPE AS \
             CHAR CHARACTER SET utf8mb4),
                CAST(COALESCE(p.IS_GRANTABLE,'NO')='YES' AS SIGNED)
             FROM information_schema.columns c LEFT JOIN information_schema.column_privileges p
                ON BINARY p.TABLE_SCHEMA=BINARY c.TABLE_SCHEMA AND BINARY p.TABLE_NAME=BINARY \
             c.TABLE_NAME
                AND BINARY p.COLUMN_NAME=BINARY c.COLUMN_NAME AND BINARY p.GRANTEE=BINARY \
             CONCAT(QUOTE(?),'@',QUOTE(?))
             WHERE BINARY c.TABLE_SCHEMA=BINARY ? AND BINARY c.TABLE_NAME=BINARY ? ORDER BY \
             c.ORDINAL_POSITION LIMIT 50001",
        )
        .bind(&user.name)
        .bind(&user.host)
        .bind(&db.namespace)
        .bind(table)
        .fetch_all(pool)
        .await?
    } else {
        query_as(
            "SELECT CAST(t.TABLE_NAME AS CHAR CHARACTER SET utf8mb4), CAST(p.PRIVILEGE_TYPE AS \
             CHAR CHARACTER SET utf8mb4),
                 CAST(COALESCE(p.IS_GRANTABLE,'NO')='YES' AS SIGNED)
             FROM information_schema.tables t LEFT JOIN information_schema.table_privileges p
                ON BINARY p.TABLE_SCHEMA=BINARY t.TABLE_SCHEMA AND BINARY p.TABLE_NAME=BINARY \
             t.TABLE_NAME
                AND BINARY p.GRANTEE=BINARY CONCAT(QUOTE(?),'@',QUOTE(?))
             WHERE BINARY t.TABLE_SCHEMA=BINARY ? ORDER BY t.TABLE_NAME LIMIT 50001",
        )
        .bind(&user.name)
        .bind(&user.host)
        .bind(&db.namespace)
        .fetch_all(pool)
        .await?
    };
    ensure!(rows.len() <= MAX_ROWS, tr("直接授权记录超过 50,000 条"));
    let mut objects = BTreeMap::new();
    for (name, right, grantable) in rows {
        ensure!(name.len() <= 1024, tr("对象名称过长"));
        let object = objects.entry(name.clone()).or_insert_with(|| {
            let source = table.unwrap_or(&name);
            let mut target = Target::plain(db.object(source));
            target.column = table.map(|_| quote_identifier(&db.kind, &name));
            let shared = options.contains(source);
            let mut object = Object::new(name, target);
            object.shared_option = shared;
            object
        });
        if let Some(right) = right {
            object.shared_option |= grantable != 0;
            object.insert(&right, grantable != 0)?;
        }
    }
    Ok(objects.into_values().collect())
}

async fn routine_rights(
    db: &Source,
    pool: &MySqlPool,
    user: &Principal,
    scope: &Scope,
) -> Result<Vec<Object>> {
    let kind = if *scope == Scope::Functions {
        "FUNCTION"
    } else {
        "PROCEDURE"
    };
    let rows: Vec<(String, String)> = query_as(
        "SELECT CAST(r.ROUTINE_NAME AS CHAR CHARACTER SET utf8mb4), CAST(COALESCE(p.Proc_priv,'') \
         AS CHAR CHARACTER SET utf8mb4)
         FROM information_schema.routines r LEFT JOIN mysql.procs_priv p ON BINARY p.Db=BINARY \
         r.ROUTINE_SCHEMA
           AND LOWER(CONVERT(p.Routine_name USING utf8mb4))=LOWER(CONVERT(r.ROUTINE_NAME USING \
         utf8mb4))
           AND BINARY p.Routine_type=BINARY r.ROUTINE_TYPE AND BINARY p.User=BINARY ? AND BINARY \
         p.Host=BINARY ?
         WHERE BINARY r.ROUTINE_SCHEMA=BINARY ? AND r.ROUTINE_TYPE=? ORDER BY r.ROUTINE_NAME LIMIT \
         50001",
    )
    .bind(&user.name)
    .bind(&user.host)
    .bind(&db.namespace)
    .bind(kind)
    .fetch_all(pool)
    .await
    .context(tr("无法核对 mysql.procs_priv 例程授权"))?;
    ensure!(rows.len() <= MAX_ROWS, tr("例程授权记录超过 50,000 条"));
    let mut objects = Vec::with_capacity(rows.len());
    for (name, grants) in rows {
        ensure!(
            name.len() <= 1024 && grants.len() <= 1024,
            tr("例程名称或权限过长")
        );
        let target = Target::plain(format!("{kind} {}", db.object(&name)));
        let mut object = Object::new(name, target);
        let shared = grants.split(',').any(|g| g.eq_ignore_ascii_case("Grant"));
        object.shared_option = shared;
        for privilege in grants
            .split(',')
            .filter(|g| !g.is_empty() && !g.eq_ignore_ascii_case("Grant"))
        {
            object.insert(privilege, shared)?;
        }
        objects.push(object);
    }
    Ok(objects)
}

// Database grants use patterns unless partial_revokes turns them into literal
// names. Identifier quoting alone does not escape '%' and '_'.
fn exact_database(name: &str, literal: bool) -> Result<String> {
    ensure!(
        !name.is_empty() && name.len() <= 256 && !name.contains('\\'),
        tr("无法精确匹配该数据库名称")
    );
    Ok(if literal {
        name.to_owned()
    } else {
        name.replace('_', "\\_").replace('%', "\\%")
    })
}

async fn database_rights(
    db: &Source,
    pool: &MySqlPool,
    user: &Principal,
    view_only: bool,
) -> Result<Object> {
    let mode: Option<(String, String)> = query_as("SHOW GLOBAL VARIABLES LIKE 'partial_revokes'")
        .fetch_optional(pool)
        .await?;
    let literal = mode.is_some_and(|(_, v)| v.eq_ignore_ascii_case("ON"));
    let name = exact_database(&db.namespace, literal)?;
    let on = format!("{}.*", quote_identifier(&db.kind, &name));
    let mut object = Object::new(db.namespace.clone(), Target::plain(on));
    if !view_only {
        let grant: Option<i64> = query_scalar(
            "SELECT CAST(Grant_priv='Y' AS SIGNED) FROM mysql.db WHERE BINARY User=BINARY ?
             AND BINARY Host=BINARY ? AND BINARY Db=BINARY ? LIMIT 1",
        )
        .bind(&user.name)
        .bind(&user.host)
        .bind(&name)
        .fetch_optional(pool)
        .await
        .context(tr("无法核对 mysql.db 转授设置"))?;
        object.shared_option = grant == Some(1);
    }
    let rows: Vec<(String, i64)> = query_as(
        "SELECT CAST(PRIVILEGE_TYPE AS CHAR CHARACTER SET utf8mb4), CAST(IS_GRANTABLE='YES' AS \
         SIGNED)
         FROM information_schema.schema_privileges WHERE BINARY GRANTEE=BINARY \
         CONCAT(QUOTE(?),'@',QUOTE(?))
         AND BINARY TABLE_SCHEMA=BINARY ? LIMIT 129",
    )
    .bind(&user.name)
    .bind(&user.host)
    .bind(&name)
    .fetch_all(pool)
    .await?;
    ensure!(rows.len() <= 128, tr("库级授权记录过多"));
    for (right, grantable) in rows {
        object.shared_option |= grantable != 0;
        object.insert(&right, grantable != 0)?;
    }
    Ok(object)
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::exact_database;

    #[test]
    fn test_should_use_exact_database_names_with_and_without_partial_revokes() -> Result<()> {
        assert_eq!(exact_database("qa_50%", false)?, r"qa\_50\%");
        assert_eq!(exact_database("qa_50%", true)?, "qa_50%");
        assert!(exact_database(r"a\b", false).is_err());
        Ok(())
    }
}

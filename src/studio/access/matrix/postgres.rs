//! Read only explicit ACL items. Multiple grantors can cover the same
//! privilege, and overloaded routines have distinct ordered argument lists.
use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use sqlx::{PgPool, query_as};

use super::{MAX_ROWS, Matrix, Object, Principal, Scope, Source, Target};
use crate::{db::quote_identifier, i18n::tr};

type Entry = (i64, String, Option<String>, bool);

pub(super) async fn read(
    pool: &PgPool,
    db: &Source,
    user: Principal,
    scope: Scope,
) -> Result<Matrix> {
    let (uid, ns): (i64, String) = query_as(
        "SELECT oid::bigint,COALESCE(NULLIF($2,''),pg_catalog.current_schema()::text,'') FROM \
         pg_catalog.pg_roles WHERE rolname::text=$1",
    )
    .bind(&user.name)
    .bind(&db.namespace)
    .fetch_optional(pool)
    .await?
    .context(tr("账户已经不存在"))?;
    ensure!(
        !ns.is_empty() || scope == Scope::Database,
        tr("请先选择模式")
    );
    // An object has no stored list until its first grant. The owner then holds the default
    // privileges.
    let objects = if matches!(scope, Scope::Functions | Scope::Procedures) {
        routines(pool, db, &ns, uid, &scope).await?
    } else {
        let rows: Vec<Entry> = match &scope {
            Scope::Schema => {
                query_as(
                    "SELECT n.oid::bigint,n.nspname::text,p.privilege_type,COALESCE(p.\
                     is_grantable,false)
                 FROM pg_catalog.pg_namespace n LEFT JOIN LATERAL \
                     pg_catalog.aclexplode(COALESCE(n.nspacl,pg_catalog.acldefault('n',n.\
                     nspowner))) p ON p.grantee::bigint=$1
                 WHERE n.nspname::text=$2 LIMIT 50001",
                )
                .bind(uid)
                .bind(&ns)
                .fetch_all(pool)
                .await?
            }
            Scope::Database => {
                query_as(
                    "SELECT d.oid::bigint,d.datname::text,p.privilege_type,COALESCE(p.\
                     is_grantable,false)
                 FROM pg_catalog.pg_database d LEFT JOIN LATERAL \
                     pg_catalog.aclexplode(COALESCE(d.datacl,pg_catalog.acldefault('d',d.\
                     datdba))) p ON p.grantee::bigint=$1
                 WHERE d.datname=pg_catalog.current_database() LIMIT 50001",
                )
                .bind(uid)
                .fetch_all(pool)
                .await?
            }
            Scope::Columns(table) => {
                query_as(
                    "SELECT c.oid::bigint*65536+a.attnum::bigint,a.attname::text,p.privilege_type,\
                     COALESCE(p.is_grantable,false)
                 FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
                 JOIN pg_catalog.pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 AND NOT \
                     a.attisdropped
                 LEFT JOIN LATERAL pg_catalog.aclexplode(a.attacl) p ON p.grantee::bigint=$1
                 WHERE n.nspname::text=$2 AND c.relname::text=$3 AND c.relkind IN \
                     ('r','v','m','f','p') LIMIT 50001",
                )
                .bind(uid)
                .bind(&ns)
                .bind(table)
                .fetch_all(pool)
                .await?
            }
            _ => {
                query_as(
                    "SELECT c.oid::bigint,c.relname::text,p.privilege_type,COALESCE(p.\
                     is_grantable,false)
                 FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
                 LEFT JOIN LATERAL \
                     pg_catalog.aclexplode(COALESCE(c.relacl,pg_catalog.acldefault(CASE WHEN \
                     c.relkind='S' THEN 's'::\"char\" ELSE 'r'::\"char\" END,c.relowner))) p ON \
                     p.grantee::bigint=$1
                 WHERE n.nspname::text=$2 AND (CASE WHEN $3 THEN c.relkind='S' ELSE c.relkind IN \
                     ('r','v','m','f','p') END)
                 ORDER BY c.relname LIMIT 50001",
                )
                .bind(uid)
                .bind(&ns)
                .bind(scope == Scope::Sequences)
                .fetch_all(pool)
                .await?
            }
        };
        objects(db, &ns, &scope, rows)?
    };
    Ok(Matrix {
        user,
        scope,
        objects,
        principal_id: Some(uid),
        view_only: false,
    })
}

fn objects(db: &Source, namespace: &str, scope: &Scope, rows: Vec<Entry>) -> Result<Vec<Object>> {
    ensure!(rows.len() <= MAX_ROWS, tr("直接授权记录超过 50,000 条"));
    let quote = |s: &str| quote_identifier(&db.kind, s);
    let schema = quote(namespace);
    let mut objects = BTreeMap::new();
    for (id, name, right, grantable) in rows {
        ensure!(name.len() <= 1024, tr("对象名称过长"));
        let object = objects.entry(name.clone()).or_insert_with(|| {
            let on = match scope {
                Scope::Schema => format!("SCHEMA {schema}"),
                Scope::Database => format!("DATABASE {}", quote(&name)),
                Scope::Sequences => format!("SEQUENCE {schema}.{}", quote(&name)),
                Scope::Columns(table) => format!("TABLE {schema}.{}", quote(table)),
                _ => format!("TABLE {schema}.{}", quote(&name)),
            };
            let column = matches!(scope, Scope::Columns(_)).then(|| quote(&name));
            Object::new(
                name,
                Target {
                    on,
                    column,
                    oid: Some(id),
                },
            )
        });
        if let Some(right) = right {
            object.insert(&right, grantable)?;
        }
    }
    Ok(objects.into_values().collect())
}

type Routine = (i64, String, Option<String>, bool, Vec<String>, Vec<String>);

async fn routines(
    pool: &PgPool,
    db: &Source,
    ns: &str,
    uid: i64,
    scope: &Scope,
) -> Result<Vec<Object>> {
    let (kind, keyword) = if *scope == Scope::Procedures {
        ("p", "PROCEDURE")
    } else {
        ("f", "FUNCTION")
    };
    let rows: Vec<Routine> = query_as(
        "SELECT p.oid::bigint,p.proname::text,g.privilege_type,COALESCE(g.is_grantable,false),
             ARRAY(SELECT s.nspname::text FROM pg_catalog.unnest(p.proargtypes::oid[]) WITH \
         ORDINALITY a(id,ord)
                   JOIN pg_catalog.pg_type t ON t.oid=a.id JOIN pg_catalog.pg_namespace s ON \
         s.oid=t.typnamespace ORDER BY a.ord),
             ARRAY(SELECT t.typname::text FROM pg_catalog.unnest(p.proargtypes::oid[]) WITH \
         ORDINALITY a(id,ord)
                   JOIN pg_catalog.pg_type t ON t.oid=a.id ORDER BY a.ord)
         FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid=p.pronamespace
         LEFT JOIN LATERAL \
         pg_catalog.aclexplode(COALESCE(p.proacl,pg_catalog.acldefault('f',p.proowner))) g ON \
         g.grantee::bigint=$1
         WHERE n.nspname::text=$2 AND p.prokind::text=$3 ORDER BY p.proname,p.oid LIMIT 10001",
    )
    .bind(uid)
    .bind(ns)
    .bind(kind)
    .fetch_all(pool)
    .await?;
    ensure!(rows.len() <= 10_000, tr("例程授权记录超过 10,000 条"));
    let quote = |s: &str| quote_identifier(&db.kind, s);
    let mut objects = BTreeMap::new();
    for (id, name, right, grantable, schemas, types) in rows {
        ensure!(
            schemas.len() == types.len() && types.len() <= 100,
            tr("无法还原例程参数类型")
        );
        ensure!(
            name.len() <= 1024 && types.iter().chain(&schemas).all(|s| s.len() <= 1024),
            tr("例程名称或类型名称过长")
        );
        let object = objects.entry((name.clone(), id)).or_insert_with(|| {
            let signature = schemas
                .iter()
                .zip(&types)
                .map(|(schema, ty)| format!("{}.{}", quote(schema), quote(ty)))
                .collect::<Vec<_>>()
                .join(", ");
            let label = schemas
                .iter()
                .zip(&types)
                .map(|(schema, ty)| {
                    if schema == "pg_catalog" {
                        ty.clone()
                    } else {
                        format!("{schema}.{ty}")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            let on = format!("{keyword} {}.{}({signature})", quote(ns), quote(&name));
            Object::new(
                format!("{name}({label})"),
                Target {
                    on,
                    column: None,
                    oid: Some(id),
                },
            )
        });
        if let Some(right) = right {
            object.insert(&right, grantable)?;
        }
    }
    Ok(objects.into_values().collect())
}

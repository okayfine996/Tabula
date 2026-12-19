//! Server principals, direct grants and administration drafts. Passwords
//! are never selected from system tables nor embedded in generated SQL.
use std::{collections::BTreeSet, time::Instant};

use anyhow::{Context, Result, bail, ensure};

use super::{Source, monitor::Report, text_literal};
use crate::{config::connection::DatabaseKind as Db, db::quote_identifier as quote};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal {
    pub name: String,
    pub host: String,
    pub category: String,
    pub detail: String,
}
impl Principal {
    pub fn label(&self) -> String {
        if !self.host.is_empty() {
            format!("{}@{}", self.name, self.host)
        } else {
            self.name.clone()
        }
    }
    fn identity(&self, db: &Db) -> String {
        if *db == Db::Mysql && self.category != "角色" {
            format!("{}@{}", quote(db, &self.name), quote(db, &self.host))
        } else {
            quote(db, &self.name)
        }
    }
    pub async fn grants(&self, db: &Source) -> Result<Report> {
        let kind = &db.kind;
        let name = self.identity(kind);
        let lit = text_literal(kind, &self.name);
        let sql = match kind {
            Db::Postgres => format!(
                "SELECT '表' AS scope,table_schema::text || '.' || table_name::text AS \
                 object_name, privilege_type::text AS permission, is_grantable::text AS grantable \
                 FROM information_schema.table_privileges WHERE grantee={lit}
UNION ALL SELECT '成员',parent.rolname::text,'MEMBER',m.admin_option::text FROM \
                 pg_catalog.pg_auth_members m JOIN pg_catalog.pg_roles parent ON \
                 m.roleid=parent.oid JOIN pg_catalog.pg_roles child ON m.member=child.oid WHERE \
                 child.rolname={lit}
UNION ALL SELECT '例程',routine_schema::text || '.' || routine_name::text, \
                 privilege_type::text,is_grantable::text FROM \
                 information_schema.routine_privileges WHERE grantee={lit} ORDER BY 1,2,3 LIMIT \
                 3000"
            ),
            Db::Mysql => format!("SHOW GRANTS FOR {name}"),
            Db::SqlServer => format!(
                "SELECT p.class_desc AS scope, COALESCE(OBJECT_NAME(p.major_id), DB_NAME()) AS \
                 object_name, p.permission_name AS permission,p.state_desc AS state FROM \
                 sys.database_permissions p JOIN sys.database_principals u ON \
                 p.grantee_principal_id=u.principal_id WHERE u.name={lit} UNION ALL SELECT \
                 'ROLE',r.name,'MEMBER','GRANT' FROM sys.database_role_members m JOIN \
                 sys.database_principals r ON m.role_principal_id=r.principal_id JOIN \
                 sys.database_principals u ON m.member_principal_id=u.principal_id WHERE \
                 u.name={lit} ORDER BY 1,2,3"
            ),
            Db::Clickhouse => format!("SHOW GRANTS FOR {name}"),
            _ => bail!("当前数据库不支持用户管理"),
        };
        let start = Instant::now();
        let mut report = Report::from_set(db.rows(&sql).await?, start);
        // Older servers may include an authentication clause on SHOW GRANTS.
        if kind == &Db::Mysql {
            for row in &mut report.rows {
                for grant in row {
                    let upper = grant.to_ascii_uppercase();
                    if let Some(n) = upper.find(" IDENTIFIED ") {
                        grant.truncate(n);
                        grant.push_str("  （已隐藏认证信息）")
                    }
                }
            }
        }
        Ok(report)
    }
}

pub struct Principals {
    pub entries: Vec<Principal>,
    pub limited: bool,
}
pub async fn list(db: &Source) -> Result<Principals> {
    let query = match db.kind {
        Db::Postgres => {
            "SELECT rolname::text,'', CASE WHEN rolcanlogin THEN '用户' ELSE '角色' END, \
             concat_ws(' · ', CASE WHEN rolsuper THEN '超级用户' END, CASE WHEN rolcreatedb THEN \
             '建库' END,CASE WHEN rolcreaterole THEN '管理角色' END,CASE WHEN rolinherit THEN \
             '继承权限' END) FROM pg_catalog.pg_roles ORDER BY rolcanlogin DESC,rolname"
        }
        Db::Mysql
            if db
                .driver
                .ping()
                .await?
                .version
                .to_lowercase()
                .contains("mariadb") =>
        {
            "SELECT User,Host,IF(BINARY is_role=BINARY 'Y','角色','账户'),COALESCE(plugin,'') FROM \
             mysql.user ORDER BY User,Host"
        }
        Db::Mysql => {
            "SELECT User,Host,'账户',COALESCE(plugin,'') FROM mysql.user ORDER BY User,Host"
        }
        Db::SqlServer => {
            "SELECT name,'',CASE type WHEN 'R' THEN '角色' ELSE '用户' END,type_desc FROM \
             sys.database_principals WHERE type IN ('S','U','G','E','X','R') ORDER BY type,name"
        }
        Db::Clickhouse => {
            "SELECT name, '' AS host_name, '用户' AS category, storage FROM system.users UNION ALL \
             SELECT name, '', '角色', storage FROM system.roles"
        }
        _ => bail!("当前数据库不提供账户目录"),
    };
    let started = Instant::now();
    let rows = match db.rows(query).await {
        Err(_) if db.kind == Db::Mysql => {
            let r = Report::from_set(db.rows("SELECT CURRENT_USER()").await?, started);
            let (name, host) = r
                .rows
                .first()
                .and_then(|r| r.first())
                .and_then(|s| s.rsplit_once('@'))
                .context("未取得当前 MySQL 账户")?;
            return Ok(Principals {
                entries: vec![Principal {
                    name: name.to_owned(),
                    host: host.to_owned(),
                    category: "当前用户".into(),
                    detail: String::new(),
                }],
                limited: true,
            });
        }
        other => Report::from_set(other?, started).rows,
    };
    let entries = rows
        .into_iter()
        .map(|values| {
            let mut row = values.into_iter();
            Principal {
                name: row.next().unwrap_or_default(),
                host: row.next().unwrap_or_default(),
                category: row.next().unwrap_or_default(),
                detail: row.next().unwrap_or_default(),
            }
        })
        .collect();
    Ok(Principals {
        entries,
        limited: false,
    })
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Grants,
    Grant,
    Revoke,
    CreateRole,
    AddMember,
    RemoveMember,
    Lock,
    Unlock,
    Drop,
}
impl Action {
    pub fn available(db: &Db) -> Vec<Self> {
        use Action::*;
        let mut actions = vec![Grants, Grant, Revoke, CreateRole, AddMember, RemoveMember];
        if matches!(db, Db::Postgres | Db::Mysql) {
            actions.extend([Lock, Unlock]);
        }
        actions.push(Drop);
        actions
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Grants => "查看权限",
            Self::Grant => "授予表权限",
            Self::Revoke => "撤回表权限",
            Self::CreateRole => "创建角色",
            Self::AddMember => "加入角色",
            Self::RemoveMember => "退出角色",
            Self::Lock => "禁止登录",
            Self::Unlock => "允许登录",
            Self::Drop => "删除用户或角色",
        }
    }
}
pub fn rights(kind: &Db) -> &'static [&'static str] {
    match kind {
        Db::Postgres => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "TRUNCATE",
            "REFERENCES",
            "TRIGGER",
        ],
        Db::Mysql => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "REFERENCES",
            "INDEX",
            "ALTER",
            "TRIGGER",
            "SHOW VIEW",
        ],
        Db::SqlServer => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "REFERENCES",
            "ALTER",
            "VIEW DEFINITION",
        ],
        Db::Clickhouse => &["SELECT", "INSERT", "ALTER", "TRUNCATE", "OPTIMIZE"],
        _ => &[],
    }
}
pub fn sql(
    db: &Source,
    action: Action,
    account: Option<&Principal>,
    table: &str,
    selected: &BTreeSet<String>,
    role: &str,
) -> Result<String> {
    use Action::*;
    let k = &db.kind;
    ensure!(
        Action::available(k).contains(&action),
        "暂不支持此类权限变更"
    );
    let sql_role = || -> Result<String> {
        let name = role.trim();
        ensure!(
            !name.is_empty() && !name.chars().any(char::is_control),
            "输入角色名"
        );
        ensure!(
            *k != Db::Postgres || name.len() <= 63,
            "名称超过 PostgreSQL 的 63 字节限制"
        );
        Ok(quote(k, name))
    };
    if action == CreateRole {
        return Ok(format!("CREATE ROLE {};", sql_role()?));
    }
    let account = account.context("请在左侧选择账户")?;
    let target = account.identity(k);
    let grant = matches!(action, Grant | AddMember);
    let verb = if grant { "GRANT" } else { "REVOKE" };
    let prep = if grant { "TO" } else { "FROM" };
    let title = if account.category == "角色" {
        "ROLE"
    } else {
        "USER"
    };
    Ok(match action {
        Grant | Revoke => {
            ensure!(!table.is_empty(), "请选择数据表");
            let perms = rights(k)
                .iter()
                .copied()
                .filter(|p| selected.contains(*p))
                .collect::<Vec<_>>();
            ensure!(
                !perms.is_empty() && perms.len() == selected.len(),
                "请至少选择一项表权限"
            );
            let name = if *k == Db::Clickhouse && !db.namespace.is_empty() {
                format!("{}.{}", quote(k, &db.namespace), quote(k, table))
            } else {
                db.object(table)
            };
            let on = if *k == Db::SqlServer {
                format!("OBJECT::{name}")
            } else {
                name
            };
            format!(
                "{verb} {}\n    ON {on}\n    {prep} {target};",
                perms.join(", ")
            )
        }
        AddMember | RemoveMember => {
            let group = sql_role()?;
            ensure!(role.trim() != account.name, "角色不能包含自己");
            if *k == Db::SqlServer {
                format!(
                    "ALTER ROLE {group} {} MEMBER {target};",
                    if grant { "ADD" } else { "DROP" }
                )
            } else {
                format!("{verb} {group} {prep} {target};")
            }
        }
        Lock | Unlock => {
            let login = action == Unlock;
            if *k == Db::Postgres {
                format!(
                    "ALTER ROLE {target} {};",
                    if login { "LOGIN" } else { "NOLOGIN" }
                )
            } else {
                format!(
                    "ALTER USER {target} ACCOUNT {};",
                    if login { "UNLOCK" } else { "LOCK" }
                )
            }
        }
        Drop => {
            let word = if *k == Db::Postgres { "ROLE" } else { title };
            format!("DROP {word} {target};")
        }
        _ => bail!("请选择权限操作"),
    })
}

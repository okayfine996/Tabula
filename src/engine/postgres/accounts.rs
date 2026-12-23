//! Accounts and privileges of PostgreSQL.
use anyhow::Result;
use async_trait::async_trait;

use super::dialect::RULES;
use crate::{
    engine::{AccountRules, Accounts},
    studio::{
        Source,
        access::{Principal, Principals, matrix::Scope},
    },
};

pub(super) struct Directory;

static RIGHTS: AccountRules = AccountRules {
    rights: &[
        "SELECT",
        "INSERT",
        "UPDATE",
        "DELETE",
        "TRUNCATE",
        "REFERENCES",
        "TRIGGER",
    ],
    denies: false,
    locks: true,
    grant_option: true,
    database_note: None,
};

#[async_trait]
impl Accounts for Directory {
    fn rules(&self) -> &'static AccountRules {
        &RIGHTS
    }

    async fn list(&self, db: &Source) -> Result<Principals> {
        let sql = "SELECT rolname::text,'', CASE WHEN rolcanlogin THEN '用户' ELSE '角色' END, \
                   concat_ws(' · ', CASE WHEN rolsuper THEN '超级用户' END, CASE WHEN rolcreatedb \
                   THEN '建库' END,CASE WHEN rolcreaterole THEN '管理角色' END,CASE WHEN \
                   rolinherit THEN '继承权限' END) FROM pg_catalog.pg_roles ORDER BY rolcanlogin \
                   DESC,rolname";
        Ok(Principals::all(&db.rows(sql).await?))
    }

    fn identity(&self, account: &Principal) -> String {
        RULES.quote(&account.name)
    }

    fn grants(&self, _account: &str, literal: &str) -> String {
        format!(
            "SELECT '表' AS scope,table_schema::text || '.' || table_name::text AS object_name, \
             privilege_type::text AS permission, is_grantable::text AS grantable FROM \
             information_schema.table_privileges WHERE grantee={literal}
UNION ALL SELECT '成员',parent.rolname::text,'MEMBER',m.admin_option::text FROM \
             pg_catalog.pg_auth_members m JOIN pg_catalog.pg_roles parent ON m.roleid=parent.oid \
             JOIN pg_catalog.pg_roles child ON m.member=child.oid WHERE child.rolname={literal}
UNION ALL SELECT '例程',routine_schema::text || '.' || routine_name::text, \
             privilege_type::text,is_grantable::text FROM information_schema.routine_privileges \
             WHERE grantee={literal} ORDER BY 1,2,3 LIMIT 3000"
        )
    }

    fn lock(&self, account: &str, locked: bool) -> String {
        let login = if locked { "NOLOGIN" } else { "LOGIN" };
        format!("ALTER ROLE {account} {login};")
    }

    fn remove(&self, account: &str, _role: bool) -> String {
        format!("DROP ROLE {account};")
    }

    fn scopes(&self) -> &'static [Scope] {
        &[
            Scope::Tables,
            Scope::Database,
            Scope::Functions,
            Scope::Procedures,
            Scope::Schema,
            Scope::Sequences,
        ]
    }

    fn scope_rights(&self, scope: &Scope) -> &'static [&'static str] {
        match scope {
            Scope::Tables => RIGHTS.rights,
            Scope::Columns(_) => &["SELECT", "INSERT", "UPDATE", "REFERENCES"],
            Scope::Schema => &["USAGE", "CREATE"],
            Scope::Database => &["CONNECT", "CREATE", "TEMPORARY"],
            Scope::Sequences => &["USAGE", "SELECT", "UPDATE"],
            Scope::Functions | Scope::Procedures => &["EXECUTE"],
            Scope::System => &[],
        }
    }
}

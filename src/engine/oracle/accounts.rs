//! Accounts and privileges of Oracle.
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
        "ALTER",
        "REFERENCES",
        "INDEX",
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
        let sql = "SELECT USERNAME, '', '用户', ACCOUNT_STATUS FROM SYS.DBA_USERS UNION ALL \
                   SELECT ROLE, '', '角色', AUTHENTICATION_TYPE FROM SYS.DBA_ROLES ORDER BY 3 \
                   DESC, 1";
        if let Ok(set) = db.rows(sql).await {
            return Ok(Principals::all(&set));
        }
        // Without access to the administration views, the user names are still visible.
        let sql = "SELECT USERNAME, '', '用户', '' FROM SYS.ALL_USERS ORDER BY USERNAME";
        Ok(Principals {
            limited: true,
            ..Principals::all(&db.rows(sql).await?)
        })
    }

    fn identity(&self, account: &Principal) -> String {
        RULES.quote(&account.name)
    }

    fn grants(&self, _account: &str, literal: &str) -> String {
        format!(
            "SELECT '对象' AS scope, OWNER || '.' || TABLE_NAME AS object_name, PRIVILEGE AS \
             permission, GRANTABLE FROM SYS.DBA_TAB_PRIVS WHERE GRANTEE={literal}
UNION ALL SELECT '列', OWNER || '.' || TABLE_NAME || '.' || COLUMN_NAME, PRIVILEGE, GRANTABLE FROM \
             SYS.DBA_COL_PRIVS WHERE GRANTEE={literal}
UNION ALL SELECT '系统', NULL, PRIVILEGE, ADMIN_OPTION FROM SYS.DBA_SYS_PRIVS WHERE \
             GRANTEE={literal}
UNION ALL SELECT '成员', GRANTED_ROLE, 'MEMBER', ADMIN_OPTION FROM SYS.DBA_ROLE_PRIVS WHERE \
             GRANTEE={literal} ORDER BY 1, 2, 3"
        )
    }

    fn scopes(&self) -> &'static [Scope] {
        &[
            Scope::Tables,
            Scope::System,
            Scope::Functions,
            Scope::Procedures,
            Scope::Sequences,
        ]
    }

    fn scope_rights(&self, scope: &Scope) -> &'static [&'static str] {
        match scope {
            Scope::Tables => RIGHTS.rights,
            // No SELECT on single columns.
            Scope::Columns(_) => &["INSERT", "UPDATE", "REFERENCES"],
            Scope::System => &[
                "CREATE SESSION",
                "CREATE TABLE",
                "CREATE VIEW",
                "CREATE SEQUENCE",
                "CREATE PROCEDURE",
                "CREATE TRIGGER",
                "CREATE TYPE",
                "CREATE SYNONYM",
                "CREATE MATERIALIZED VIEW",
                "CREATE JOB",
                "UNLIMITED TABLESPACE",
                "DEBUG CONNECT SESSION",
            ],
            Scope::Sequences => &["SELECT", "ALTER"],
            Scope::Functions | Scope::Procedures => &["EXECUTE", "DEBUG"],
            Scope::Schema | Scope::Database => &[],
        }
    }
}

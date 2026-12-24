//! Accounts and privileges of SQL Server.
use anyhow::Result;
use async_trait::async_trait;

use super::dialect::RULES;
use crate::{
    engine::{AccountRules, Accounts},
    studio::{
        Source,
        access::{Principal, Principals},
    },
};

pub(super) struct Directory;

static RIGHTS: AccountRules = AccountRules {
    rights: &[
        "SELECT",
        "INSERT",
        "UPDATE",
        "DELETE",
        "REFERENCES",
        "ALTER",
        "VIEW DEFINITION",
    ],
    denies: true,
    locks: false,
    grant_option: true,
    database_note: None,
};

#[async_trait]
impl Accounts for Directory {
    fn rules(&self) -> &'static AccountRules {
        &RIGHTS
    }

    async fn list(&self, db: &Source) -> Result<Principals> {
        let sql = "SELECT name,'',CASE type WHEN 'R' THEN '角色' ELSE '用户' END,type_desc FROM \
                   sys.database_principals WHERE type IN ('S','U','G','E','X','R') ORDER BY \
                   type,name";
        Ok(Principals::all(&db.rows(sql).await?))
    }

    fn identity(&self, account: &Principal) -> String {
        RULES.quote(&account.name)
    }

    fn grants(&self, _account: &str, literal: &str) -> String {
        format!(
            "SELECT p.class_desc AS scope, COALESCE(OBJECT_NAME(p.major_id), DB_NAME()) AS \
             object_name, p.permission_name AS permission,p.state_desc AS state FROM \
             sys.database_permissions p JOIN sys.database_principals u ON \
             p.grantee_principal_id=u.principal_id WHERE u.name={literal} UNION ALL SELECT \
             'ROLE',r.name,'MEMBER','GRANT' FROM sys.database_role_members m JOIN \
             sys.database_principals r ON m.role_principal_id=r.principal_id JOIN \
             sys.database_principals u ON m.member_principal_id=u.principal_id WHERE \
             u.name={literal} ORDER BY 1,2,3"
        )
    }

    fn table(&self, db: &Source, name: &str) -> String {
        format!("OBJECT::{}", db.object(name))
    }

    fn member(&self, role: &str, account: &str, add: bool) -> String {
        let verb = if add { "ADD" } else { "DROP" };
        format!("ALTER ROLE {role} {verb} MEMBER {account};")
    }
}

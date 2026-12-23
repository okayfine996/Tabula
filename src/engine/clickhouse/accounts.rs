//! Accounts and privileges of ClickHouse.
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
    rights: &["SELECT", "INSERT", "ALTER", "TRUNCATE", "OPTIMIZE"],
    denies: false,
    locks: false,
    grant_option: false,
    database_note: None,
};

#[async_trait]
impl Accounts for Directory {
    fn rules(&self) -> &'static AccountRules {
        &RIGHTS
    }

    async fn list(&self, db: &Source) -> Result<Principals> {
        let sql = "SELECT name, '' AS host_name, '用户' AS category, storage FROM system.users \
                   UNION ALL SELECT name, '', '角色', storage FROM system.roles";
        Ok(Principals::all(&db.rows(sql).await?))
    }

    fn identity(&self, account: &Principal) -> String {
        RULES.quote(&account.name)
    }

    fn grants(&self, account: &str, _literal: &str) -> String {
        format!("SHOW GRANTS FOR {account}")
    }

    fn table(&self, db: &Source, name: &str) -> String {
        if db.namespace.is_empty() {
            db.object(name)
        } else {
            format!("{}.{}", RULES.quote(&db.namespace), RULES.quote(name))
        }
    }
}

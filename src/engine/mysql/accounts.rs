//! Accounts and privileges of MySQL and MariaDB.
use anyhow::{Context, Result};
use async_trait::async_trait;

use super::dialect::RULES;
use crate::{
    engine::{AccountRules, Accounts},
    i18n::tr,
    studio::{
        Source,
        access::{Principal, Principals, matrix::Scope},
        monitor::text,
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
        "INDEX",
        "ALTER",
        "TRIGGER",
        "SHOW VIEW",
    ],
    denies: false,
    locks: true,
    grant_option: true,
    database_note: Some("仅精确库名。变更后请在目标会话重选库或重连。"),
};

#[async_trait]
impl Accounts for Directory {
    fn rules(&self) -> &'static AccountRules {
        &RIGHTS
    }

    async fn list(&self, db: &Source) -> Result<Principals> {
        // An older connection profile can store MariaDB as MySQL, so ask the server.
        let version = db.driver.ping().await?.version.to_lowercase();
        let sql = if version.contains("mariadb") {
            "SELECT User,Host,IF(BINARY is_role=BINARY 'Y','角色','账户'),COALESCE(plugin,'') FROM \
             mysql.user ORDER BY User,Host"
        } else {
            "SELECT User,Host,'账户',COALESCE(plugin,'') FROM mysql.user ORDER BY User,Host"
        };
        if let Ok(set) = db.rows(sql).await {
            return Ok(Principals::all(&set));
        }
        // Without access to the account table, a user still sees their own account.
        let set = db.rows("SELECT CURRENT_USER()").await?;
        let account = set.rows.first().and_then(|r| r.first()).map(text);
        let account = account.unwrap_or_default();
        let (name, host) = account
            .rsplit_once('@')
            .context(tr("未取得当前 MySQL 账户"))?;
        Ok(Principals {
            entries: vec![Principal {
                name: name.to_owned(),
                host: host.to_owned(),
                category: "当前用户".into(),
                detail: String::new(),
            }],
            limited: true,
        })
    }

    fn grants(&self, account: &str, _literal: &str) -> String {
        format!("SHOW GRANTS FOR {account}")
    }

    fn identity(&self, account: &Principal) -> String {
        let name = RULES.quote(&account.name);
        if account.category == "角色" {
            name
        } else {
            format!("{name}@{}", RULES.quote(&account.host))
        }
    }

    /// Older servers may include an authentication clause.
    fn redact(&self, grant: &mut String) {
        if let Some(n) = grant.to_ascii_uppercase().find(" IDENTIFIED ") {
            grant.truncate(n);
            grant.push_str(tr("  （已隐藏认证信息）"));
        }
    }

    fn scopes(&self) -> &'static [Scope] {
        &[
            Scope::Tables,
            Scope::Database,
            Scope::Functions,
            Scope::Procedures,
        ]
    }

    fn scope_rights(&self, scope: &Scope) -> &'static [&'static str] {
        match scope {
            Scope::Tables => RIGHTS.rights,
            Scope::Columns(_) => &["SELECT", "INSERT", "UPDATE", "REFERENCES"],
            Scope::Database => &[
                "SELECT",
                "INSERT",
                "UPDATE",
                "DELETE",
                "REFERENCES",
                "INDEX",
                "ALTER",
                "TRIGGER",
                "SHOW VIEW",
                "EXECUTE",
                "CREATE",
                "DROP",
                "EVENT",
                "CREATE VIEW",
                "ALTER ROUTINE",
                "CREATE ROUTINE",
                "LOCK TABLES",
                "CREATE TEMPORARY TABLES",
            ],
            Scope::Functions | Scope::Procedures => &["EXECUTE", "ALTER ROUTINE"],
            Scope::Schema | Scope::Sequences | Scope::System => &[],
        }
    }
}

//! Accounts and privileges of Snowflake.
use std::time::Instant;

use anyhow::Result;
use async_trait::async_trait;

use super::dialect::RULES;
use crate::{
    engine::{AccountRules, Accounts},
    studio::{
        Source,
        access::{Principal, Principals},
        monitor::Report,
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
    ],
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
        let started = Instant::now();
        let set = db.rows("SHOW USERS").await?;
        let name_idx = set
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case("name"))
            .unwrap_or(0);
        let role_idx = set
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case("default_role"));
        let report = Report::from_set(set, started);
        let entries = report
            .rows
            .into_iter()
            .filter_map(|row| {
                let name = row.get(name_idx)?.clone();
                if name.is_empty() {
                    return None;
                }
                let detail = role_idx
                    .and_then(|i| row.get(i))
                    .cloned()
                    .unwrap_or_default();
                Some(Principal {
                    name,
                    host: String::new(),
                    category: "用户".into(),
                    detail,
                })
            })
            .collect();
        Ok(Principals {
            entries,
            limited: false,
        })
    }

    fn identity(&self, account: &Principal) -> String {
        RULES.quote(&account.name)
    }

    fn grants(&self, account: &str, _literal: &str) -> String {
        format!("SHOW GRANTS TO USER {account}")
    }
}

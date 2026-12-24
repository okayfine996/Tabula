//! Accounts that SQL statements manage. Redis and MongoDB have their own account pages.
//!
//! `async_trait` is used because directories are called through `&'static dyn Accounts`.
use anyhow::Result;
use async_trait::async_trait;

use crate::studio::{
    Source,
    access::{Principal, Principals, matrix::Scope},
};

/// What an engine knows about privileges.
#[derive(Debug)]
pub struct AccountRules {
    /// The privileges on a table.
    pub rights: &'static [&'static str],
    /// `DENY` overrides a grant.
    pub denies: bool,
    /// An account can be locked.
    pub locks: bool,
    /// A grant can allow the account to pass it on.
    pub grant_option: bool,
    /// What to know about grants on a whole database.
    pub database_note: Option<&'static str>,
}

/// The most grants that one account shows.
pub const GRANT_LIMIT: usize = 3000;

/// The accounts of one engine. Passwords are never read.
#[async_trait]
pub trait Accounts: Send + Sync {
    fn rules(&self) -> &'static AccountRules;

    /// # Errors
    ///
    /// If the connected user may not read any account.
    async fn list(&self, db: &Source) -> Result<Principals>;

    /// The query for the direct grants of an account. `account` is written as an identifier and
    /// `literal` as text. A query that can find thousands of grants stops at [`GRANT_LIMIT`].
    fn grants(&self, account: &str, literal: &str) -> String;

    /// The account as a statement names it.
    fn identity(&self, account: &Principal) -> String;

    /// Removes a secret from the text of a grant.
    fn redact(&self, _grant: &mut String) {}

    /// The table after `ON`.
    fn table(&self, db: &Source, name: &str) -> String {
        db.object(name)
    }

    /// Adds an account to a role, or removes it.
    fn member(&self, role: &str, account: &str, add: bool) -> String {
        if add {
            format!("GRANT {role} TO {account};")
        } else {
            format!("REVOKE {role} FROM {account};")
        }
    }

    /// Forbids or allows signing in, for an engine with [`AccountRules::locks`].
    fn lock(&self, account: &str, locked: bool) -> String {
        let state = if locked { "LOCK" } else { "UNLOCK" };
        format!("ALTER USER {account} ACCOUNT {state};")
    }

    fn remove(&self, account: &str, role: bool) -> String {
        let word = if role { "ROLE" } else { "USER" };
        format!("DROP {word} {account};")
    }

    /// The kinds of objects in the privilege matrix. Empty without a matrix.
    fn scopes(&self) -> &'static [Scope] {
        &[]
    }

    fn scope_rights(&self, _scope: &Scope) -> &'static [&'static str] {
        &[]
    }
}

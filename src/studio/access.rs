//! Server principals, direct grants and administration drafts. Passwords
//! are never selected from system tables nor embedded in generated SQL.
use std::{collections::BTreeSet, time::Instant};

use anyhow::{Context, Result, bail, ensure};

use super::{
    Source,
    monitor::{Report, text},
    text_literal,
};
use crate::{
    config::connection::DatabaseKind as Db,
    db::{QueryResultSet, quote_identifier as quote},
    engine::Accounts,
    i18n::tr,
};

pub mod accounts;
pub mod login;
pub mod matrix;
pub mod policy;
pub mod statement;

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
        db.engine()
            .accounts()
            .map_or_else(|| quote(db, &self.name), |accounts| accounts.identity(self))
    }
    pub async fn grants(&self, db: &Source) -> Result<Report> {
        let accounts = accounts(&db.kind)?;
        let literal = text_literal(&db.kind, &self.name);
        let sql = accounts.grants(&accounts.identity(self), &literal);
        let started = Instant::now();
        let mut report = Report::from_set(db.rows(&sql).await?, started);
        for row in &mut report.rows {
            for value in row.iter_mut() {
                accounts.redact(value);
            }
            if let Some(scope) = row.first_mut() {
                *scope = tr(scope).to_owned();
            }
        }
        Ok(report)
    }
}

fn accounts(kind: &Db) -> Result<&'static dyn Accounts> {
    kind.engine()
        .accounts()
        .with_context(|| tr("当前数据库不支持用户管理"))
}

pub struct Principals {
    pub entries: Vec<Principal>,
    pub limited: bool,
}
impl Principals {
    /// Rows with the name, the host, the category and the details of an account.
    pub(crate) fn all(set: &QueryResultSet) -> Self {
        let entries = set.rows.iter().map(|values| {
            let mut row = values.iter().map(text);
            Principal {
                name: row.next().unwrap_or_default(),
                host: row.next().unwrap_or_default(),
                category: row.next().unwrap_or_default(),
                detail: row
                    .next()
                    .unwrap_or_default()
                    .split(" · ")
                    .map(tr)
                    .collect::<Vec<_>>()
                    .join(" · "),
            }
        });
        Self {
            entries: entries.collect(),
            limited: false,
        }
    }
}

pub async fn list(db: &Source) -> Result<Principals> {
    accounts(&db.kind)?.list(db).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Grants,
    Grant,
    Revoke,
    Deny,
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
        let Some(accounts) = db.engine().accounts() else {
            return vec![];
        };
        let rules = accounts.rules();
        let mut actions = vec![Grants, Grant, Revoke];
        if rules.denies {
            actions.push(Deny);
        }
        actions.extend([CreateRole, AddMember, RemoveMember]);
        if rules.locks {
            actions.extend([Lock, Unlock]);
        }
        actions.push(Drop);
        actions
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Grants => tr("查看权限"),
            Self::Grant => tr("授予表权限"),
            Self::Revoke => tr("撤回表权限"),
            Self::Deny => tr("拒绝表权限 (DENY)"),
            Self::CreateRole => tr("创建角色"),
            Self::AddMember => tr("加入角色"),
            Self::RemoveMember => tr("退出角色"),
            Self::Lock => tr("禁止登录"),
            Self::Unlock => tr("允许登录"),
            Self::Drop => tr("删除用户或角色"),
        }
    }
}
pub fn rights(kind: &Db) -> &'static [&'static str] {
    kind.engine()
        .accounts()
        .map(|accounts| accounts.rules().rights)
        .unwrap_or_default()
}
pub fn sql_with_options(
    db: &Source,
    action: Action,
    account: Option<&Principal>,
    table: &str,
    selected: &BTreeSet<String>,
    role: &str,
    grant_option: bool,
) -> Result<String> {
    use Action::*;
    let k = &db.kind;
    let accounts = accounts(k)?;
    ensure!(
        Action::available(k).contains(&action),
        tr("暂不支持此类权限变更")
    );
    let sql_role = || -> Result<String> {
        let name = role.trim();
        ensure!(
            !name.is_empty() && !name.chars().any(char::is_control),
            tr("输入角色名")
        );
        ensure!(
            k.rules().text.name_limit.allows(name),
            tr("名称超过此数据库的长度限制")
        );
        Ok(quote(k, name))
    };
    if action == CreateRole {
        return Ok(format!("CREATE ROLE {};", sql_role()?));
    }
    let account = account.context(tr("请在左侧选择账户"))?;
    let target = accounts.identity(account);
    let grant = matches!(action, Grant | AddMember);
    let verb = match action {
        Deny => "DENY",
        _ if grant => "GRANT",
        _ => "REVOKE",
    };
    let prep = if grant || action == Deny {
        "TO"
    } else {
        "FROM"
    };
    Ok(match action {
        Grant | Revoke | Deny => {
            ensure!(!table.is_empty(), tr("请选择数据表"));
            let perms = rights(k)
                .iter()
                .copied()
                .filter(|p| selected.contains(*p))
                .collect::<Vec<_>>();
            ensure!(
                !perms.is_empty() && perms.len() == selected.len(),
                tr("请至少选择一项表权限")
            );
            let on = accounts.table(db, table);
            let suffix = if action == Grant && grant_option && accounts.rules().grant_option {
                "\n    WITH GRANT OPTION"
            } else {
                ""
            };
            format!(
                "{verb} {}\n    ON {on}\n    {prep} {target}{suffix};",
                perms.join(", ")
            )
        }
        AddMember | RemoveMember => {
            let group = sql_role()?;
            ensure!(role.trim() != account.name, tr("角色不能包含自己"));
            accounts.member(&group, &target, grant)
        }
        Lock | Unlock => accounts.lock(&target, action == Lock),
        Drop => accounts.remove(&target, account.category == "角色"),
        _ => bail!(tr("请选择权限操作")),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn dummy_db(kind: Db, namespace: &str) -> Result<Source> {
        Ok(Source {
            driver: Arc::new(crate::engine::sqlite::driver::SqliteDriver::open(
                ":memory:",
            )?),
            kind,
            namespace: namespace.into(),
        })
    }

    #[test]
    fn test_should_generate_grant_option_and_sqlserver_deny() -> Result<()> {
        let pg = dummy_db(Db::Postgres, "public")?;
        let user = Principal {
            name: "analyst".into(),
            host: String::new(),
            category: "用户".into(),
            detail: String::new(),
        };
        let perms = BTreeSet::from(["SELECT".to_owned()]);
        let grant_sql =
            sql_with_options(&pg, Action::Grant, Some(&user), "orders", &perms, "", true)?;
        assert!(grant_sql.contains("WITH GRANT OPTION;"));

        let mssql = dummy_db(Db::SqlServer, "dbo")?;
        let deny_sql = sql_with_options(
            &mssql,
            Action::Deny,
            Some(&user),
            "orders",
            &perms,
            "",
            false,
        )?;
        assert!(deny_sql.starts_with("DENY SELECT\n    ON OBJECT::"));
        assert!(deny_sql.contains("TO [analyst];"));
        Ok(())
    }
}

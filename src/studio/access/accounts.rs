//! Native account commands never pass through a query draft, SQL parser,
//! command history, automation, or a persisted settings object.
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use secrecy::{ExposeSecret, SecretString};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::{
    i18n::tr,
    studio::{
        Source, check_cancel,
        mongo::access::{self as mongo, MongoUser, Role},
        redis::access::{self as redis, RedisUser, Rules},
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Realm {
    Redis,
    Mongo(String),
}

impl Realm {
    pub fn connected(db: &Source) -> Option<Self> {
        if db.driver.redis().is_some() {
            Some(Self::Redis)
        } else {
            db.driver
                .mongo_database()
                .map(|db| Self::Mongo(db.name().to_owned()))
        }
    }
    pub fn label(&self) -> String {
        match self {
            Self::Redis => "Redis ACL".into(),
            Self::Mongo(name) => format!("MongoDB · {name}"),
        }
    }
    pub async fn read(
        &self,
        db: &Source,
        target: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Directory> {
        check_cancel(cancel)?;
        let read = async {
            match self {
                Self::Redis => redis::directory(db, target).await,
                Self::Mongo(database) => mongo::directory(db, database, target).await,
            }
        };
        tokio::select! {
            ()=cancel.cancelled()=>bail!(tr("已取消读取用户目录")),
            result=timeout(Duration::from_secs(15),read)=>result.context(tr("读取用户目录超时"))?,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Details {
    Redis(RedisUser),
    Mongo(MongoUser),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub protected: bool,
    pub details: Details,
}

#[derive(Debug)]
pub struct Directory {
    pub realm: Realm,
    pub names: Vec<String>,
    pub selected: Option<Account>,
    pub restriction: Option<String>,
}

impl Directory {
    pub fn propose(&self, name: &str, operation: Operation) -> Result<Change> {
        ensure!(self.restriction.is_none(), tr("当前目录仅可查看"));
        let create = operation.create();
        let before = if create {
            ensure!(
                (1..=128).contains(&name.len())
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || "._-@".contains(c)),
                tr("用户名应为 1 至 128 字节，可使用字母、数字、点、下划线、短横线或 @")
            );
            ensure!(!self.names.iter().any(|n| n == name), tr("该用户已存在"));
            None
        } else {
            let person = self.selected.as_ref().context(tr("请先选择用户"))?;
            ensure!(person.name == name, tr("所选用户已变化，请刷新"));
            ensure!(!person.protected, tr("不能修改当前登录账户或保留账户"));
            Some(person.clone())
        };
        if let Some(password) = operation.secret() {
            let value = password.expose_secret();
            ensure!(
                (1..=1024).contains(&value.len()) && !value.contains('\0'),
                tr("请输入 1 至 1,024 字节的密码，不能含空字节")
            );
        }
        let account = before.as_ref().map(|p| &p.details);
        match (&self.realm, account, &operation) {
            (Realm::Redis, None, Operation::CreateRedis { .. })
            | (Realm::Mongo(_), None, Operation::CreateMongo { .. }) => (),
            (Realm::Redis, Some(Details::Redis(person)), Operation::RedisRules(rules)) => {
                ensure!(&person.rules != rules, tr("权限没有变化"));
                ensure!(
                    person.editable_rules(),
                    tr("当前账户带有额外选择器或旧版规则，只能查看其权限")
                );
            }
            (Realm::Redis, Some(Details::Redis(person)), Operation::Active(on)) => {
                ensure!(person.active != *on, tr("用户状态没有变化"));
                ensure!(
                    !*on || person.has_password,
                    tr("请先设置密码，再启用此账户")
                );
            }
            (Realm::Mongo(_), Some(Details::Mongo(person)), Operation::Grant(role)) => {
                ensure!(!person.roles.contains(role), tr("用户已有这个角色"));
            }
            (Realm::Mongo(_), Some(Details::Mongo(person)), Operation::Revoke(role)) => {
                ensure!(person.roles.contains(role), tr("用户没有这个角色"));
            }
            (_, Some(_), Operation::Remove | Operation::Password(_)) => (),
            _ => bail!(tr("此账户不支持所选操作")),
        }
        Ok(Change {
            realm: self.realm.clone(),
            name: name.to_owned(),
            before,
            operation,
        })
    }
}

#[derive(Clone, Debug)]
pub enum Operation {
    CreateMongo {
        role: Role,
        password: SecretString,
    },
    CreateRedis {
        rules: Rules,
        password: SecretString,
    },
    Grant(Role),
    Revoke(Role),
    RedisRules(Rules),
    Active(bool),
    Password(SecretString),
    Remove,
}
impl Operation {
    fn create(&self) -> bool {
        matches!(self, Self::CreateMongo { .. } | Self::CreateRedis { .. })
    }
    fn secret(&self) -> Option<&SecretString> {
        match self {
            Self::CreateMongo { password, .. }
            | Self::CreateRedis { password, .. }
            | Self::Password(password) => Some(password),
            _ => None,
        }
    }
    pub fn title(&self) -> &'static str {
        match self {
            Self::CreateRedis { .. } | Self::CreateMongo { .. } => tr("创建用户"),
            Self::Grant(_) => tr("授予角色"),
            Self::Revoke(_) => tr("撤销角色"),
            Self::RedisRules(_) => tr("更新权限"),
            Self::Active(true) => tr("启用用户"),
            Self::Active(false) => tr("停用用户"),
            Self::Password(_) => tr("重置密码"),
            Self::Remove => tr("删除用户"),
        }
    }
    pub fn destructive(&self) -> bool {
        matches!(
            self,
            Self::Remove | Self::Active(false) | Self::Revoke(_) | Self::Password(_)
        )
    }
}

#[derive(Clone, Debug)]
pub struct Change {
    realm: Realm,
    name: String,
    before: Option<Account>,
    operation: Operation,
}
impl Change {
    pub fn operation(&self) -> &Operation {
        &self.operation
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub async fn apply(
        &self,
        db: &Source,
        readonly: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        ensure!(!readonly, tr("只读连接不允许修改账户"));
        let directory = self.realm.read(db, Some(&self.name), cancel).await?;
        let actual = directory.selected.as_ref().filter(|p| p.name == self.name);
        ensure!(
            actual == self.before.as_ref(),
            tr("账户或权限已变化，请重新载入后核对")
        );
        ensure!(
            directory.restriction.is_none() && !actual.is_some_and(|p| p.protected),
            tr("当前账户受保护或目录仅可查看")
        );
        check_cancel(cancel)?;
        let commit = async {
            match &self.realm {
                Realm::Redis => redis::apply(db, &self.name, &self.operation).await,
                Realm::Mongo(database) => {
                    mongo::apply(db, database, &self.name, &self.operation).await
                }
            }
        };
        timeout(Duration::from_secs(20), commit)
            .await
            .context(tr("账户操作超时，结果未知。请刷新核对后再操作"))?
    }
}

pub(in crate::studio) fn valid_name(value: &str) -> Result<()> {
    ensure!(
        (1..=1024).contains(&value.len()) && !value.chars().any(char::is_control),
        tr("账户或角色名称过长或含控制字符")
    );
    Ok(())
}

pub(in crate::studio) fn choose_name<'a>(
    names: &'a [String],
    target: Option<&str>,
) -> Option<&'a str> {
    target
        .and_then(|name| names.iter().find(|n| n.as_str() == name))
        .or_else(|| names.first())
        .map(String::as_str)
}

#[cfg(test)]
mod tests;
